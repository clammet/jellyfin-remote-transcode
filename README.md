# <img src="macos/AppIcon.svg" width="48" alt="" align="center"> Jellyfin Remote Transcode

Run Jellyfin's on-demand HLS jobs on a second machine without mounting the media library there. Jellyfin handles authorization, playback URLs, playlists, segment requests and cache cleanup. A Rust executable called `jrt` runs in two places. Jellyfin launches it as a bridge for each eligible job, and the remote machine runs it as a persistent FFmpeg worker.

This release targets [Jellyfin Server 12.4](https://github.com/jellyfin/jellyfin/releases/tag/v12.4) and .NET 10. The transport uses Unix process control on Linux and macOS. The integration suite has been run on Apple silicon macOS with Jellyfin FFmpeg 8.1.3.

**Remote mode never falls back to local playback transcoding.** With the plugin loaded and enabled, a missing, busy or unreachable worker, a rejected command or an unsupported job fails the request. Direct play works without the worker. The switch defaults to off. Disabling or removing the plugin restores Jellyfin's normal local behavior.

## Install from the Jellyfin dashboard

The catalog package supports Jellyfin 12.4 on **Linux ARM64** (including a 64-bit Raspberry Pi), **Linux x64** and **Apple silicon macOS**. It includes the server plugin and the native bridge. The [worker](#configure-the-worker-and-server) runs separately.

1. Open **Dashboard → Plugins → Manage Repositories** and select **+**.
2. Name the repository **Remote Transcode**, paste this URL and save.

   ```text
   https://github.com/clammet/jellyfin-remote-transcode/releases/latest/download/manifest.json
   ```

3. Open **Catalog**, select **Remote Transcode** under **General**, install it and restart Jellyfin.
4. [Configure the worker and server](#configure-the-worker-and-server). Leave the repository enabled so Jellyfin can find updates. Restart Jellyfin after installing an update.

If switching from a manual install, stop Jellyfin and move the old `RemoteTranscode` folder out of the plugins directory first. Keep the `configurations` directory. Start Jellyfin and follow the steps above.

### Manual installation and source builds

For a 64-bit Raspberry Pi, download `RemoteTranscode-Linux-arm64.tar.gz` from [GitHub Releases](https://github.com/clammet/jellyfin-remote-transcode/releases/latest). Stop Jellyfin and extract the archive into its plugins directory. The DLL and executable `jrt` must be side by side in the `RemoteTranscode` folder. Ensure the Jellyfin service account can execute the binary and restart Jellyfin.

To build locally, install a current stable Rust toolchain, a .NET SDK capable of building `net10.0`, Python 3.8 or later for the plugin artwork, and Make. Run `make package` for the host platform or `rustup target add aarch64-unknown-linux-musl` followed by `make package-pi` for a 64-bit Pi. Install the resulting archive from `dist` as above.

## Configure the worker and server

1. For the **[macOS menu bar app](#macos-menu-bar-app)**, follow the instructions below and skip to step 4. For a command-line worker, install FFmpeg. The [Jellyfin builds](https://github.com/jellyfin/jellyfin-ffmpeg/releases) are recommended for the full set of filters. On macOS, standard Homebrew FFmpeg also works for common VideoToolbox jobs. Run `make transport` to build `transport/target/release/jrt` with Rust alone. If the platforms match, you can copy the packaged executable instead.
2. Generate a key with `openssl rand -hex 32`. Set the worker’s `JRT_KEY` environment variable to those **64 hexadecimal characters**. Keep a copy in a private service configuration or secret store.
3. Start the worker with the command below. This example selects the first FFmpeg on your PATH. To use a portable build, set `JRT_FFMPEG` to its extracted executable instead. Replace the example private address with an address on the worker. For a single-machine test use `127.0.0.1:9876` on both sides.

```sh
export JRT_FFMPEG="$(command -v ffmpeg)"
./transport/target/release/jrt serve 192.168.1.20:9876 4
```

4. In **Dashboard → Plugins → Remote Transcode**, set the worker host and port, paste the same value into **JRT key**, check **Enable remote transcoding**, and save. **Predictive transcode** is optional. Both switches default to off. Changes apply to new jobs. Select the worker's acceleration settings under **Dashboard → Playback → Transcoding** before starting playback.
5. Play a local video and select a lower playback quality to trigger an HLS transcode. Check the worker for an FFmpeg start and Jellyfin's transcode log for the bridge. A direct play session leaves the worker idle.

Jellyfin stores the key in plain text in an owner-only `.key` file beside the plugin configuration. Protect this directory and its backups. Leave **JRT key** blank to keep a saved key, or paste a replacement and save. If the Jellyfin service already has `JRT_KEY` set, the plugin uses it whenever there is no saved key. Select **Remove saved key** and save to return to that setup.

### macOS menu bar app

On Apple silicon with macOS 14 or later, download and unzip [`RemoteTranscode-macOS-arm64.zip`](https://github.com/clammet/jellyfin-remote-transcode/releases/latest/download/RemoteTranscode-macOS-arm64.zip). The download uses an ad hoc signature and isn't notarized by Apple, so macOS may block it on first launch.

To build locally on macOS 14 or later, install Rust and the Xcode command line tools and run `make app`. This produces **`dist/Remote Transcode.app`** with its own copy of the worker. A native Mac `make package` also builds the app alongside the server archive. The app alone needs no .NET SDK.

1. Move the app to Applications and open it. If macOS says Apple could not verify the app, click **Done**. Only if you trust the download, go to **System Settings → Privacy & Security**, click **Open Anyway** for Remote Transcode and confirm ([Apple's instructions](https://support.apple.com/en-us/102445)). Once the app opens, click the Wi-Fi symbol inside two circular arrows in the menu bar and choose **Settings**.
2. Paste an existing key or click **Generate Key** and **Copy Key**. The app saves the key in plain text in local preferences. Paste the copied value into **JRT key** in the Jellyfin plugin settings.
3. **Listen address** defaults to `0.0.0.0` (all IPv4 interfaces). To restrict the worker to one address, enter a local IPv4 or IPv6 address. Use `127.0.0.1` for this Mac only. In the Jellyfin plugin on a remote server, enter the Mac’s reachable private IP address and the worker’s port. Restrict access to that port to the Jellyfin server.
4. Choose a stream limit. On Apple silicon, check **Automatically update Jellyfin FFmpeg** to download and use Jellyfin’s latest `macarm64` build. You can also use the detected Homebrew FFmpeg or click **Choose** for a custom executable.
5. Click **Save & Start**. The worker starts whenever the app opens. Enable **Open at Login** in the menu bar to start it when you sign in to macOS. If macOS requests approval, follow the link to Login Items in System Settings.

The menu bar icon is dim when the worker is off. The Wi-Fi symbol fills in during active jobs. A warning triangle indicates an error.

Click the icon to see the listener, active streams, predictions and occupied slots. Each job shows upload progress and segments sent. When FFmpeg reports timing, the app also shows encoding speed and an estimated percentage of the requested encode, accounting for a seek. A full upload can finish well before encoding. Stream numbers are local to this worker session. The server keeps the original media paths private.

While open, the Apple silicon app checks daily for app updates and, if enabled, Jellyfin FFmpeg updates. **Check for App Updates** in Settings checks immediately. Downloads can run during jobs. The app installs them once the worker is idle and relaunches itself after an app update. Automatic app updates require a writable app location.

Stopping the worker, saving changed settings or quitting interrupts active jobs. **Stop Worker** lasts until you start the worker again or reopen the app. Avoid running a separate command-line worker on the same address and port.

### Command-line worker settings

| Setting | Effect |
| --- | --- |
| `serve HOST:PORT [MAX_JOBS]` | Listen for TCP connections. The default limit is 4 concurrent jobs. The accepted range is 1–256. |
| `JRT_FFMPEG` | Worker FFmpeg executable. Defaults to `ffmpeg` on the service's PATH. Use a fully resolved path for a custom build. |
| `TMPDIR` | Worker scratch space. Allow room for a full source file per active or predicted job plus pending HLS output. |
| `JRT_KEY` | A unique 32-byte random key encoded as hex, shared by the two services. |

Use a private network and restrict the listening port to the Jellyfin machine. Each connection uses the Noise NNpsk0 handshake and authenticated, encrypted frames. Treat key holders as trusted operators. They can submit media and FFmpeg codec and filter settings. Run the worker as an unprivileged account with limited filesystem access and keep FFmpeg updated.

## Playback behavior

- The plugin decorates Jellyfin's stock `ITranscodeManager` and injects a routed `IMediaEncoder` into the manager and `EncodingHelper`. Leave Jellyfin's local FFmpeg and ffprobe installed for startup checks, library scans and extraction. Avoid other plugins that replace the transcode manager.
- Each bridge sends one file and Jellyfin's encoding arguments over an independent connection. The worker uses private per-job directories, fixed output names and a bounded number of FFmpeg processes. The bridge forwards FFmpeg diagnostics and Jellyfin's pause, resume and stop commands.
- The worker writes a temporary copy as bytes arrive. For streamable inputs it simultaneously feeds the growing copy to FFmpeg. For MP4 and MOV the bridge checks whether the initialization box precedes media data. Tail-indexed MP4, seeks and conservative cases such as AVI and MXF wait for the full file. A failed pipe gets one seekable retry on the same worker with the same encoder before any media is published. A seek outside the cached range can require another full upload.
- Completed MPEG-TS or fragmented MP4 segments, including the fMP4 initialization segment, return to Jellyfin as soon as they are ready. The bridge atomically renames each file to Jellyfin's requested cache path and restores native names in the final VOD playlist. The client keeps using the normal Jellyfin HLS endpoints.
- Remote mode accepts single-file VOD HLS requests. Transcodes for live streams, progressive output, disc sources, external audio, subtitle burn-in and complex filter graphs are rejected. A client that needs one of these modes may report a playback error.

### Replay and resume

In **Dashboard → Plugins → Remote Transcode**, **Enable transcode reuse** defaults to on. Set **Maximum cache size (GiB)** and **Retention after transcoding (minutes)** to positive whole numbers. The defaults are 4 GiB and 1,440 minutes (24 hours). Retention starts when encoding finishes or stops, even if playback continues. Changes apply to new jobs. Disabling reuse bypasses cached segments and stops new entries.

The bridge stores segments under `.jrt-cache` in Jellyfin's transcode directory. It uses hard links, so Jellyfin can delete the original session files without making another copy of the data. The bridge checks expiration and size on cache access. **Clean Remote Transcode cache** runs hourly by default and only cleans the plugin's cache. The oldest entries are evicted first. A single job larger than the limit is skipped.

For retention beyond 24 hours, review the triggers for **Dashboard → Scheduled Tasks → Clean Transcode Directory**. That Jellyfin task can remove files older than a day and also cleans unrelated transcode files. Jellyfin can still clear the directory on startup regardless of those triggers. Caching is best effort and requires a filesystem that supports hard links.

A new session can reuse segments with the same worker, key, source fingerprint and encoding profile. For fixed-length video transcodes with preserved timestamps, a resume can start inside an existing range. Stopping early retains completed MPEG-TS segments. Jellyfin starts a new job when it reaches an uncached segment. Fragmented MP4 requires a finished job so its initialization segment stays paired with the media. Look for `Reusing cached segments` in Jellyfin's FFmpeg log.

For local MKV files, the plugin checks the video track's duration with Jellyfin's ffprobe when building a dynamic playlist. This avoids requesting nonexistent segments when another track outlasts the video. If the duration is missing or ambiguous, Jellyfin's original playlist is used.

### Subtitles and fonts

Keep **Dashboard → Playback → Transcoding → Allow subtitle extraction on the fly** enabled for embedded text tracks. Choose a client that can render subtitles and leave forced burn-in off. Jellyfin can deliver SRT and ASS tracks separately while the worker handles the video. [Subtitle Extract](https://github.com/jellyfin/jellyfin-plugin-subtitleextract) is optional for extracting tracks ahead of playback.

If a server-side FFmpeg wrapper blocks extraction, open **Remote Transcode**, select **Use separate FFmpeg for subtitle and font extraction** and save. This is off by default. While remote transcoding is enabled, only Jellyfin's stock subtitle and attachment services use the separate executable. Playback transcoding still requires the worker.

The option appears when the plugin finds the standard Jellyfin FFmpeg installation on Linux, including the official container. For another installation, set `JRT_SUBTITLE_FFMPEG` in the Jellyfin server environment to the full path of a trusted FFmpeg executable and restart Jellyfin.

If a player crashes during heavily layered karaoke, open **Dashboard → Plugins → Remote Transcode** and set **Simplify layered ASS subtitle effects** to **Selected devices only**. Check the affected device, save and restart playback. If it is missing, sign in on that device and select **Refresh devices**. This requires remote transcoding to be enabled and a worker from build 10 or later.

Selections follow Jellyfin device IDs across users. Other devices, including unidentified clients, receive the original track. An empty selection simplifies nothing. If an app reinstall changes the device ID, select the new entry. **Disabled** is the default. **All devices** keeps the original global behavior for installations that already enabled this option.

The worker collapses repeated clipped copies of the same line into one positioned line and removes animated letters or syllables when the complete text is already underneath. Normal karaoke timing on other lines, dialogue and signs are left alone. This targets two common effects and cannot guarantee a bitmap limit for arbitrary ASS scripts.

The plugin sends the requested track over a separate encrypted connection, including when video segments come from cache. This uses no video slot and leaves original files and Jellyfin's extraction cache intact. It cannot change subtitles read directly from a video file by the player. An unavailable or incompatible worker, invalid UTF-8, or a track over 16 MiB or 200,000 lines causes the ASS request to return HTTP 503 to avoid sending crash-prone subtitles. Other subtitle formats do not use this option.

## Hardware acceleration

For a Raspberry Pi server and a Mac worker, select **Apple VideoToolBox** under **Dashboard → Playback → Transcoding** and check **Enable hardware encoding**. Select the input codecs for hardware decoding separately. Leave acceleration off for CPU transcoding on the worker.

Jellyfin normally checks local encoder availability even after you select a hardware backend. For remote HLS video requests the plugin overrides that check before Jellyfin constructs encoder-specific arguments. It checks the resulting encoder against your selection and adds worker device and decoding arguments when the server's OS omits them. For example, H.264 encoding with VideoToolbox requests `h264_videotoolbox` even if the server has no VideoToolbox support. If the worker cannot run that encoder the job fails. Stream copy still bypasses video encoding.

The worker needs the selected hardware, drivers and matching FFmpeg codecs. There is no automatic device discovery. Jellyfin may generate software filters such as scaling when the server lacks a hardware filter pipeline. These filters run on the worker too.

On Apple silicon, Homebrew FFmpeg 9.1 passed the H.264 VideoToolbox HLS test with scaling. It lacks the `tonemap_videotoolbox` and `overlay_videotoolbox` filters present in the portable 8.1.3-Jellyfin build. Use the portable build if Jellyfin requests those filters. See [Jellyfin's Mac acceleration guide](https://jellyfin.org/docs/general/post-install/transcoding/hardware-acceleration/apple/).

## Predictive transcode

During the last 90 seconds of an eligible HLS video, the plugin uses the next item in the client's reported queue. If there is no next queue entry, it checks Jellyfin's episode order for the current user. It requires playback progress, a play-session ID, a known duration, access to the next video and transcoding permissions.

The plugin checks for cached segments first. Otherwise the worker starts a speculative job at segment zero. The plugin uses Jellyfin's bitrate calculation for the next video and follows the next audio track's bitrate when the current request follows the source audio rate. A matching request takes over the same job, even during upload. The file path fingerprint, modification time, length and normalized FFmpeg arguments must match. Different quality, track selection or a seek can cause a miss. A successful handoff logs `Using predicted transcode` in Jellyfin’s FFmpeg log.

With reuse enabled, an updated worker encodes the whole next video and sends it to the server cache. A finished prediction releases its slot and follows the same size and retention settings as playback. Allow temporary space for the input and encoded video on the worker and for the incoming video on the server. With reuse off or an older worker, the encoder pauses after two segments and unclaimed predictions expire after three minutes.

At least one worker slot is reserved from predictions, so set the job limit to at least two to use this feature. Prediction can transfer an entire file that the user never plays. Disabling the toggle prevents new predictions and lets existing work finish or expire.

## Publishing

Every push to `main` runs the Release workflow. It publishes the Pi archive, Mac app, `RemoteTranscode-Jellyfin.zip` and `manifest.json` together in [GitHub Releases](https://github.com/clammet/jellyfin-remote-transcode/releases). No GitHub Pages configuration or separate manifest commit is required.

The workflow appends the build number to the project's three-part plugin version and uses the Jellyfin.Controller dependency for the target ABI. The stable repository URL follows the latest release. Each manifest advertises one build and pins its ZIP URL and checksum to that release. Keep the packages, `manifest.json` and the generated `RemoteTranscode.png` catalog image together when publishing manually.

## Verification

Run `make check` for the plugin build, Rust formatting, Clippy and unit tests. On macOS this also checks the app’s property list and Swift sources. For the full suite, install Python 3, set `JELLYFIN` to the Jellyfin server executable and `JRT_FFMPEG` to Jellyfin FFmpeg with its matching ffprobe alongside it, then run `make integration`.

To test a published build, set `JRT_TEST_REPOSITORY` to the trusted manifest URL above and run `python3 tests/jellyfin.py` with the same environment and a built worker. The test installs through Jellyfin's package API, checks the executable permission and restarts the disposable server before testing playback.

The tests generate temporary videos and run a disposable server and worker on loopback. They decode real HLS responses, exercise queue and episode prediction, check that failures never launch local playback transcoding, and verify direct play during an outage. The transport test withholds half an upload to test early segment delivery, concurrent seeks and adoption of an in-progress job. It checks the app’s status feed during these operations, pause and resume, cancellation and shutdown.

On a Mac, run `JRT_TEST_VIDEOTOOLBOX=1 python3 tests/jellyfin.py` to hide VideoToolbox from Jellyfin's server probes, verify the worker's actual hardware arguments, and check that selecting an unavailable encoder fails. Set `JRT_TEST_WORKER_FFMPEG` to a different FFmpeg executable to test that build on the worker while keeping Jellyfin's own FFmpeg on the server.
