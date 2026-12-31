"""Start a disposable Jellyfin 12.4 instance and exercise the real HLS controller."""
import json
import os
from pathlib import Path
import platform
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from contextlib import ExitStack, contextmanager

ROOT = Path(__file__).resolve().parents[1]
JRT = ROOT / "transport/target/release/jrt"
DLL = ROOT / "plugin/bin/Release/net10.0/Jellyfin.Plugin.RemoteTranscode.dll"
PLUGIN = "Plugins/ce6c4aeb-57d3-4b58-84c7-3bef893a96bd"
CONFIG = f"{PLUGIN}/Configuration"
FFMPEG = Path(shutil.which(os.environ.get("JRT_FFMPEG", "ffmpeg"))).resolve()
VIDEOTOOLBOX = os.environ.get("JRT_TEST_VIDEOTOOLBOX") == "1"


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def process(cmd, log, env):
    with log.open("wb") as output:
        child = subprocess.Popen(cmd, stdout=output, stderr=subprocess.STDOUT, env=env)
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def until(predicate, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.2)
    raise TimeoutError(predicate)


def record_ffmpeg(folder, role):
    # Record actual playback processes, including any retries. Mask only server probes.
    shim = folder / role / "ffmpeg"
    shim.parent.mkdir()
    if role == "server":
        shim.with_name("ffprobe").symlink_to(FFMPEG.with_name("ffprobe"))
    shim.write_text(f"#!{sys.executable}\n" + r"""
import json, os, subprocess, sys
from pathlib import Path

args = sys.argv[1:]
folder = Path(__file__).parent
ffmpeg = os.environ["JRT_TEST_REAL_FFMPEG"]
if folder.name == "server" and ("-c:s" in args or any(a.startswith("-dump_attachment:") for a in args)):
    sys.exit(1)  # Simulate a server wrapper that blocks extraction.
if folder.name == "subtitles" or "-codec:v:0" in args or "-hls_segment_filename" in args:
    with (folder / "calls.jsonl").open("a") as calls:
        print(json.dumps(args), file=calls)
if folder.name == "server" and os.environ.get("JRT_TEST_VIDEOTOOLBOX") == "1" and set(args).intersection(
        {"-encoders", "-hwaccels", "-decoders", "-filters"}):
    result = subprocess.run([ffmpeg, *args], capture_output=True)
    for stream, data in [(sys.stdout, result.stdout), (sys.stderr, result.stderr)]:
        stream.buffer.writelines(line for line in data.splitlines(True) if b"videotoolbox" not in line.lower())
    sys.exit(result.returncode)
os.execv(ffmpeg, [ffmpeg, *args])
""")
    shim.chmod(0o755)
    return shim


def run(folder):
    port = free_port()
    endpoint = f"127.0.0.1:{free_port()}"
    repository = os.environ.get("JRT_TEST_REPOSITORY")
    plugins = folder / "data/plugins"
    if not repository:
        manual = plugins / "RemoteTranscode"
        manual.mkdir(parents=True)
        bridge = Path(shutil.copy2(JRT, manual))
        shutil.copy2(DLL, manual)
    config = folder / "config"
    config.mkdir()
    (config / "network.xml").write_text(
        f"<NetworkConfiguration><InternalHttpPort>{port}</InternalHttpPort>"
        "<LocalNetworkAddresses><string>127.0.0.1</string></LocalNetworkAddresses>"
        "<AutoDiscovery>false</AutoDiscovery><EnableRemoteAccess>false</EnableRemoteAccess>"
        "</NetworkConfiguration>"
    )
    media = folder / "media"
    media.mkdir()
    for name, flags in [("Aurora", ["-movflags", "+faststart"]), ("Borealis", [])]:
        subprocess.run([FFMPEG, "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
                        "-f", "lavfi", "-i", "sine", "-t", "12", "-c:v", "libx264", "-preset", "ultrafast",
                        "-crf", "23" if flags else "32", "-c:a", "aac", "-b:a", "96k" if flags else "72k",
                        *flags, media / f"{name}.mp4"], check=True)
    env = dict(os.environ, JRT_TEST_REAL_FFMPEG=str(FFMPEG),
               JRT_SUBTITLE_FFMPEG=str(record_ffmpeg(folder, "subtitles")))
    env.pop("JRT_KEY", None)
    key = secrets.token_hex(32)
    worker_env = dict(env, JRT_KEY=key, JRT_FFMPEG=str(record_ffmpeg(folder, "worker")),
                      JRT_TEST_REAL_FFMPEG=shutil.which(os.environ.get("JRT_TEST_WORKER_FFMPEG", str(FFMPEG))))
    server = [os.environ["JELLYFIN"], "--nowebclient", "--nonetchange", "--ffmpeg", record_ffmpeg(folder, "server"),
              "-d", folder / "data", "-C", folder / "cache", "-c", config, "-l", folder / "logs"]
    auth = 'MediaBrowser Client="JRT", Device="Test", DeviceId="jrt", Version="1"'

    def api(path, body=None, *, authorization=None, **params):
        url = f"http://127.0.0.1:{port}/{path}?" + urllib.parse.urlencode(params)
        request = urllib.request.Request(url, headers={"Authorization": authorization or auth, "Content-Type": "application/json"},
                                         data=json.dumps(body).encode() if body is not None else None)
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                data = response.read()
                return json.loads(data) if data and "json" in response.headers.get_content_type() else data
        except urllib.error.HTTPError as error:
            raise RuntimeError(path, error.code, error.read()[:512]) from error

    def started():
        if instance.poll() is not None:
            raise RuntimeError("server stopped")
        try:
            return "Startup complete" in (folder / "server.log").read_text() and bool(api("System/Info/Public"))
        except (OSError, RuntimeError):
            return False

    def videos(kind="Video"):
        return api("Items", Recursive=True, IncludeItemTypes=kind, SortBy="SortName")["Items"]

    def add_library(name, collection, path, kind, count=2):
        api("Library/VirtualFolders", {"LibraryOptions": {
            "EnableRealtimeMonitor": False, "EnablePhotos": False, "EnableInternetProviders": False}},
            name=name, collectionType=collection, paths=path, refreshLibrary=True)
        # A fresh library can take one scan to register its root folder.
        time.sleep(1)
        if not videos(kind):
            api("Library/Refresh", {})
        until(lambda: len(videos(kind)) == count and all(v.get("RunTimeTicks") for v in videos(kind)))
        return [v["Id"] for v in videos(kind)]

    def segment(item, session, ext="ts", index=0, **options):
        path = "main.m3u8" if index is None else f"hls1/main/{index}.{ext}"
        if index is not None:
            options.update(RuntimeTicks=max(0, index)*30000000, ActualSegmentLengthTicks=30000000)
        return api(f"Videos/{item}/{path}", MediaSourceId=item,
                   PlaySessionId=session, DeviceId="jrt", SegmentContainer=ext, SegmentLength=3,
                   MaxWidth=256 if VIDEOTOOLBOX else 320,
                   VideoCodec="h264", AudioCodec="aac", VideoBitRate=options.pop("VideoBitRate", 450000),
                   AudioBitRate=options.pop("AudioBitRate", 96000),
                   AllowVideoStreamCopy=False, AllowAudioStreamCopy=False, EnableAutoStreamCopy=False, **options)

    def decode(data):
        subprocess.run([FFMPEG, "-loglevel", "error", "-xerror", "-i", "pipe:0", "-frames:v", "1",
                        "-f", "null", "-"], input=data, check=True)

    @contextmanager
    def expect_failure(status_codes=range(500, 600)):
        try:
            yield
        except RuntimeError as error:
            assert error.args[1] in status_codes, error
        else:
            raise AssertionError("Jellyfin unexpectedly served a blocked request")

    def select_hardware(backend):
        path = "System/Configuration/encoding"
        api(path, dict(api(path), HardwareAccelerationType=backend, EnableHardwareEncoding=True,
                       HardwareDecodingCodecs=["h264"]))

    def worker_calls():
        return [json.loads(line) for line in (folder / "worker/calls.jsonl").read_text().splitlines()]

    local = folder / "server/calls.jsonl"
    worker_log = folder / "worker.log"
    with process([JRT, "serve", endpoint], worker_log, worker_env), ExitStack() as server_stack:
        instance = server_stack.enter_context(process(server, folder / "server.log", env))
        until(started, 60)
        password = secrets.token_hex(16)
        api("Startup/User")
        api("Startup/User", {"Name": "test", "Password": password})
        api("Startup/Complete", {})
        login = api("Users/AuthenticateByName", {"Username": "test", "Pw": password})
        auth += f', Token="{login["AccessToken"]}"'
        if repository:
            api("Repositories", [{"Name": "Test", "Url": repository, "Enabled": True}])
            package = api("Packages/Remote%20Transcode")
            version = package["versions"][0]["version"]
            api("Packages/Installed/Remote%20Transcode", {}, assemblyGuid=package["guid"], version=version)
            system = "osx" if sys.platform == "darwin" else "linux"
            arch = "x64" if platform.machine() == "x86_64" else "arm64"
            bridge = plugins / f"Remote Transcode_{version}" / f"jrt-{system}-{arch}"
            assert os.access(bridge, os.X_OK), bridge
            server_stack.close()
            instance = server_stack.enter_context(process(server, folder / "server.log", env))
            until(started, 60)
            print(f"Installed Remote Transcode {version} from {repository} and restarted Jellyfin")
        api("web/ConfigurationPage", name="Remote Transcode")
        settings = api(CONFIG)
        assert not settings["Enabled"] and not settings["HasSavedKey"] and not settings["HasEnvironmentKey"]
        assert settings["SubtitleFFmpegAvailable"] and not settings["UseSubtitleFFmpeg"]
        assert not settings["SimplifyAssEffects"] and not settings["SimplifyAssSelectedOnly"]
        assert settings["SimplifyAssDeviceIds"] == []
        assert settings["EnableTranscodeReuse"] and settings["MaxCacheSizeGiB"] == 4
        assert settings["CacheRetentionMinutes"] == 1440
        image = api(f"{PLUGIN}/{settings['PluginVersion']}/Image")
        if repository:
            assert image.startswith(b"\x89PNG")
        else:
            assert b"<svg" in image
        api(CONFIG, dict(settings, JrtKey=secrets.token_hex(32)))
        api(CONFIG, dict(settings, JrtKey=key))
        settings = api(CONFIG)
        assert settings["HasSavedKey"] and key not in json.dumps(settings)
        key_file, = plugins.glob("configurations/*.key")
        assert key_file.stat().st_mode & 0o077 == 0
        assert all(key not in path.read_text() for path in key_file.parent.glob("*.xml"))
        settings.update(Enabled=True, Worker=endpoint, PredictiveTranscode=True,
                        MaxCacheSizeGiB=2, CacheRetentionMinutes=2160)
        api(CONFIG, settings)
        if VIDEOTOOLBOX:
            select_hardware("videotoolbox")
        first, second = add_library("Local Media", "homevideos", media, "Video")
        session = secrets.token_hex(16)
        decode(segment(first, session))
        assert "FFmpeg running (pipe)" in worker_log.read_text()
        playing = dict(ItemId=first, MediaSourceId=first, PlaySessionId=session, PlayMethod="Transcode",
                       NowPlayingQueue=[{"Id": first}, {"Id": second}], PositionTicks=0, CanSeek=True)
        api("Sessions/Playing", playing)
        api("Sessions/Playing/Progress", dict(playing, PositionTicks=80000000))
        until(lambda: "FFmpeg running (file)" in worker_log.read_text(), 10)
        api("Sessions/Playing/Stopped", dict(playing, PositionTicks=80000000))
        decode(segment(second, secrets.token_hex(16)))
        assert worker_log.read_text().count("FFmpeg running") == 2, "prediction was not reused"
        session = secrets.token_hex(16)
        init = segment(first, session, "mp4", -1)
        decode(init + segment(first, session, "mp4"))
        assert worker_log.read_text().count("FFmpeg running") == 3
        until(lambda: len(list((folder / "cache").glob("transcodes/.jrt-cache/*"))) == 3, 5)
        # A previous evening's segments survive the configured overnight window.
        evening = time.time() - 16 * 3600
        for entry in (folder / "cache/transcodes/.jrt-cache").iterdir():
            os.utime(entry, (evening, evening))
        decode(segment(first, secrets.token_hex(16), index=2))
        replay = secrets.token_hex(16)
        decode(segment(first, replay, "mp4", -1) + segment(first, replay, "mp4"))
        assert worker_log.read_text().count("FFmpeg running") == 3, "replay or resume started a new encode"
        # Run the plugin's own maintenance without another playback request.
        cleanup, = [t for t in api("ScheduledTasks") if t["Key"] == "RemoteTranscodeCacheCleanup"]
        cache = folder / "cache/transcodes/.jrt-cache"
        expired = time.time() - 40 * 3600
        for entry in cache.iterdir():
            os.utime(entry, (expired, expired))
        api(f"ScheduledTasks/Running/{cleanup['Id']}", {})
        until(lambda: not list(cache.iterdir()), 5)
        assert not local.exists(), "a remote request ran FFmpeg on the server"
        assert key not in (folder / "server.log").read_text()
        assert all(key not in path.read_text() for path in (folder / "logs").glob("FFmpeg*"))
        api(CONFIG, dict(settings, Enabled=False))
        decode(segment(second, secrets.token_hex(16)))
        assert worker_log.read_text().count("FFmpeg running") == 3, "disabled plugin started a remote job"
        native_args = json.loads(local.read_text())
        if VIDEOTOOLBOX:
            assert native_args[native_args.index("-codec:v:0") + 1] == "libx264", native_args
        api(CONFIG, dict(settings, Worker=f"127.0.0.1:{free_port()}"))
        with expect_failure():
            segment(first, secrets.token_hex(16))
        direct = api(f"Videos/{first}/stream", Static=True, MediaSourceId=first)
        assert direct == (media / "Aurora.mp4").read_bytes()
        api(CONFIG, dict(settings, Worker="invalid"))
        with expect_failure():
            segment(second, secrets.token_hex(16))
        api(CONFIG, settings)
        with expect_failure():
            api(f"Videos/{second}/stream.mp4", MediaSourceId=second, PlaySessionId=secrets.token_hex(16),
                VideoCodec="h264", AudioCodec="aac", VideoBitRate=450000, MaxWidth=256,
                AllowVideoStreamCopy=False, AllowAudioStreamCopy=False, EnableAutoStreamCopy=False)
        missing = bridge.rename(bridge.with_suffix(".missing"))
        with expect_failure():
            segment(first, secrets.token_hex(16))
        missing.rename(bridge)
        assert json.loads(local.read_text()) == native_args
        assert worker_log.read_text().count("FFmpeg running") == 3

        # Restart with a service key and clear the plugin override before the next jobs.
        api(CONFIG, dict(settings, SimplifyAssEffects=True, SimplifyAssSelectedOnly=True,
                         SimplifyAssDeviceIds=["jrt", "offline"]))
        server_stack.close()
        instance = server_stack.enter_context(process(server, folder / "server.log", dict(env, JRT_KEY=key)))
        until(started, 60)
        settings = api(CONFIG)
        assert settings["MaxCacheSizeGiB"] == 2 and settings["CacheRetentionMinutes"] == 2160
        assert settings["HasSavedKey"] and settings["HasEnvironmentKey"]
        assert settings["SimplifyAssSelectedOnly"] and settings["SimplifyAssDeviceIds"] == ["jrt", "offline"]
        api(CONFIG, dict(settings, ClearJrtKey=True, SimplifyAssEffects=False))
        assert not api(CONFIG)["HasSavedKey"] and not key_file.exists()

        # No queue supplied. Jellyfin's episode order should provide the next video.
        shows = folder / "shows"
        season = shows / "Test Series" / "Season 01"
        season.mkdir(parents=True)
        shutil.copy(media / "Aurora.mp4", season / "Test Series S01E01.mp4")
        shutil.copy(media / "Borealis.mp4", season / "Test Series S01E02.mp4")

        # Give a separate episode two text tracks and an identifiable font attachment.
        subtitle = folder / "dialogue.srt"
        subtitle.write_text("1\n00:00:01,000 --> 00:00:03,000\nEmbedded dialogue\n\n2\n00:00:16,000 --> 00:00:20,000\nLate cue\n")
        styled = subtitle.with_suffix(".ass")
        subprocess.run([FFMPEG, "-loglevel", "error", "-i", subtitle, styled], check=True)
        with styled.open("a") as track:
            for y in range(16):
                track.write("Dialogue: 1,0:00:04.00,0:00:06.00,Default,,0,0,0,,"
                            f"{{\\clip(0,{y},100,{y+1})\\pos(50,10)}}{{\\k30}}Layered, text\n")
            track.write("Dialogue: 1,0:00:07.00,0:00:09.00,Default,,0,0,0,,{\\pos(60,20)}Stay\n")
            for letter in "Stay":
                track.write("Dialogue: 2,0:00:07.00,0:00:09.50,Default,,0,0,0,,"
                            "{\\move(0,0,5,5)\\alpha&HFF&\\t(\\alpha&H00&)}" + letter + "\n")
        font = folder / "sample.ttf"
        font.write_bytes(secrets.token_bytes(256))
        subprocess.run([FFMPEG, "-loglevel", "error", "-i", media / "Aurora.mp4", "-i", styled, "-i", subtitle,
                        "-map", "0", "-map", "1", "-map", "2", "-c", "copy",
                        "-attach", font, "-metadata:s:t", "mimetype=application/x-truetype-font",
                        season / "Test Series S01E03.mkv"], check=True)
        first, second, third = add_library("Shows", "tvshows", shows, "Episode", count=3)
        # The container outlasts the only video by eight seconds. Every
        # advertised segment must be backed by a video keyframe.
        playlist = segment(third, secrets.token_hex(16), index=None).decode()
        assert len([s for s in playlist.splitlines() if s.startswith("hls1/main/")]) == 4, playlist
        source = f"Videos/{third}/{third}"
        extraction_log = folder / "subtitles/calls.jsonl"
        with expect_failure({404}):
            api(f"{source}/Subtitles/2/0/Stream.ass")
        assert not extraction_log.exists()
        api(CONFIG, dict(api(CONFIG), UseSubtitleFFmpeg=True))
        track_url = f"{source}/Subtitles/2/0/Stream.ass"
        original = api(track_url)
        assert original.count(b"Layered, text") == 16 and original.count(b"\\move(") == 4
        # Same account and display name, different device IDs. Use the device list
        # the dashboard sees and test requests that send only a login token.
        other = api("Users/AuthenticateByName", {"Username": "test", "Pw": password},
                    authorization='MediaBrowser Client="JRT", Device="Test", DeviceId="jrt-web", Version="1"')
        other_auth = f'MediaBrowser Token="{other["AccessToken"]}"'
        device_ids = {device["Id"] for device in api("Devices")["Items"]}
        assert {"jrt", "jrt-web"} <= device_ids
        api(CONFIG, dict(api(CONFIG), SimplifyAssEffects=True))
        for url in (track_url, f"{source}/Subtitles/2/Stream.ass"):
            filtered = api(url)
            assert filtered.count(b"Layered, text") == 1 and b"\\clip(" not in filtered
            assert b"\\move(" not in filtered and b"Stay" in filtered and b"Embedded dialogue" in filtered
            assert api(url, authorization=other_auth) == original
        assert api(track_url, authorization=f'MediaBrowser Token="{login["AccessToken"]}"') == filtered
        api(CONFIG, dict(api(CONFIG), Worker=f"127.0.0.1:{free_port()}"))
        with expect_failure({503}):
            api(track_url)
        assert api(track_url, authorization=other_auth) == original
        api(CONFIG, dict(api(CONFIG), SimplifyAssDeviceIds=[]))
        assert api(track_url) == original
        # An older configuration has only the original global toggle.
        legacy = api(CONFIG)
        del legacy["SimplifyAssSelectedOnly"], legacy["SimplifyAssDeviceIds"]
        api(CONFIG, dict(legacy, Worker=endpoint))
        assert api(track_url, authorization=other_auth) == filtered
        api(CONFIG, dict(api(CONFIG), Worker=f"127.0.0.1:{free_port()}"))
        assert b"Embedded dialogue" in api(f"{source}/Subtitles/3/0/Stream.subrip")
        assert api(f"{source}/Attachments/4") == font.read_bytes()
        api(CONFIG, dict(api(CONFIG), SimplifyAssEffects=False, Worker=endpoint))
        assert api(track_url) == original
        with expect_failure():
            segment(third, secrets.token_hex(16), SubtitleStreamIndex=2, SubtitleMethod="Encode")
        decode(segment(third, secrets.token_hex(16), SubtitleStreamIndex=2, SubtitleMethod="External"))
        assert worker_log.read_text().count("FFmpeg running") == 4

        # Simulate a client whose audio rate tracks each file and whose
        # video cap lets Jellyfin compute different per-source video rates.
        def source_rates(item):
            streams = api(f"Items/{item}/PlaybackInfo")["MediaSources"][0]["MediaStreams"]
            return dict(VideoBitRate=20000000, AudioBitRate=streams[1]["BitRate"])

        current, following = source_rates(first), source_rates(second)
        assert current != following
        session = secrets.token_hex(16)
        decode(segment(first, session, **current))
        playing = dict(ItemId=first, MediaSourceId=first, PlaySessionId=session, PlayMethod="Transcode",
                       PositionTicks=0, CanSeek=True)
        api("Sessions/Playing", playing)
        api("Sessions/Playing/Progress", dict(playing, PositionTicks=80000000))
        until(lambda: worker_log.read_text().count("FFmpeg running") == 6, 10)
        # Let prediction finish unclaimed, then simulate returning the next day.
        until(lambda: len(list(cache.glob("*/complete"))) == 3, 10)
        for entry in cache.iterdir():
            os.utime(entry, (evening, evening))
        decode(segment(second, secrets.token_hex(16), index=3, **following))
        calls = worker_calls()
        assert len(calls) == 6, (calls[-2:], [p.name for p in cache.iterdir()])
        rate = "-b:v" if VIDEOTOOLBOX else "-maxrate"
        assert len({args[args.index(rate) + 1] for args in calls[-2:]}) == 2
        api(CONFIG, dict(api(CONFIG), EnableTranscodeReuse=False))
        decode(segment(first, secrets.token_hex(16), **current))
        calls = worker_calls()
        assert len(calls) == 7, "disabled reuse still served cached segments"
        if VIDEOTOOLBOX:
            for args in calls:
                assert args[args.index("-codec:v:0") + 1] == "h264_videotoolbox", args
                assert args[args.index("-hwaccel") + 1] == "videotoolbox", args
            # A Mac lacks NVENC. An unavailable selection must reach FFmpeg
            # unchanged and fail, including on any seekable input retry.
            select_hardware("nvenc")
            with expect_failure():
                segment(first, secrets.token_hex(16))
            rejected = worker_calls()[len(calls):]
            assert rejected
            for args in rejected:
                assert args[args.index("-codec:v:0") + 1] == "h264_nvenc", args
        assert json.loads(local.read_text()) == native_args
        extraction = [json.loads(line) for line in extraction_log.read_text().splitlines()]
        assert all(("-vn" in args and "-an" in args) or args[0].startswith("-dump_attachment:") for args in extraction)
        print("Jellyfin TS, fMP4, subtitles, attachments, prediction, toggle and remote-only failures passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        try:
            run(Path(temp))
        except Exception:
            for path in list(Path(temp).glob("*.log")) + list(Path(temp).glob("logs/FFmpeg*")):
                print(path.name, path.read_text(errors="replace")[-3500 if path.name == "server.log" else -500:])
            raise
