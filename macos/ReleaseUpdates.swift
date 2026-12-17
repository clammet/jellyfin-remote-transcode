import CryptoKit
import Darwin
import Foundation

enum ReleaseUpdates {
    enum Kind: String {
        case app, ffmpeg

        var lastCheckKey: String { "lastUpdateCheck.\(rawValue)" }

        private var repository: String {
            switch self {
            case .app: "clammet/jellyfin-remote-transcode"
            case .ffmpeg: "jellyfin/jellyfin-ffmpeg"
            }
        }

        var supported: Bool {
            #if arch(arm64)
            return true
            #else
            return false
            #endif
        }

        var destination: URL {
            switch self {
            case .app:
                Bundle.main.bundleURL.resolvingSymlinksInPath()
            case .ffmpeg:
                URL.applicationSupportDirectory
                    .appending(path: "Remote Transcode", directoryHint: .isDirectory)
                    .appending(path: "Jellyfin FFmpeg", directoryHint: .isDirectory)
            }
        }

        var installedVersion: String? {
            switch self {
            case .app:
                return Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String
            case .ffmpeg:
                guard ReleaseUpdates.ffmpegExecutable != nil else { return nil }
                return try? String(contentsOf: destination.appending(path: "release"), encoding: .utf8)
            }
        }

        private var endpoint: URL {
            URL(string: "https://api.github.com")!.appending(path: "repos/\(repository)/releases")
        }

        private func asset(in release: Release) -> Asset? {
            guard !release.draft, !release.prerelease else { return nil }
            let name: String
            switch self {
            case .app:
                name = "RemoteTranscode-macOS-arm64.zip"
            case .ffmpeg:
                guard release.tag.first == "v" else { return nil }
                name = "jellyfin-ffmpeg_\(release.tag.dropFirst())_portable_macarm64-gpl.tar.xz"
            }
            return release.assets.first { $0.name == name }
        }

        private func latest() async throws -> (Release, Asset)? {
            let (data, response) = try await URLSession.shared.data(from: endpoint.appending(path: "latest"))
            if self == .app, (response as? HTTPURLResponse)?.statusCode == 404 { return nil }
            try checkResponse(response)
            let release = try JSONDecoder().decode(Release.self, from: data)
            if let asset = asset(in: release) { return (release, asset) }
            guard self == .ffmpeg else {
                throw UpdateError("The latest app release has no Apple silicon download.")
            }
            // A release can be published before its portable builds are uploaded.
            for page in 1... {
                let url = endpoint.appending(queryItems: [
                    URLQueryItem(name: "per_page", value: "30"),
                    URLQueryItem(name: "page", value: String(page))
                ])
                let (data, response) = try await URLSession.shared.data(from: url)
                try checkResponse(response)
                let releases = try JSONDecoder().decode([Release].self, from: data)
                for release in releases {
                    if let asset = asset(in: release) { return (release, asset) }
                }
                if releases.count < 30 { break }
            }
            throw UpdateError("No Jellyfin FFmpeg release has an Apple silicon download.")
        }

        func prepare(after currentVersion: String?, at destination: URL) async throws -> StagedUpdate? {
            guard let (release, asset) = try await latest() else { return nil }
            let version: String
            switch self {
            case .app:
                guard release.tag.hasPrefix("build-"),
                      let build = Int(release.tag.dropFirst("build-".count)) else {
                    throw UpdateError("The latest app release has an invalid build number.")
                }
                guard build > (currentVersion.flatMap(Int.init) ?? 0) else { return nil }
                version = String(build)
            case .ffmpeg:
                version = release.tag
                if let currentVersion, version.compare(currentVersion, options: .numeric) != .orderedDescending {
                    return nil
                }
            }

            guard asset.downloadURL.scheme == "https", asset.downloadURL.host == "github.com",
                  asset.downloadURL.path == "/\(repository)/releases/download/\(release.tag)/\(asset.name)",
                  let digest = asset.digest else {
                throw UpdateError("GitHub did not provide a verifiable download.")
            }

            let files = FileManager.default
            let parent = destination.deletingLastPathComponent()
            if self == .ffmpeg {
                try files.createDirectory(at: parent, withIntermediateDirectories: true)
            }
            guard files.isWritableFile(atPath: parent.path) else {
                throw UpdateError("The update needs write access to \(parent.path).")
            }
            let root = try files.url(for: .itemReplacementDirectory, in: .userDomainMask,
                                     appropriateFor: parent, create: true)
            do {
                let (download, response) = try await URLSession.shared.download(from: asset.downloadURL)
                defer { try? files.removeItem(at: download) }
                try checkResponse(response)
                try verify(download, assetSize: asset.size, digest: digest)

                let payload: URL
                switch self {
                case .app:
                    try run("ditto", ["-x", "-k", download.path, root.path])
                    payload = root.appending(path: "Remote Transcode.app", directoryHint: .isDirectory)
                    guard let bundle = Bundle(url: payload), bundle.bundleIdentifier == Bundle.main.bundleIdentifier,
                          bundle.object(forInfoDictionaryKey: "CFBundleVersion") as? String == version,
                          bundle.url(forAuxiliaryExecutable: "jrt") != nil else {
                        throw UpdateError("The downloaded app has unexpected bundle metadata.")
                    }
                    try run("codesign", ["--verify", "--strict", "--deep", payload.path])
                case .ffmpeg:
                    payload = root.appending(path: "ffmpeg", directoryHint: .isDirectory)
                    try files.createDirectory(at: payload, withIntermediateDirectories: false)
                    try run("tar", ["-xf", download.path, "-C", payload.path])
                    guard let ffmpeg = executable("ffmpeg", in: payload),
                          let ffprobe = executable("ffprobe", in: payload) else {
                        throw UpdateError("The archive is missing executable FFmpeg tools.")
                    }
                    try runExecutable(ffmpeg, ["-version"])
                    try runExecutable(ffprobe, ["-version"])
                    try version.write(to: payload.appending(path: "release"), atomically: true, encoding: .utf8)
                }
                return StagedUpdate(root: root, payload: payload, version: version)
            } catch {
                try? files.removeItem(at: root)
                throw error
            }
        }
    }

    struct StagedUpdate {
        let root: URL
        let payload: URL
        let version: String

        func install(at destination: URL) throws {
            if FileManager.default.fileExists(atPath: destination.path) {
                try swap(with: destination)
            } else {
                try FileManager.default.moveItem(at: payload, to: destination)
            }
        }

        // The staged directory lives on the destination volume. After a swap it
        // holds the previous installation, which can be swapped back on failure.
        func swap(with destination: URL) throws {
            guard renameatx_np(AT_FDCWD, payload.path, AT_FDCWD, destination.path, UInt32(RENAME_SWAP)) == 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }
        }

        func discard() {
            try? FileManager.default.removeItem(at: root)
        }
    }

    static var ffmpegExecutable: String? { executable("ffmpeg", in: Kind.ffmpeg.destination) }

    private struct Release: Decodable {
        let tag: String
        let draft, prerelease: Bool
        let assets: [Asset]

        enum CodingKeys: String, CodingKey {
            case tag = "tag_name"
            case draft, prerelease, assets
        }
    }

    private struct Asset: Decodable {
        let name: String
        let digest: String?
        let size: Int
        let downloadURL: URL

        enum CodingKeys: String, CodingKey {
            case name, digest, size
            case downloadURL = "browser_download_url"
        }
    }

    private struct UpdateError: LocalizedError {
        let errorDescription: String?

        init(_ message: String) { errorDescription = message }
    }

    private static func checkResponse(_ response: URLResponse) throws {
        guard let response = response as? HTTPURLResponse, response.url?.scheme == "https" else {
            throw UpdateError("The update server returned an invalid response.")
        }
        guard response.statusCode == 200 else {
            throw UpdateError("The update server returned HTTP \(response.statusCode).")
        }
    }

    private static func verify(_ download: URL, assetSize: Int, digest: String) throws {
        guard assetSize > 0, try download.resourceValues(forKeys: [.fileSizeKey]).fileSize == assetSize else {
            throw UpdateError("The update download is incomplete.")
        }
        let file = try FileHandle(forReadingFrom: download)
        defer { try? file.close() }
        var sha256 = SHA256()
        while let data = try file.read(upToCount: 1024 * 1024), !data.isEmpty {
            sha256.update(data: data)
        }
        guard "sha256:\(sha256.finalize().map { String(format: "%02x", $0) }.joined())" == digest else {
            throw UpdateError("The update failed its SHA-256 check.")
        }
    }

    private static func executable(_ name: String, in directory: URL) -> String? {
        let url = directory.appending(path: name)
        guard (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
              FileManager.default.isExecutableFile(atPath: url.path) else { return nil }
        return url.path
    }

    private static func run(_ tool: String, _ arguments: [String]) throws {
        try runExecutable(URL(fileURLWithPath: NSOpenStepRootDirectory()).appending(path: "usr/bin/\(tool)").path,
                          arguments)
    }

    private static func runExecutable(_ executable: String, _ arguments: [String]) throws {
        let process = Process()
        let url = URL(fileURLWithPath: executable)
        process.executableURL = url
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            throw UpdateError("\(url.lastPathComponent) failed while preparing the update.")
        }
    }
}
