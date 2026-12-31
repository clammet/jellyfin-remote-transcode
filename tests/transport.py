"""Exercise the release binary through a TCP relay that withholds half the input."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import tempfile
import threading

from jellyfin import FFMPEG, JRT, free_port, until


@contextmanager
def stall_upload(port, threshold):
    # Forward encrypted frames unchanged, holding back part of the source.
    held, release = threading.Event(), threading.Event()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()

        def pump(src, dst, hold=False):
            total = 0
            try:
                while data := src.recv(16384):
                    dst.sendall(data)
                    total += len(data)
                    if hold and total >= threshold:
                        held.set()
                        release.wait(20)
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

        def relay():
            client, _ = listener.accept()
            with client, socket.create_connection(("127.0.0.1", port)) as worker:
                returning = threading.Thread(target=pump, args=(worker, client), daemon=True)
                returning.start()
                pump(client, worker, True)
                returning.join(5)

        thread = threading.Thread(target=relay, daemon=True)
        thread.start()
        try:
            yield f"127.0.0.1:{listener.getsockname()[1]}", held, release
        finally:
            release.set()
            thread.join(5)


def run(folder):
    port = free_port()
    endpoint = f"127.0.0.1:{port}"
    scratch = folder / "spool"
    scratch.mkdir()
    env = dict(os.environ, JRT_KEY=secrets.token_hex(32), JRT_FFMPEG=str(FFMPEG), TMPDIR=str(scratch))
    fast, slow = folder / "fast start.mp4", folder / "tail.mp4"
    subprocess.run([FFMPEG, "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=480x270:rate=25",
                    "-t", "24", "-c:v", "libx264", "-g", "25", "-preset", "ultrafast", slow], check=True)
    subprocess.run([FFMPEG, "-loglevel", "error", "-i", slow, "-c", "copy",
                    "-movflags", "+faststart", fast], check=True)

    @contextmanager
    def bridge(source, name, host=endpoint, options=(), start=0, key=env["JRT_KEY"], mode="bridge"):
        prefix = folder / name
        cmd = [JRT, mode, host, *options, "-i", "file:" + str(source), "-codec:v:0", "libx264",
               "-preset", "ultrafast", "-g", "25", "-f", "hls", "-hls_time", "1",
               "-hls_segment_type", "mpegts", "-start_number", str(start),
               "-hls_segment_filename", f"{prefix}%d.ts", "-hls_playlist_type", "vod",
               "-hls_list_size", "0", "-y", f"{prefix}.m3u8"]
        with (folder / f"{name}.log").open("wb") as log:
            with subprocess.Popen(cmd, env=dict(env, JRT_KEY=key), stdin=subprocess.PIPE, stderr=log) as child:
                try:
                    yield child
                finally:
                    if child.poll() is None:
                        child.kill()

    def decode(name):
        subprocess.run([FFMPEG, "-loglevel", "error", "-xerror", "-i", folder / name,
                        "-frames:v", "1", "-f", "null", "-"], check=True)

    worker_log = folder / "worker.log"
    status = folder / "status.jsonl"

    def wait_streams(count, matches=lambda *args: True):
        streams = []

        def ready():
            # Ignore any partial line while the worker is publishing a snapshot.
            snapshots = status.read_bytes().split(b"\n")[:-1]
            if not snapshots:
                return False
            current = json.loads(snapshots[-1])
            assert current["address"] == endpoint
            streams[:] = current["streams"]
            return len(streams) == count and matches(*streams)

        until(ready, 5)
        return streams

    @contextmanager
    def managed_worker():
        with status.open("wb") as output, worker_log.open("wb") as log:
            with subprocess.Popen([JRT, "managed", endpoint, "2"], stdin=subprocess.PIPE, stdout=output,
                                  stderr=log, env={k: v for k, v in env.items() if k != "JRT_KEY"}) as worker:
                worker.stdin.write((env["JRT_KEY"] + "\n").encode())
                worker.stdin.flush()
                try:
                    yield worker
                finally:
                    if worker.poll() is None:
                        worker.kill()

    with managed_worker() as worker:
        wait_streams(0)
        with bridge(fast, "denied", key=secrets.token_hex(32)) as wrong_key:
            assert wrong_key.wait(5) != 0 and not list(scratch.iterdir())

        with stall_upload(port, fast.stat().st_size // 2) as (host, held, release):
            with bridge(fast, "early", host) as first:
                assert held.wait(5)
                until(lambda: (folder / "early0.ts").exists(), 6)
                decode("early0.ts")
                stream, = wait_streams(1, lambda s: s["segments"] > 0)
                assert 0 < stream["upload"] < 100
                with bridge(slow, "seek", options=["-ss", "4", "-readrate", "8"], start=4) as second:
                    wait_streams(2, lambda _, seek: seek["duration"] == 20)
                    # Separate ASS requests must work with both video slots occupied.
                    # Cross multiple encrypted frame boundaries in both directions.
                    key_file = folder / "worker.key"
                    key_file.write_text(env["JRT_KEY"])
                    ordinary = b"[Events]\n" + b"Dialogue: 0,0:00:01.00,0:00:02.00,Line,,0,0,0,,Hello\n" * 2600
                    gradient = b"".join(
                        (f"Dialogue: 1,0:00:02.00,0:00:03.00,Song,,0,0,0,,"
                         f"{{\\pos(20,30)\\clip(0,{y},10,{y+1})}}Words\n").encode() for y in range(16))
                    filtered = subprocess.run([JRT, "strip-ass", endpoint, "--key-file", key_file],
                                              input=ordinary + gradient, capture_output=True, check=True,
                                              env=dict(env, JRT_KEY=secrets.token_hex(32)), timeout=5).stdout
                    assert filtered.startswith(ordinary) and filtered.count(b"Words") == 1
                    assert second.wait(10) == 0
                    decode("seek4.ts")
                    assert not (folder / "seek0.ts").exists()
                assert first.poll() is None
                release.set()
                assert first.wait(10) == 0
                decode("early.m3u8")

        with stall_upload(port, slow.stat().st_size // 2) as (host, held, release):
            with bridge(slow, "staged", host) as staged:
                assert held.wait(5)
                until(lambda: any(f.stat().st_size >= slow.stat().st_size // 3 for f in scratch.glob("*/input")))
                wait_streams(1, lambda s: not s["encoding"] and s["upload"] > 0)
                assert worker_log.read_text().count("FFmpeg running") == 2
                release.set()
                assert staged.wait(10) == 0
                decode("staged0.ts")

        # Claim a prediction while its input connection is still busy.
        with stall_upload(port, fast.stat().st_size // 2) as (host, held, release):
            with bridge(fast, "future", host, mode="predict") as prediction:
                assert held.wait(5)
                until(lambda: any(scratch.rglob("jrt1.ts")), 6)
                predicted, = wait_streams(1, lambda s: s["prediction"] and s["paused"])
                with bridge(fast, "claimed") as playback:
                    until(lambda: (folder / "claimed0.ts").exists(), 5)
                    claimed, = wait_streams(1, lambda s: not s["prediction"] and not s["paused"])
                    assert claimed["id"] == predicted["id"]
                    decode("claimed0.ts")
                    assert not (folder / "future0.ts").exists()
                    assert playback.poll() is None and prediction.poll() is None
                    release.set()
                    assert prediction.wait(10) == 0 and playback.wait(10) == 0
                    decode("claimed23.ts")
                    assert worker_log.read_text().count("FFmpeg running") == 4

        # Full predictions publish only after success, under a private prefix.
        limits = ["--cache", "1000", "2", "1440"]
        with bridge(slow, "staged", options=limits, mode="predict") as future:
            original = (folder / "staged0.ts").stat().st_ino
            assert future.wait(10) == 0
            assert (folder / "staged0.ts").stat().st_ino == original
        wait_streams(0)
        with bridge(slow, "tomorrow", options=limits) as replay:
            assert replay.wait(5) == 0
            decode("tomorrow23.ts")
        assert worker_log.read_text().count("FFmpeg running") == 5

        with stall_upload(port, fast.stat().st_size // 2) as (host, held, release):
            with bridge(fast, "later", host, options=limits, mode="predict") as future:
                assert held.wait(5)
                wait_streams(1, lambda s: s["prediction"] and s["segments"] >= 2)
                with bridge(fast, "now", options=limits) as playback:
                    until(lambda: (folder / "now0.ts").exists(), 5)
                    release.set()
                    assert future.wait(10) == 0 and playback.wait(10) == 0
                    decode("now23.ts")
        assert worker_log.read_text().count("FFmpeg running") == 6
        assert len(list((folder / ".jrt-cache").iterdir())) == 2

        cached = ["--cache", "1000", "2", "15", "-re", "-copyts"]
        with bridge(fast, "cancel", options=cached) as cancel:
            until(lambda: (folder / "cancel0.ts").exists(), 8)
            stream, = wait_streams(1, lambda s: (s["elapsed"] or 0) > 0)
            assert stream["duration"] == 24 and stream["elapsed"] < 24 and stream["upload"] == 100
            cancel.stdin.write(b"p")
            cancel.stdin.flush()
            wait_streams(1, lambda s: s["paused"])
            cancel.stdin.write(b"u")
            cancel.stdin.flush()
            wait_streams(1, lambda s: not s["paused"])
            cancel.stdin.write(b"q")
            cancel.stdin.flush()
            assert cancel.wait(3) == 0
        until(lambda: not list(scratch.iterdir()), 5)
        wait_streams(0)
        # Stopping playback deletes Jellyfin's prefix. Replay the published
        # range in a new session without uploading or starting another encoder.
        original = (folder / "cancel0.ts").read_bytes()
        for segment in folder.glob("cancel*.ts"):
            segment.unlink()
        before = worker_log.read_text().count("FFmpeg running")
        with bridge(fast, "replay", options=cached) as replay:
            assert replay.wait(3) == 0
            assert (folder / "replay0.ts").read_bytes() == original
            assert not (folder / "replay23.ts").exists()
        assert worker_log.read_text().count("FFmpeg running") == before
        with bridge(fast, "changed", options=[*cached, "-ss", "00:00:02.000"]) as changed:
            wait_streams(1, lambda s: s["encoding"])
            changed.stdin.write(b"q")
            changed.stdin.flush()
            assert changed.wait(3) == 0
        wait_streams(0)
        assert env["JRT_KEY"] not in status.read_text() and fast.name not in status.read_text()
        with bridge(fast, "shutdown", options=["-re"]) as shutdown:
            wait_streams(1, lambda s: s["encoding"])
            worker.stdin.close()
            assert worker.wait(5) == 0 and shutdown.wait(5) != 0
            assert not list(scratch.iterdir())

    # A pending update must wait for an admitted job, even before encoding starts.
    with managed_worker() as worker:
        wait_streams(0)
        with stall_upload(port, slow.stat().st_size // 2) as (host, held, release):
            with bridge(slow, "update", host) as playback:
                assert held.wait(5)
                wait_streams(1, lambda s: not s["encoding"] and s["upload"] > 0)
                worker.send_signal(signal.SIGUSR1)
                try:
                    worker.wait(0.5)
                except subprocess.TimeoutExpired:
                    pass
                else:
                    raise AssertionError("Worker exited while a job was still uploading")
                release.set()
                assert playback.wait(10) == 0 and worker.wait(5) == 0
                decode("update.m3u8")
                assert not list(scratch.iterdir())
    print("Authentication, streaming, seek, staging, prediction, live status, controls, shutdown and idle updates passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        try:
            run(Path(temp))
        except Exception:
            for path in Path(temp).glob("*.log"):
                print(path.name, path.read_text(errors="replace")[-1200:])
            raise
