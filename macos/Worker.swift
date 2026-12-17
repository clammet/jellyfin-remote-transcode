import AppKit
import Darwin

struct StreamStatus: Decodable, Identifiable {
    let id: UInt64
    let prediction, encoding, paused: Bool
    let upload, segments: Int
    let duration, elapsed, speed: Double?

    var percent: Int? {
        guard let duration, duration > 0, let elapsed else { return nil }
        return Int(min(100, max(0, elapsed / duration * 100)))
    }
}

struct Snapshot: Decodable {
    let address: String
    let streams: [StreamStatus]
}

@MainActor
final class Worker: NSObject, NSApplicationDelegate, ObservableObject {
    enum State: Equatable {
        case unconfigured, starting, listening, stopping, stopped, failed(String)
    }

    @Published private(set) var state = State.unconfigured
    @Published private(set) var snapshot: Snapshot?
    @Published private(set) var config = Configuration()
    @Published private(set) var managesFFmpeg = ReleaseUpdates.Kind.ffmpeg.supported
        && UserDefaults.standard.bool(forKey: "managedFFmpeg")
    @Published private(set) var updateStatus: [ReleaseUpdates.Kind: String] = [:]
    @Published private(set) var checking: Set<ReleaseUpdates.Kind> = []
    private var child: Process?
    private var wantsWorker = false
    private var runningFFmpeg: String?
    private var changeFFmpegWhenIdle = false
    private var waitingForIdle = false
    private var staged: [ReleaseUpdates.Kind: ReleaseUpdates.StagedUpdate] = [:]
    private var lastChecks: [ReleaseUpdates.Kind: Date] = [:]
    private var installingApp = false
    private var updateTimer: Task<Void, Never>?

    var managedFFmpegPath: String? { managesFFmpeg ? ReleaseUpdates.ffmpegExecutable : nil }
    private var ffmpeg: String? { managedFFmpegPath ?? config.executable }

    func applicationDidFinishLaunching(_ notification: Notification) {
        do {
            if let data = UserDefaults.standard.data(forKey: "worker") {
                config = try JSONDecoder().decode(Configuration.self, from: data)
            }
            if !config.key.isEmpty {
                if CommandLine.arguments.contains("--worker-stopped") {
                    state = .stopped
                } else {
                    start()
                }
            }
        } catch {
            state = .failed("Couldn’t load worker settings. \(error.localizedDescription)")
        }

        updateTimer = Task {
            while !Task.isCancelled {
                checkForUpdate(.app)
                checkForUpdate(.ffmpeg)
                try? await Task.sleep(for: .seconds(60))
            }
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        updateTimer?.cancel()
        for update in staged.values { update.discard() }
        terminateWorker()
    }

    func apply(_ config: Configuration) throws {
        let data = try JSONEncoder().encode(config)
        UserDefaults.standard.set(data, forKey: "worker")
        self.config = config
        wantsWorker = true
        terminateWorker()
        applyUpdatesWhenIdle(startWorker: true)
    }

    func stop() {
        wantsWorker = false
        terminateWorker()
    }

    private func terminateWorker() {
        guard let child else { return }
        state = .stopping
        if child.isRunning { child.terminate() }
    }

    func start() {
        wantsWorker = true
        applyUpdatesWhenIdle(startWorker: true)
    }

    private func launchWorker() {
        guard child == nil else { return }
        if let message = config.validationError {
            state = .failed(message)
            return
        }
        guard let executable = Bundle.main.url(forAuxiliaryExecutable: "jrt") else {
            state = .failed("The bundled jrt worker is missing. Rebuild the app.")
            return
        }
        guard let ffmpeg else {
            state = .failed(managesFFmpeg ? "Waiting for Jellyfin FFmpeg. See Settings for update status."
                            : "Choose an executable FFmpeg file in Settings.")
            return
        }
        let process = Process()
        process.executableURL = executable
        process.arguments = ["managed", config.endpoint, String(config.limit)]
        var environment = ProcessInfo.processInfo.environment
        environment.removeValue(forKey: "JRT_KEY")
        environment["JRT_FFMPEG"] = ffmpeg
        process.environment = environment
        let input = Pipe()
        let output = Pipe()
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try input.fileHandleForWriting.write(contentsOf: Data((config.key + "\n").utf8))
            try process.run()
        } catch {
            state = .failed(error.localizedDescription)
            return
        }

        child = process
        runningFFmpeg = ffmpeg
        changeFFmpegWhenIdle = false
        state = .starting
        Task {
            struct Failure: Decodable { let error: String }
            let decoder = JSONDecoder()
            var failure = "The worker stopped unexpectedly."
            do {
                for try await line in output.fileHandleForReading.bytes.lines {
                    let data = Data(line.utf8)
                    if state == .stopping { continue }
                    if let current = try? decoder.decode(Snapshot.self, from: data) {
                        snapshot = current
                        state = .listening
                        applyUpdatesWhenIdle()
                    } else {
                        failure = try decoder.decode(Failure.self, from: data).error
                    }
                }
            } catch {
                failure = "Couldn’t read worker status. \(error.localizedDescription)"
                if process.isRunning { process.terminate() }
            }
            // Wait for the old listener to release its port before a restart.
            await Task.detached { process.waitUntilExit() }.value
            snapshot = nil
            child = nil
            runningFFmpeg = nil
            changeFFmpegWhenIdle = false
            let expectedExit = state == .stopping || waitingForIdle
            waitingForIdle = false
            state = expectedExit ? .stopped : .failed(failure)
            if !expectedExit { wantsWorker = false }
            applyUpdatesWhenIdle(startWorker: expectedExit)
        }
    }

    func setManagedFFmpeg(_ enabled: Bool) {
        guard enabled != managesFFmpeg, ReleaseUpdates.Kind.ffmpeg.supported else { return }
        managesFFmpeg = enabled
        UserDefaults.standard.set(enabled, forKey: "managedFFmpeg")
        changeFFmpegWhenIdle = child != nil && runningFFmpeg != ffmpeg
        if enabled {
            checkForUpdate(.ffmpeg, now: true)
        } else {
            staged.removeValue(forKey: .ffmpeg)?.discard()
            updateStatus[.ffmpeg] = nil
        }
        applyUpdatesWhenIdle(startWorker: true)
    }

    func checkForUpdate(_ kind: ReleaseUpdates.Kind, now: Bool = false) {
        guard kind.supported, kind != .ffmpeg || managesFFmpeg,
              !checking.contains(kind), !installingApp else { return }
        let key = kind.lastCheckKey
        let defaults = UserDefaults.standard
        let last = lastChecks[kind] ?? defaults.object(forKey: key) as? Date ?? .distantPast
        guard now || Date().timeIntervalSince(last) >= 24 * 60 * 60 else { return }

        let date = Date()
        lastChecks[kind] = date
        if staged[kind] == nil { defaults.set(date, forKey: key) }
        let currentVersion = staged[kind]?.version ?? kind.installedVersion
        checking.insert(kind)
        updateStatus[kind] = "Checking for updates…"
        Task {
            defer { checking.remove(kind) }
            do {
                let update = try await Task.detached {
                    try await kind.prepare(after: currentVersion, at: kind.destination)
                }.value
                if kind == .ffmpeg && !managesFFmpeg {
                    update?.discard()
                    return
                }
                if let update {
                    // If the app quits before installation, check again on launch.
                    defaults.removeObject(forKey: key)
                    staged.updateValue(update, forKey: kind)?.discard()
                    updateStatus[kind] = "Update downloaded. Waiting for the worker to be idle."
                    applyUpdatesWhenIdle()
                } else if staged[kind] != nil {
                    updateStatus[kind] = "Update downloaded. Waiting for the worker to be idle."
                } else {
                    updateStatus[kind] = "You’re up to date."
                }
            } catch {
                if kind != .ffmpeg || managesFFmpeg {
                    updateStatus[kind] = "Update check failed. \(error.localizedDescription)"
                }
            }
        }
    }

    private func applyUpdatesWhenIdle(startWorker: Bool = false) {
        guard !installingApp else { return }
        if let child {
            guard state == .listening, !waitingForIdle,
                  !staged.isEmpty || changeFFmpegWhenIdle else { return }
            // The worker closes its listener when its job table is empty. A UI
            // snapshot can be out of date by the time this request arrives.
            if kill(child.processIdentifier, SIGUSR1) == 0 { waitingForIdle = true }
            return
        }

        let ffmpegUpdate = staged.removeValue(forKey: .ffmpeg)
        if let ffmpegUpdate {
            defer { ffmpegUpdate.discard() }
            UserDefaults.standard.set(lastChecks[.ffmpeg], forKey: ReleaseUpdates.Kind.ffmpeg.lastCheckKey)
            do {
                try ffmpegUpdate.install(at: ReleaseUpdates.Kind.ffmpeg.destination)
                updateStatus[.ffmpeg] = "Installed Jellyfin FFmpeg \(ffmpegUpdate.version)."
            } catch {
                updateStatus[.ffmpeg] = "Couldn’t install Jellyfin FFmpeg. \(error.localizedDescription)"
            }
        }
        if let appUpdate = staged.removeValue(forKey: .app) {
            installApp(appUpdate)
        } else if wantsWorker && (startWorker || ffmpegUpdate != nil) {
            launchWorker()
        }
    }

    private func installApp(_ update: ReleaseUpdates.StagedUpdate) {
        installingApp = true
        updateStatus[.app] = "Installing build \(update.version)…"
        UserDefaults.standard.set(lastChecks[.app], forKey: ReleaseUpdates.Kind.app.lastCheckKey)
        Task {
            let destination = ReleaseUpdates.Kind.app.destination
            var swapped = false
            do {
                try update.swap(with: destination)
                swapped = true
                let options = NSWorkspace.OpenConfiguration()
                options.createsNewApplicationInstance = true
                options.allowsRunningApplicationSubstitution = false
                options.activates = false
                options.promptsUserIfNeeded = false
                if !wantsWorker { options.arguments = ["--worker-stopped"] }
                _ = try await NSWorkspace.shared.openApplication(at: destination, configuration: options)
                update.discard()
                NSApp.terminate(nil)
            } catch {
                updateStatus[.app] = "Couldn’t install the app update. \(error.localizedDescription)"
                do {
                    if swapped { try update.swap(with: destination) }
                    update.discard()
                } catch {
                    updateStatus[.app] = "Couldn’t restore the previous app at \(destination.lastPathComponent)."
                }
                installingApp = false
                applyUpdatesWhenIdle(startWorker: true)
            }
        }
    }
}
