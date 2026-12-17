import Foundation
import Network

struct Configuration: Codable, Equatable {
    var host = "127.0.0.1"
    var port = "9876"
    var limit = 4
    var ffmpeg = ""
    var key = ""

    var endpoint: String {
        host.contains(":") ? "[\(host)]:\(port)" : "\(host):\(port)"
    }

    var executable: String? {
        let files = FileManager.default
        if !ffmpeg.isEmpty {
            let url = URL(fileURLWithPath: ffmpeg)
            guard (ffmpeg as NSString).isAbsolutePath, files.isExecutableFile(atPath: ffmpeg),
                  (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true
            else { return nil }
            return ffmpeg
        }
        // Finder and login items don't normally inherit the user's shell PATH.
        let root = URL(fileURLWithPath: NSOpenStepRootDirectory())
        let candidates = ["opt/homebrew/bin", "usr/local/bin"].map {
            root.appending(path: $0).path
        } + (ProcessInfo.processInfo.environment["PATH"] ?? "").split(separator: ":").map(String.init)
        return candidates.map { URL(fileURLWithPath: $0).appending(path: "ffmpeg").path }
            .first(where: files.isExecutableFile(atPath:))
    }

    var validationError: String? {
        if !SharedKey.valid(key) { return "Enter a 64-character hexadecimal key or generate one." }
        if IPv4Address(host) == nil && IPv6Address(host) == nil {
            return "Enter a local IPv4 or IPv6 address."
        }
        guard let port = UInt16(port), port > 0 else {
            return "Enter a port between 1 and 65535."
        }
        if !(1...256).contains(limit) { return "Choose between 1 and 256 streams." }
        if executable == nil { return "Choose an executable FFmpeg file." }
        return nil
    }
}

enum SharedKey {
    static func valid(_ key: String) -> Bool {
        key.utf8.count == 64 && key.allSatisfy { $0.isASCII && $0.isHexDigit }
    }

    static func generate() -> String {
        var random = SystemRandomNumberGenerator()
        return (0..<32).map { _ in
            String(format: "%02x", UInt8.random(in: .min ... .max, using: &random))
        }.joined()
    }
}
