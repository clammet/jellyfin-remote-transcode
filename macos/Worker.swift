import AppKit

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
    private var child: Process?
    private var restart = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        do {
            if let data = UserDefaults.standard.data(forKey: "worker") {
                config = try JSONDecoder().decode(Configuration.self, from: data)
            }
            if !config.key.isEmpty { start() }
        } catch {
            state = .failed("Couldn’t load worker settings. \(error.localizedDescription)")
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        stop()
    }

    func apply(_ config: Configuration) throws {
        let data = try JSONEncoder().encode(config)
        UserDefaults.standard.set(data, forKey: "worker")
        self.config = config
        if child == nil {
            start()
        } else {
            stop(restart: true)
        }
    }

    func stop(restart: Bool = false) {
        self.restart = restart
        guard let child else { return }
        state = .stopping
        if child.isRunning { child.terminate() }
    }

    func start() {
        guard child == nil else { return }
        if let message = config.validationError {
            state = .failed(message)
            return
        }
        guard let executable = Bundle.main.url(forAuxiliaryExecutable: "jrt") else {
            state = .failed("The bundled jrt worker is missing. Rebuild the app.")
            return
        }
        let process = Process()
        process.executableURL = executable
        process.arguments = ["managed", config.endpoint, String(config.limit)]
        var environment = ProcessInfo.processInfo.environment
        environment.removeValue(forKey: "JRT_KEY")
        environment["JRT_FFMPEG"] = config.executable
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
            state = state == .stopping ? .stopped : .failed(failure)
            if restart {
                restart = false
                start()
            }
        }
    }
}
