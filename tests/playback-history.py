"""Linux playback-history UI test. Pass the Coffee executable and built probe.

Build the probe with:
  cc -shared -fPIC tests/playback-history-probe.c -o /tmp/coffee-history-probe.so \
    -Wl,--no-as-needed -l:libmpv.so.2 -ldl
Run under KDE Wayland or xvfb-run, with FFmpeg on PATH.
"""

from contextlib import contextmanager
import errno
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
from threading import Thread
import time


def wait(check, message, timeout=12):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        result = check()
        if result:
            return result
        time.sleep(.035)
    raise AssertionError(message)


class MediaServer(SimpleHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def send_head(self):
        # urllib's standard file handler doesn't implement byte ranges.
        path = Path(self.translate_path(self.path))
        if not path.is_file():
            self.send_error(404)
            return None
        total = path.stat().st_size
        header = self.headers.get("Range")
        start, end = 0, total - 1
        if header:
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", header)
            start = int(match[1])
            end = min(int(match[2]), end) if match[2] else end
            if start > end:
                self.send_error(416)
                return None
        self.send_response(206 if header else 200)
        self.send_header("Content-Type", self.guess_type(str(path)))
        self.send_header("Accept-Ranges", "bytes")
        if header:
            self.send_header("Content-Range", f"bytes {start}-{end}/{total}")
        self.remaining = end - start + 1
        self.send_header("Content-Length", str(self.remaining))
        self.end_headers()
        file = path.open("rb")
        file.seek(start)
        return file

    def copyfile(self, source, output):
        try:
            while self.remaining:
                block = source.read(min(self.remaining, 65536))
                if not block:
                    break
                self.remaining -= len(block)
                output.write(block)
        except (ConnectionResetError, BrokenPipeError):
            pass


class Player:
    def __init__(self, pipe, overlay):
        self.pipe, self.overlay = pipe, overlay

    def call(self, *args):
        self.pipe.write((json.dumps({"command": args, "request_id": 1}) + "\n").encode())
        self.pipe.flush()
        while line := self.pipe.readline():
            event = json.loads(line)
            if event.get("request_id") != 1:
                continue
            if event["error"] == "property unavailable":
                return None
            assert event["error"] == "success", (args, event)
            return event.get("data")
        raise ConnectionError("Coffee closed")

    def get(self, prop):
        return self.call("get_property", prop)

    def set(self, prop, value):
        self.call("set_property", prop, value)

    def ass(self):
        return self.overlay.read_text() if self.overlay.is_file() else ""

    def label(self, text):
        # The overlay contains the same ASS labels the user sees.
        pattern = r"\\pos\((\d+),(\d+)\)[^}\n]+\}" + re.escape(text) + "$"
        return re.search(pattern, self.ass(), re.M)

    def click(self, text):
        match = wait(lambda: self.label(text), f"Missing HUD label: {text}")
        w, h = map(int, self.ass().splitlines()[0].split())
        size = self.get("osd-dimensions")
        x = round(int(match[1]) * size["w"] / w)
        y = round(int(match[2]) * size["h"] / h)
        self.call("mouse", x, y)
        time.sleep(.10)
        self.call("mouse", x, y, 0)

    def open(self, path):
        self.call("loadfile", str(path), "replace")
        wait(lambda: self.get("path") == str(path) and self.get("time-pos") is not None,
             f"Could not open {path}")

    def seek(self, seconds):
        self.set("pause", True)
        self.call("seek", seconds, "absolute+exact")
        wait(lambda: not self.get("seeking") and abs(self.get("time-pos") - seconds) < .10,
             f"Could not reach {seconds}")

    def resume(self, label, seconds):
        assert self.get("time-pos") < seconds - 2, "It jumped without asking"
        self.click(label)
        wait(lambda: not self.get("pause") and abs(self.get("time-pos") - seconds) < .5,
             f"Resume did not seek to {seconds} and play")


def main(executable, probe):
    # libmpv IPC needs a short pathname, independently of the workspace path.
    with tempfile.TemporaryDirectory(prefix="coffee-history-") as name:
        root = Path(name)
        ipc, overlay = root / "mpv.sock", root / "overlay"
        state = root / "state"
        saved = state / "coffee" / "playback-history.json"
        config = {"XDG_RUNTIME_DIR": name, "XDG_STATE_HOME": str(state),
                  "XDG_CONFIG_HOME": str(root / "config"), "COFFEE_LIBMPV": probe,
                  "COFFEE_TEST_IPC": str(ipc), "COFFEE_TEST_OSD": str(overlay)}
        a, b, c = (root / entry for entry in ("Local clip.mp4", "remote.mp4", "next.mp4"))
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=320x180:r=30:d=30",
                        "-c:v", "mpeg4", "-movflags", "+faststart", a], check=True)
        for path in (b, c):
            path.write_bytes(a.read_bytes())
        vod_playlist = root / "video.m3u8"
        subprocess.run(
            ["ffmpeg", "-v", "error", "-i", a, "-c:v", "libx264", "-preset", "ultrafast",
             "-g", "60", "-hls_time", "2", "-hls_playlist_type", "vod", vod_playlist], check=True)
        live_playlist = root / "live.m3u8"
        live_playlist.write_text(vod_playlist.read_text().replace("#EXT-X-PLAYLIST-TYPE:VOD\n", "")
                                 .replace("#EXT-X-ENDLIST\n", ""))
        server = ThreadingHTTPServer(("127.0.0.1", 0), partial(MediaServer, directory=name))
        Thread(target=server.serve_forever, daemon=True).start()
        host = f"http://127.0.0.1:{server.server_port}"
        remote, remote_other = host + "/remote.mp4?token=test", host + "/next.mp4"
        vod, live = host + "/video.m3u8", host + "/live.m3u8"

        @contextmanager
        def player(*paths, wait_for_media=True):
            ipc.unlink(missing_ok=True)
            overlay.unlink(missing_ok=True)
            with (root / "coffee.log").open("w+") as log:
                proc = subprocess.Popen([executable, *map(str, paths)],
                                        env={**os.environ, **config}, stdout=log, stderr=subprocess.STDOUT)
                try:
                    wait(ipc.is_socket, "Coffee IPC did not start")
                    with socket.socket(socket.AF_UNIX) as peer:
                        peer.settimeout(6)
                        peer.connect(str(ipc))
                        with peer.makefile("rwb") as pipe:
                            app = Player(pipe, overlay)
                            try:
                                wait(lambda: app.ass() and (
                                    not wait_for_media or not paths or app.get("time-pos") is not None),
                                     "Coffee did not render the fixture")
                            except AssertionError:
                                state = {key: app.get(key) for key in ("path", "osd-dimensions", "playlist")}
                                print(f"Fixture: {paths!r}; player state: {state!r}")
                                raise
                            yield app
                            try:
                                app.call("keypress", "CLOSE_WIN")
                            except ConnectionError:
                                pass
                            assert proc.wait(timeout=8) == 0
                except Exception:
                    log.seek(0)
                    print(log.read())
                    raise
                finally:
                    if proc.poll() is None:
                        proc.terminate()
                        proc.wait(timeout=8)

        def positions():
            if not saved.is_file():
                return {}
            return {mark["source"]: mark["seconds"] for mark in json.loads(saved.read_text())["positions"]}

        try:
            with player(a) as app:
                app.seek(8.4)
                app.open(remote)
                assert abs(positions()[str(a)] - 8.4) < .1, positions()
                wait(lambda: app.get("seekable") and not app.get("partially-seekable"),
                     "HTTP fixture is not fully seekable")
                app.seek(13.25)
            assert abs(positions()[remote] - 13.25) < .1, positions()

            with player(remote_other) as app:
                wait(lambda: json.loads(saved.read_text())["streams"] == [remote_other, remote],
                     "URLs did not persist in most-recent-first order")

            with player() as app:
                app.click("Open Streams")
                wait(lambda: app.label(host + "/remote.mp4"), "Recent URLs did not survive restart")
                assert "token=test" not in app.ass()
                app.click(host + "/remote.mp4")
                wait(lambda: "token=test" in app.ass(), "Clicking history didn't fill the original URL")
                app.call("keypress", "ENTER")
                wait(lambda: app.get("path") == remote and app.label("Resume from 0:13"),
                     "Recent URL did not reopen with its resume offer")
                app.set("pause", True)
                app.resume("Resume from 0:13", 13.25)
                app.open(a)
                app.set("pause", True)
                app.resume("Resume from 0:08", 8.4)
                app.seek(29.5)
                app.set("pause", False)
                wait(lambda: app.get("eof-reached"), "Fixture did not reach its end")
                app.open(c)
                assert str(a) not in positions(), "Completed file kept a bookmark"

            with player(a) as app:
                assert not app.label("Resume from 0:08")
                assert app.get("time-pos") < 2
            assert json.loads(saved.read_text())["streams"] == [remote, remote_other]
            with player(vod) as app:
                app.seek(11.5)
            with player(vod) as app:
                app.set("pause", True)
                app.resume("Resume from 0:11", 11.5)
            with player(live) as app:
                assert not app.get("duration") or not app.get("seekable") or app.get("partially-seekable")
            assert live not in positions(), "A live stream was given a bookmark"
            assert json.loads(saved.read_text())["streams"][:2] == [live, vod]
            print("Verified recent URL recall, local/HTTP/HLS resume across restarts, live stream history, and cleanup at EOF.")

            # Hold back a local file until the initial window has drawn.
            slow = root / "slow.mp4"
            os.mkfifo(slow)

            def open_writer():
                try:
                    return os.open(slow, os.O_WRONLY | os.O_NONBLOCK)
                except OSError as error:
                    if error.errno != errno.ENXIO:
                        raise
                    return None

            with player(slow, wait_for_media=False) as app:
                loading = "Loading media…"
                assert app.label(loading), "Opening a local file showed the empty screen first"
                first_frame = app.ass()
                assert not any(app.label(label) for label in ("Open Files", "Open Streams", "No media open"))
                wait(lambda: app.ass() != first_frame, "The loading bar did not animate")
                writer = wait(open_writer, "Coffee did not try to open the local file")
                os.set_blocking(writer, True)
                with os.fdopen(writer, "wb") as pipe:
                    pipe.write(a.read_bytes())
                wait(lambda: app.get("time-pos") is not None and not app.label(loading),
                     "The loading bar stayed up after playback started")

            with player(root / "missing.mp4", wait_for_media=False) as app:
                wait(lambda: app.label("Open Files") and app.label("Open Streams")
                     and not app.label("Loading media…") and "Couldn’t play this item" in app.ass(),
                     "A failed open did not return to the empty player")
            print("Verified animated loading on direct file open, fallback after an error, and the idle launcher.")
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    main(*(str(Path(arg).resolve()) for arg in sys.argv[1:]))
