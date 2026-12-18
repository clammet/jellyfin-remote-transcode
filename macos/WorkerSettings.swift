import SwiftUI

struct WorkerSettings: View {
    @ObservedObject var worker: Worker
    @Environment(\.dismiss) private var dismiss
    @State private var draft = Configuration()
    @State private var copied = false
    @State private var error: String?

    private var validationError: String? {
        if let message = draft.validationError { return message }
        if !worker.managesFFmpeg && draft.executable == nil { return "Choose an executable FFmpeg file." }
        return nil
    }

    var body: some View {
        VStack(spacing: 0) {
            Form {
                Section {
                    SecureField("Shared key", text: $draft.key, prompt: Text("64 hex characters"))
                        .onChange(of: draft.key) { copied = false }
                    HStack {
                        Button("Generate Key") { draft.key = SharedKey.generate() }
                        Button(copied ? "Copied" : "Copy Key") {
                            let board = NSPasteboard.general
                            board.clearContents()
                            copied = board.setString(draft.key, forType: .string)
                        }
                        .disabled(!SharedKey.valid(draft.key))
                    }
                } footer: {
                    Text("Paste this key into the JRT key field in Jellyfin’s Remote Transcode settings. This Mac stores the key in local preferences.")
                }
                Section {
                    TextField("Listen address", text: $draft.host)
                    TextField("Port", text: $draft.port)
                    Stepper(value: $draft.limit, in: 1...256) {
                        LabeledContent("Maximum streams", value: String(draft.limit))
                    }
                } footer: {
                    Text("0.0.0.0 listens on all IPv4 interfaces. Enter a specific local IP to listen only on that address, or 127.0.0.1 for this Mac only.")
                }
                Section {
                    if ReleaseUpdates.Kind.ffmpeg.supported {
                        Toggle("Automatically update Jellyfin FFmpeg", isOn: Binding(
                            get: { worker.managesFFmpeg },
                            set: { worker.setManagedFFmpeg($0) }
                        ))
                        .toggleStyle(.checkbox)
                    }
                    HStack {
                        TextField("FFmpeg", text: $draft.ffmpeg, prompt: Text("Automatic"))
                        Button("Choose…") {
                            let panel = NSOpenPanel()
                            panel.title = "Choose the FFmpeg executable"
                            if panel.runModal() == .OK, let url = panel.url { draft.ffmpeg = url.path }
                        }
                    }
                    .disabled(worker.managedFFmpegPath != nil)
                    if let path = worker.managedFFmpegPath ?? (draft.ffmpeg.isEmpty ? draft.executable : nil) {
                        Text(path).font(.caption).foregroundStyle(.secondary)
                    }
                    if let status = worker.updateStatus[.ffmpeg] {
                        Text(status).font(.callout).foregroundStyle(.secondary)
                    }
                }
                Section {
                    Button("Check for App Updates") { worker.checkForUpdate(.app, now: true) }
                        .disabled(!ReleaseUpdates.Kind.app.supported || worker.checking.contains(.app))
                    if let status = worker.updateStatus[.app] {
                        Text(status).font(.callout).foregroundStyle(.secondary)
                    } else if !ReleaseUpdates.Kind.app.supported {
                        Text("Automatic app updates are available on Apple silicon.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                }
            }
            .formStyle(.grouped)

            Divider()
            HStack {
                if let message = error ?? validationError {
                    Text(message).font(.callout).foregroundStyle(.secondary)
                } else if draft != worker.config && worker.snapshot?.streams.isEmpty == false {
                    Text("Restarting will interrupt active jobs.").foregroundStyle(.orange)
                }
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(worker.snapshot == nil ? "Save & Start" : "Save & Restart") {
                    do {
                        try worker.apply(draft)
                        dismiss()
                    } catch {
                        self.error = error.localizedDescription
                    }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(validationError != nil || worker.state == .stopping
                          || (worker.state == .listening && draft == worker.config))
            }
            .frame(minHeight: 32)
            .padding()
        }
        .frame(width: 500, height: 610)
        .onAppear {
            draft = worker.config
            error = nil
            copied = false
        }
    }
}
