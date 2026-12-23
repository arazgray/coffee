#!/usr/bin/env python3
"""Repeatable Coffee latency and resource benchmarks on Linux.

Run from the repository: env -u WAYLAND_DISPLAY xvfb-run -a -s \
  '-screen 0 1280x800x24 +extension GLX' python3 tests/benchmark.py \
  --build before=target/perf/coffee-baseline --build after=target/release/coffee
Requires FFmpeg, a C compiler, and libmpv.so.2. No user media or state is read.
"""

import argparse
from collections import defaultdict
from contextlib import contextmanager
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from functools import partial
import json
import math
import os
from pathlib import Path
import runpy
import socket
import statistics
import struct
import subprocess
import tempfile
from threading import Thread
import time


ROOT = Path(__file__).resolve().parents[1]
Player = runpy.run_path(str(ROOT / "tests/playback-history.py"))["Player"]
CLOCK = time.monotonic_ns


def until(check, message, seconds=25):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if result := check():
            return result
        time.sleep(.002)
    raise AssertionError(message)


def ffmpeg(output, *args):
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-y", *args, str(output)], check=True)


def fixtures(root, modes):
    photos = root / "photos"
    large = root / "large"
    photos.mkdir()
    large.mkdir()
    for i, pattern in enumerate(("testsrc2", "testsrc2", "smptebars")):
        ffmpeg(photos / f"Shot {i}.jpg", "-f", "lavfi", "-i",
               f"{pattern}=s=4032x3024", "-vf", f"hue=h={i * 67}",
               "-frames:v", "1", "-threads", "1", "-q:v", "2")
    if "photo" in modes:
        ffmpeg(root / "editor.png", "-i", str(photos / "Shot 0.jpg"),
               "-frames:v", "1", "-threads", "1")
    for i in range(4096):
        (large / f"Shot {i}.jpg").hardlink_to(photos / "Shot 0.jpg")
    ffmpeg(root / "clip.mp4", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=10",
           "-c:v", "libx264", "-preset", "ultrafast", "-g", "60", "-threads", "2",
           "-movflags", "+faststart")
    (root / "other.mp4").hardlink_to(root / "clip.mp4")
    ffmpeg(photos / "Shot 0.mov", "-i", str(root / "clip.mp4"), "-t", "2", "-c", "copy")
    ffmpeg(root / "song.wav", "-f", "lavfi", "-i", "sine=frequency=440:duration=3")
    ffmpeg(root / "stream.m3u8", "-i", str(root / "clip.mp4"), "-c", "copy",
           "-hls_time", "2", "-hls_playlist_type", "vod")
    track = b"\0\xc0\0\0\x90\x3c\x60\x87\x40\x80\x3c\0\0\xff\x2f\0"
    (root / "song.mid").write_bytes(b"MThd" + struct.pack(">IHHH", 6, 0, 1, 480)
                                    + b"MTrk" + struct.pack(">I", len(track)) + track)
    (root / "art.svg").write_text('<svg xmlns="http://www.w3.org/2000/svg" width="1600"'
                                ' height="900"><rect width="1600" height="900" fill="#a67835"/>'
                                '<text x="100" y="400" font-size="100">Coffee</text></svg>')
    (root / "paths.svg").write_text('<svg xmlns="http://www.w3.org/2000/svg" width="1600"'
                                  ' height="900"><path d="M100 100h1200v700H100z" fill="#a67835"/></svg>')
    (root / "kdialog").write_text('#!/bin/sh\nprintf "%s\\n" "$COFFEE_BENCH_EXPORT"\n')
    (root / "kdialog").chmod(0o755)
    lines = ["#EXTM3U", *[str(root / "clip.mp4"), str(root / "other.mp4")] * 500]
    (root / "queue.m3u").write_text("\n".join(lines) + "\n")
    if "extra" in modes:
        (root / "captions.srt").write_text("1\n00:00:00,000 --> 00:00:09,000\nCoffee caption\n\n")
        ffmpeg(root / "prepare.mp4", "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=24:d=3",
               "-c:v", "libx264", "-preset", "ultrafast", "-threads", "2")
        ffmpeg(root / "png.png", "-f", "lavfi", "-i", "testsrc2=s=3840x2160",
               "-frames:v", "1", "-threads", "1")
    if "hdr" in modes:
        for transfer in ("smpte2084", "arib-std-b67"):
            ffmpeg(root / f"{transfer}.mkv", "-f", "lavfi", "-i", "testsrc2=s=448x192:r=12:d=2",
                   "-vf", f"setparams=range=limited:color_primaries=bt2020:color_trc={transfer}:colorspace=bt2020nc",
                   "-c:v", "libx265", "-preset", "ultrafast",
                   "-x265-params", "pools=1:frame-threads=1:log-level=error:"
                   f"colorprim=bt2020:transfer={transfer}:colormatrix=bt2020nc:range=limited",
                   "-pix_fmt", "yuv420p10le", "-colorspace", "bt2020nc",
                   "-color_primaries", "bt2020", "-color_trc", transfer)


class QuietServer(SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


class Session(Player):
    def __init__(self, pipe, hud, preview, proc, events):
        super().__init__(pipe, hud)
        self.preview, self.proc, self.events = preview, proc, events

    def point(self, x, y):
        w, h = map(int, self.ass().splitlines()[0].split())
        size = self.get("osd-dimensions")
        return round(x * size["w"] / w), round(y * size["h"] / h)

    def press(self, label=None, xy=None, button=0):
        if label:
            m = until(lambda: self.label(label), f"HUD label: {label}")
            xy = int(m[1]), int(m[2])
        x, y = self.point(*xy)
        self.call("mouse", x, y)
        # Exclude pointer positioning from action latency.
        time.sleep(.035)
        start = CLOCK()
        self.call("mouse", x, y, button)
        return start

    def overlay_time(self):
        return self.preview.stat().st_mtime_ns if self.preview.exists() else 0

    def new_preview(self, old):
        until(lambda: self.overlay_time() > old, "Editor preview did not change")

    def copied(self):
        hud = self.ass()
        for error in ("Couldn’t capture the photo", "Couldn’t copy photo", "Wait for the photo"):
            if error in hud:
                raise AssertionError(error)
        # The viewer toast can shorten its last characters.
        return "Image copied to" in hud

    def brush(self):
        x, y, w, h = map(int, self.preview.read_text().splitlines()[0].split())
        self.call("mouse", x + w // 4, y + h // 3)
        self.call("keydown", "MBTN_LEFT")
        time.sleep(.045)
        old = self.overlay_time()
        start = CLOCK()
        self.call("mouse", x + w * 3 // 4, y + h * 2 // 3)
        self.new_preview(old)
        end = CLOCK()
        self.call("keyup", "MBTN_LEFT")
        time.sleep(.040)
        return (end - start) / 1e6

    def event(self, name, after=0):
        return until(lambda: next((t for t, event, _ in self.events
                                   if t >= after and event == name), None), name)

    def cpu(self, main_thread=False):
        p = self.proc.pid
        stem = Path(f"/proc/{p}/task/{p}" if main_thread else f"/proc/{p}")
        fields = (stem / "stat").read_text().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")

    def rss(self):
        line = next(line for line in Path(f"/proc/{self.proc.pid}/status").read_text().splitlines()
                    if line.startswith("VmRSS:"))
        return int(line.split()[1]) / 1024


@contextmanager
def player(binary, probe, home, paths, export=None, *, sdr=False):
    # Keep Unix socket paths below libmpv's length limit, even in long checkouts.
    with tempfile.TemporaryDirectory(prefix="coffee-bench-") as name:
        root = Path(name)
        ipc, hud, preview = (root / key for key in ("ipc", "hud", "preview"))
        rd, wr = os.pipe()
        events = []

        def trace():
            with os.fdopen(rd) as stream:
                for line in stream:
                    t, event, value = line.split()
                    events.append((int(t), event, int(value)))

        worker = Thread(target=trace, daemon=True)
        worker.start()
        env = dict(os.environ, XDG_RUNTIME_DIR=name, XDG_CONFIG_HOME=str(root / "config"),
                   XDG_STATE_HOME=str(root / "state"), XDG_CACHE_HOME=str(home / "cache"),
                   XDG_CURRENT_DESKTOP="KDE", COFFEE_NO_UPDATE_CHECK="1",
                   COFFEE_LIBMPV=str(probe), COFFEE_TEST_IPC=str(ipc),
                   COFFEE_TEST_OSD=str(hud), COFFEE_TEST_PHOTO_EDITOR=str(preview),
                   COFFEE_BENCH_FD=str(wr), COFFEE_BENCH_EXPORT=str(export or ""),
                   PATH=str(home) + os.pathsep + os.environ["PATH"])
        if sdr:
            env["COFFEE_BENCH_SDR"] = "1"
        with (root / "log").open("w+") as log:
            start = CLOCK()
            try:
                process = subprocess.Popen([str(binary), *map(str, paths)], env=env, pass_fds=(wr,),
                                           stdout=log, stderr=subprocess.STDOUT)
            finally:
                os.close(wr)
            try:
                until(ipc.is_socket, "libmpv IPC did not start")
                with socket.socket(socket.AF_UNIX) as sock:
                    sock.settimeout(15)
                    sock.connect(str(ipc))
                    with sock.makefile("rwb") as stream:
                        app = Session(stream, hud, preview, process, events)
                        yield start, app
                        try:
                            app.call("keypress", "CLOSE_WIN")
                        except ConnectionError:
                            pass
                        assert process.wait(timeout=10) == 0
            except Exception:
                log.seek(0)
                print(log.read()[-5000:], flush=True)
                if hud.exists():
                    print("Last HUD labels:", [line.rsplit("}", 1)[-1]
                          for line in hud.read_text().splitlines()
                          if "}m " not in line and "\\p6" not in line], flush=True)
                raise
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)
                worker.join(timeout=1)


def measure(binary, probe, root, host, modes):
    metrics = {}

    def ms(key, start, end=None):
        metrics[key] = ((CLOCK() if end is None else end) - start) / 1e6

    def launch(name, media):
        with player(binary, probe, root, [media]) as (start, app):
            ms(name, start, app.event("frame"))

    photo = root / "photos/Shot 0.jpg"
    clip = root / "clip.mp4"
    other = root / "other.mp4"
    if "launch" in modes:
        with player(binary, probe, root, []) as (start, app):
            until(lambda: app.label("Open Files"), "Home screen did not draw")
            ms("launch.empty", start)
            ms("launch.to_mpv_core", start, app.event("core"))
            time.sleep(.45)
            cpu = app.cpu()
            main_cpu = app.cpu(main_thread=True)
            start_idle = CLOCK()
            time.sleep(2.0)
            scale = 1e12 / (CLOCK() - start_idle)
            metrics["idle.empty_cpu_ms_per_second"] = (app.cpu() - cpu) * scale
            metrics["idle.empty_main_cpu_ms_per_second"] = (app.cpu(main_thread=True) - main_cpu) * scale
            metrics["idle.empty_rss_mib"] = app.rss()
        metrics["idle.empty_sync_reads"] = next(v for _, e, v in app.events if e == "gets")
        metrics["idle.empty_sync_read_wall_ms"] = next(v for _, e, v in app.events if e == "get_ns") / 1e6
        for kind, media in (
            ("jpeg_12mp", photo), ("h264_1080p", clip), ("wav", root / "song.wav"),
            ("midi", root / "song.mid"), ("svg_text", root / "art.svg"), ("svg_paths", root / "paths.svg"),
            ("animated_webp", ROOT / "tests/fixtures/animated.webp"),
            ("tiled_heic", ROOT / "tests/fixtures/grid.heic"),
            ("http", host + "/clip.mp4"), ("hls", host + "/stream.m3u8"),
        ):
            launch("launch." + kind, media)

    if "photo" in modes:
        with player(binary, probe, root, [root / "large/Shot 2048.jpg"]) as (start, app):
            until(lambda: app.label("Slideshow"), "Large folder is not ready", 45)
            ms("photo.folder_4096_ready", start)
            metrics["photo.folder_4096_rss_mib"] = app.rss()
        with player(binary, probe, root, [photo]) as (_, app):
            app.event("frame")
            until(lambda: app.label("Slideshow"), "Photo folder is not ready")
            time.sleep(.15)
            for key, name in (("RIGHT", "next"), ("LEFT", "previous")):
                start = CLOCK()
                app.call("keypress", key)
                ms("photo." + name, start, app.event("frame", start))
            start = app.press("Fill")
            until(lambda: app.get("panscan") == 1, "Fill zoom did not apply")
            ms("photo.fill", start)
            app.press("Fit")
            start = CLOCK()
            app.call("keypress", "Ctrl+c")
            until(app.copied, "Photo copy did not finish")
            ms("photo.copy_12mp", start)
            start = app.press("LIVE")
            ms("photo.live_start", start, app.event("frame", start))
            until(lambda: app.get("path") == str(photo), "Live clip did not return to photo")
            app.press("Slideshow")
            start = app.press("Play")
            until(lambda: app.get("fullscreen"), "Slideshow did not open")
            ms("photo.slideshow_start", start)
            start = CLOCK()
            app.call("keypress", "RIGHT")
            ms("photo.slideshow_next_frame", start, app.event("frame", start))
            app.call("keypress", "ESC")
            until(lambda: not app.get("fullscreen"), "Slideshow did not exit")
            app.call("keypress", "LEFT")
            until(lambda: app.get("path") == str(photo), "First photo did not return")
            app.event("frame", start)
        export = root / "edited.png"
        auto_export = root / "editor-edited.png"
        for output in (export, auto_export):
            output.unlink(missing_ok=True)
        with player(binary, probe, root, [root / "editor.png"], export) as (_, app):
            app.event("frame")
            old = app.overlay_time()
            start = app.press("Edit")
            app.new_preview(old)
            ms("edit.open_12mp", start)
            for name, x in (("rotate", 129), ("flip_horizontal", 164), ("flip_vertical", 199)):
                old = app.overlay_time()
                start = app.press(xy=(x, 22))
                app.new_preview(old)
                ms("edit." + name, start)
            app.press(xy=(24, 22))
            until(lambda: app.label("Drag to select the area to keep"), "Crop tool did not open")
            metrics["edit.crop_drag"] = app.brush()
            old = app.overlay_time()
            start = app.press("Apply crop")
            app.new_preview(old)
            ms("edit.crop_apply", start)
            old = app.overlay_time()
            start = CLOCK()
            app.call("keypress", "Ctrl+z")
            app.new_preview(old)
            ms("edit.crop_undo", start)
            app.press(xy=(59, 22))
            until(lambda: "Pencil ·" in app.ass(), "Pencil did not open")
            metrics["edit.pencil_drag"] = app.brush()
            old = app.overlay_time()
            start = CLOCK()
            app.call("keypress", "Ctrl+z")
            app.new_preview(old)
            ms("edit.pencil_undo", start)
            start = app.press("Save copy")
            until(lambda: app.label("Saved editor-edited.png") or app.label("Saved edited.png"),
                  "PNG export did not finish")
            assert (auto_export if auto_export.exists() else export).stat().st_size > 0
            ms("edit.png_export_12mp", start)

    if "video" in modes:
        export = root / "cropped.mp4"
        export.unlink(missing_ok=True)
        with player(binary, probe, root, [clip, other], export) as (_, app):
            app.event("frame")
            app.set("pause", True)
            start = CLOCK()
            app.call("keypress", "i")
            until(lambda: app.label("VIDEO INFO"), "Video info did not open")
            ms("video.info_panel", start)
            app.call("keypress", "ESC")
            start = CLOCK()
            app.call("seek", 5.37, "absolute+exact")
            ms("video.seek_exact", start, app.event("frame", start))
            start = CLOCK()
            app.call("playlist-play-index", 1)
            ms("video.queue_next", start, app.event("frame", start))
            assert app.get("path") == str(other)
            app.press(xy=(145, 145), button=2)
            old = app.overlay_time()
            start = app.press("Crop video…")
            app.new_preview(old)
            ms("video.crop_open", start)
            until(lambda: app.label("Save crop"), "Video crop HUD did not draw")
            app.call("keypress", "ESC")
            until(lambda: not app.label("Save crop"), "Video crop did not close")
            app.press(xy=(145, 145), button=2)
            old = app.overlay_time()
            start = app.press("Crop video…")
            app.new_preview(old)
            ms("video.crop_reopen", start)
            metrics["video.crop_drag"] = app.brush()
            start = app.press("Save crop")
            until(lambda: app.label("Saved cropped.mp4"), "Video crop export did not finish")
            assert export.stat().st_size > 0
            ms("video.crop_export", start)
        with player(binary, probe, root, [clip]) as (_, app):
            app.event("frame")
            drops = app.get("frame-drop-count") or 0
            cpu = app.cpu()
            start = CLOCK()
            time.sleep(3)
            metrics["video.playback_cpu_ms_per_second"] = (app.cpu() - cpu) * 1e12 / (CLOCK() - start)
            metrics["video.playback_render_drops"] = (app.get("frame-drop-count") or 0) - drops
            metrics["video.playback_rss_mib"] = app.rss()

    if "extra" in modes:
        launch("launch.png_4k", root / "png.png")
        with player(binary, probe, root, [], root / "queue.m3u") as (_, app):
            until(lambda: app.label("Open Files"), "Idle window did not draw")
            app.call("keypress", "l")
            start = app.press("Load")
            until(lambda: app.get("playlist-count") == 1000, "Playlist was not imported")
            ms("playlist.import_1000", start)
            ms("playlist.import_first_frame", start, app.event("frame", start))
            until(lambda: not app.label("PLAYLIST"), "Import did not close the playlist")
            start = CLOCK()
            app.call("keypress", "l")
            until(lambda: app.label("01  clip.mp4"), "Imported queue did not draw")
            ms("playlist.open_1000", start)
        (root / "prepare-coffee.mp4").unlink(missing_ok=True)
        with player(binary, probe, root, [root / "prepare.mp4"]) as (_, app):
            app.event("frame")
            app.set("pause", True)
            until(lambda: app.label("Open"), "Video HUD did not draw")
            w, h = map(int, app.ass().splitlines()[0].split())
            x, y = app.point(w // 2, h - 53)
            start = CLOCK()
            app.call("mouse", x, y)
            ms("video.first_thumbnail", start, app.event("thumbnail", start))
            removed = CLOCK()
            app.call("mouse", *app.point(w // 2, h // 2))
            app.event("thumbnail-cleared", removed)
            start = CLOCK()
            app.call("mouse", x, y)
            ms("video.cached_thumbnail", start, app.event("thumbnail", start))
            app.call("mouse", *app.point(w // 2, h // 2))
            start = CLOCK()
            app.call("sub-add", str(root / "captions.srt"), "select")
            until(lambda: "Coffee caption" in (app.get("sub-text") or ""), "Subtitle did not appear")
            ms("video.add_subtitle", start)
            app.call("keypress", "p")
            app.press("Smooth Playback…")
            start = app.press("Start")
            until(lambda: app.label("Play prepared"), "Smooth Playback did not finish", 40)
            ms("video.smooth_prepare_720p", start)
            start = app.press("Play prepared")
            until(lambda: any(track.get("external-filename", "").endswith("-coffee.mp4")
                              and track.get("selected") for track in (app.get("track-list") or [])),
                  "Prepared video did not start")
            ms("video.smooth_switch", start)

    if "hdr" in modes:
        for transfer in ("smpte2084", "arib-std-b67"):
            with player(binary, probe, root, [root / f"{transfer}.mkv"], sdr=True) as (start, app):
                ms(f"hdr.{transfer}_first_lut", start, app.event("lut-applied"))
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", action="append", required=True, metavar="NAME=PATH")
    parser.add_argument("--repeat", type=int, default=7)
    parser.add_argument("--modes", default="launch,photo,video,extra,hdr",
                        help="Comma-separated groups: launch,photo,video,extra,hdr")
    parser.add_argument("--json", type=Path, default=Path("target/perf/samples.json"))
    args = parser.parse_args()
    builds = dict(arg.split("=", 1) for arg in args.build)
    builds = {key: Path(path).resolve(strict=True) for key, path in builds.items()}
    modes = set(args.modes.split(","))
    if args.repeat < 1 or modes - {"launch", "photo", "video", "extra", "hdr"}:
        parser.error("Expected a positive repeat count and supported benchmark groups")
    samples = {name: defaultdict(list) for name in builds}
    with tempfile.TemporaryDirectory(prefix="coffee-bench-data-") as name:
        root = Path(name)
        fixtures(root, modes)
        probe = root / "bench.so"
        subprocess.run(["cc", "-O2", "-shared", "-fPIC", str(ROOT / "tests/benchmark-probe.c"),
                        "-o", str(probe), "-Wl,--no-as-needed", "-l:libmpv.so.2", "-ldl"], check=True)
        with ThreadingHTTPServer(("127.0.0.1", 0), partial(QuietServer, directory=root)) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            host = f"http://127.0.0.1:{server.server_port}"
            try:
                for i in range(args.repeat + 1):
                    order = list(builds) if i % 2 == 0 else list(reversed(builds))
                    for name in order:
                        values = measure(builds[name], probe, root, host, modes)
                        print(f"{name} {'warmup' if not i else i}: {json.dumps(values)}", flush=True)
                        if i:
                            for key, value in values.items():
                                samples[name][key].append(value)
            finally:
                server.shutdown()
    args.json.parent.mkdir(parents=True, exist_ok=True)
    args.json.write_text(json.dumps(samples, indent=2) + "\n")
    for name, values in samples.items():
        print(name)
        for key, items in values.items():
            p90 = sorted(items)[math.ceil(.9 * len(items)) - 1]
            print(f"  {key}: median {statistics.median(items):.2f}, p90 {p90:.2f}, n={len(items)}")


if __name__ == "__main__":
    main()
