import SwiftUI

struct WorkerSettings: View {
    @ObservedObject var worker: Worker
    @Environment(\.dismiss) private var dismiss
    @State private var draft = Configuration()
    @State private var copied = false
    @State private var error: String?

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
                    Text("Set JRT_KEY on the Jellyfin server to the same key. This Mac stores the key in local preferences.")
                }
                Section {
                    TextField("Listen address", text: $draft.host)
                    TextField("Port", text: $draft.port)
                    Stepper(value: $draft.limit, in: 1...256) {
                        LabeledContent("Maximum streams", value: String(draft.limit))
                    }
                } footer: {
                    Text("Use this Mac’s private IP for a remote server. 127.0.0.1 accepts connections from this Mac only.")
                }
                Section {
                    HStack {
                        TextField("FFmpeg", text: $draft.ffmpeg, prompt: Text("Automatic"))
                        Button("Choose…") {
                            let panel = NSOpenPanel()
                            panel.title = "Choose the FFmpeg executable"
                            if panel.runModal() == .OK, let url = panel.url { draft.ffmpeg = url.path }
                        }
                    }
                    if draft.ffmpeg.isEmpty, let path = draft.executable {
                        Text(path).font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            .formStyle(.grouped)

            Divider()
            HStack {
                if let message = error ?? draft.validationError {
                    Text(message).font(.callout).foregroundStyle(.secondary)
                } else if worker.snapshot?.streams.isEmpty == false {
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
                .disabled(draft.validationError != nil || worker.state == .stopping
                          || (worker.state == .listening && draft == worker.config))
            }
            .frame(minHeight: 32)
            .padding()
        }
        .frame(width: 500, height: 520)
        .onAppear {
            draft = worker.config
            error = nil
            copied = false
        }
    }
}
