import ServiceManagement
import SwiftUI

@main
struct RemoteTranscode: App {
    @NSApplicationDelegateAdaptor(Worker.self) private var worker

    var body: some Scene {
        MenuBarExtra {
            Dashboard(worker: worker)
        } label: {
            Label {
                Text("Remote Transcode")
            } icon: {
                menuBarIcon
            }
        }
        .menuBarExtraStyle(.window)

        Settings {
            WorkerSettings(worker: worker)
        }
        .windowResizability(.contentSize)
    }

    private var menuBarIcon: Image {
        switch worker.state {
        case .failed: Image(systemName: "exclamationmark.triangle")
        case .listening: Image(nsImage: worker.snapshot?.streams.isEmpty == false
            ? MenuBarIcon.active : MenuBarIcon.listening)
        default: Image(nsImage: MenuBarIcon.offline)
        }
    }
}

private struct Dashboard: View {
    @ObservedObject var worker: Worker
    @Environment(\.openSettings) private var openSettings

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Remote Transcode").font(.headline)
                Spacer()
                if let snapshot = worker.snapshot {
                    Text(snapshot.address).font(.caption.monospaced()).textSelection(.enabled)
                }
            }

            switch worker.state {
            case .unconfigured:
                Text("Set a shared key and listening address in Settings to connect Jellyfin.")
            case .starting: Text("Starting worker…")
            case .stopping: Text("Stopping worker…")
            case .stopped: Text("Worker stopped")
            case .failed(let message):
                Label(message, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
            case .listening:
                if let snapshot = worker.snapshot { activity(snapshot.streams) }
            }

            Divider()
            LoginItem()
            HStack {
                Button("Settings…") {
                    NSApp.activate()
                    openSettings()
                }
                .keyboardShortcut(",")
                Spacer()
                if worker.state == .listening || worker.state == .starting {
                    Button("Stop Worker") { worker.stop() }
                } else if worker.state != .unconfigured && worker.state != .stopping && !worker.config.key.isEmpty {
                    Button("Start Worker") { worker.start() }
                }
                Button("Quit") { NSApp.terminate(nil) }.keyboardShortcut("q")
            }
        }
        .padding(16)
        .frame(width: 360)
    }

    @ViewBuilder
    private func activity(_ streams: [StreamStatus]) -> some View {
        let predictions = streams.filter(\.prediction).count
        let active = streams.count - predictions
        HStack(spacing: 6) {
            Circle().fill(.green).frame(width: 8, height: 8)
            Text(active == 1 ? "1 stream" : "\(active) streams").fontWeight(.medium)
            if predictions > 0 {
                Text("·").foregroundStyle(.secondary)
                Text(predictions == 1 ? "1 prediction" : "\(predictions) predictions")
            }
            Spacer()
            Text("\(streams.count) of \(worker.config.limit) slots").foregroundStyle(.secondary)
        }
        if streams.isEmpty {
            Text("Listening for Jellyfin requests").foregroundStyle(.secondary)
        } else {
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(streams) { StreamRow(stream: $0) }
                }
            }
            .frame(height: CGFloat(min(streams.count, 4)) * 78)
        }
    }
}

private struct StreamRow: View {
    let stream: StreamStatus

    private var stage: String {
        if stream.paused { return stream.prediction ? "Ready" : "Paused" }
        if !stream.encoding { return "Receiving" }
        return "Encoding"
    }

    var body: some View {
        VStack(spacing: 6) {
            Divider()
            HStack {
                Text(stream.prediction ? "Prediction \(stream.id)" : "Stream \(stream.id)")
                    .fontWeight(.medium)
                Spacer()
                Text(stage)
                if let percent = stream.percent {
                    Text("\(percent)%").help("Estimated encoding progress")
                }
            }
            if let percent = stream.percent {
                ProgressView(value: Double(percent), total: 100)
            } else if !stream.encoding {
                ProgressView(value: Double(stream.upload), total: 100)
            }
            HStack {
                Text("Upload \(stream.upload)%")
                Spacer()
                Text(stream.segments == 1 ? "1 segment sent" : "\(stream.segments) segments sent")
                if let speed = stream.speed, !stream.paused {
                    Spacer()
                    Text("\(speed, specifier: "%.1f")×")
                }
            }
            .font(.caption).foregroundStyle(.secondary)
        }
        .monospacedDigit()
        .frame(height: 78)
    }
}

private struct LoginItem: View {
    @State private var status = SMAppService.Status.notRegistered
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading) {
            Toggle("Open at Login", isOn: Binding(
                get: { status == .enabled || status == .requiresApproval },
                set: { enabled in
                    do {
                        if enabled {
                            try SMAppService.mainApp.register()
                        } else {
                            try SMAppService.mainApp.unregister()
                        }
                        error = nil
                    } catch {
                        self.error = error.localizedDescription
                    }
                    status = SMAppService.mainApp.status
                }
            ))
            .toggleStyle(.switch)
            .controlSize(.small)
            if status == .requiresApproval {
                Button("Allow Remote Transcode in Login Items…") {
                    SMAppService.openSystemSettingsLoginItems()
                }
            } else if let error {
                Text(error).foregroundStyle(.red)
            }
        }
        .onAppear { status = SMAppService.mainApp.status }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            status = SMAppService.mainApp.status
        }
    }
}
