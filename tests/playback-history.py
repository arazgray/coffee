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
import struct
import subprocess
import sys
import tempfile
from threading import Event, Thread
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
        route = self.path.split("?", 1)[0]
        if route == "/recover.mp4" and not self.server.available.is_set():
            self.send_error(503)
            return None
        if route == "/stall.mp4":
            self.server.unstall.wait(12)
        path = (Path(self.translate_path(self.path)) if route != "/stall.mp4"
                else Path(self.directory) / "remote.mp4")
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
        if route == "/interrupted.mp4" and not self.server.complete.is_set():
            self.remaining = min(self.remaining, max(0, total // 2 - start))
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
        self.click_pos(int(match[1]), int(match[2]))

    def click_pos(self, x, y, button=0):
        w, h = map(int, self.ass().splitlines()[0].split())
        size = self.get("osd-dimensions")
        x = round(x * size["w"] / w)
        y = round(y * size["h"] / h)
        self.call("mouse", x, y)
        time.sleep(.10)
        self.call("mouse", x, y, button)

    def drag(self, x1, y1, x2, y2):
        self.call("mouse", x1, y1)
        time.sleep(.10)
        self.call("keydown", "MBTN_LEFT")
        time.sleep(.10)
        self.call("mouse", x2, y2)
        time.sleep(.10)
        self.call("keyup", "MBTN_LEFT")
        time.sleep(.20)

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


def check_cached_navigation(player, root):
    album = root / "Album"
    album.mkdir()
    center = album / "09.png"
    previous = album / "08.jpg"
    following = album / '10 "café"; #${media-title} \\ test.jpg'
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360",
                    "-frames:v", "1", "-threads", "1", previous], check=True)
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=640x360",
                    "-frames:v", "1", "-threads", "1", center], check=True)
    paths = [previous if i == 8 else center if i == 9 else following if i == 10
             else album / f"{i:02}.jpg" for i in range(20)]
    for path in paths:
        if not path.exists():
            path.write_bytes(previous.read_bytes())

    with player(center) as app:
        wait(lambda: app.get("playlist-count") == len(paths), "Folder did not queue its photos")
        assert [entry["filename"] for entry in app.get("playlist")] == list(map(str, paths))
        # Give the background read-ahead time to cache the small neighboring fixtures.
        time.sleep(.25)
        for key, path in (("LEFT", previous), ("RIGHT", center), ("RIGHT", following)):
            app.call("keypress", key)
            wait(lambda: app.get("path") == str(path)
                 and (app.get("stream-open-filename") or "").startswith("coffee-ram://")
                 and app.get("time-pos") is not None
                 and app.label("Edit")
                 and not app.label("Retry"), f"Could not navigate to cached photo {path.name!r}")
    print("Verified cached Previous and Next in a batched album, including a literal filename.")


def check_slideshow(player, root, trace):
    trace.unlink(missing_ok=True)
    photos = root / "slides"
    photos.mkdir()
    red, blue = photos / "01.png", photos / "02.png"
    for color, path in [("red", red), ("blue", blue)]:
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", f"color={color}:s=640x360",
                        "-frames:v", "1", "-threads", "1", path], check=True)

    def source(app, path):
        return app.get("path") == str(path) and app.get("video-params")

    def frames():
        return trace.read_text().splitlines() if trace.exists() else []

    def finished():
        lines = frames()
        return lines and lines[-1] == "done" and lines.count("done")

    with player(red, wait_for_media=False) as app:
        wait(lambda: source(app, red), "Photo did not open")
        app.click("Slideshow")
        wait(lambda: app.label("Transition: Fade") and app.label("Time per photo: 5 seconds"),
             "The slideshow did not show its defaults")
        app.click("Play")
        wait(lambda: app.get("fullscreen"), "Slideshow did not enter fullscreen")
        app.call("keypress", "RIGHT")
        wait(lambda: source(app, blue) and finished(), "Fade did not finish")
        assert any(0 < int(line.split()[2]) < 255 for line in frames() if line != "done"), frames()
        app.call("keypress", "ESC")
        wait(lambda: not app.get("fullscreen"), "Escape did not stop the slideshow")
        app.call("keypress", "LEFT")
        wait(lambda: source(app, red), "Could not go back to the first photo")
        trace.unlink()

        app.click("Slideshow")
        app.click("Transition: Fade")
        app.click("Slide")
        app.click("Time per photo: 5 seconds")
        app.click("1 second")
        app.click("Play")
        start = time.monotonic()
        wait(lambda: source(app, blue), "Slideshow did not advance with the 1-second preset", timeout=2.5)
        assert time.monotonic() - start >= .85, "The first photo advanced early"
        wait(lambda: finished() == 1, "Slide did not finish")
        held_from = time.monotonic()
        samples = [list(map(int, line.split())) for line in frames() if line != "done"]
        assert any(r1 > 200 and b1 < 20 and r2 < 20 and b2 > 200 and a1 == a2 == 255
                   for r1, b1, a1, r2, b2, a2 in samples), samples
        wait(lambda: source(app, red), "Slideshow did not loop", timeout=2.5)
        assert time.monotonic() - held_from >= .85, "The dwell time included the animation"
        app.call("keypress", "ESC")
        wait(lambda: not app.get("fullscreen"), "Escape did not stop Slide")

    trace.unlink(missing_ok=True)
    with player(red, wait_for_media=False) as app:
        app.click("Slideshow")
        wait(lambda: app.label("Transition: Slide") and app.label("Time per photo: 1 second"),
             "The slideshow did not remember its settings")
        app.click("Transition: Slide")
        app.click("None")
        app.click("Time per photo: 1 second")
        app.click("3 seconds")
        app.click("Play")
        start = time.monotonic()
        wait(lambda: source(app, blue), "Slideshow did not advance with the 3-second preset", timeout=4.4)
        assert time.monotonic() - start >= 2.85, "The 3-second preset advanced early"
        assert not frames(), "The None transition drew an animation"
    print("Verified Fade, Slide and None, 1- and 3-second photo timing, looping, and saved settings.")


def check_repeat(player, fixture, root):
    first, second = root / "Repeat A.mp4", root / "Repeat B.mp4"
    for path in (first, second):
        path.write_bytes(fixture.read_bytes())
    with player(first, second) as app:
        assert app.get("playlist-count") == 2
        app.set("pause", True)
        w, h = map(int, app.ass().splitlines()[0].split())
        # The repeat button is just left of volume in both layouts.
        repeat = (190, h - 25) if w >= 680 else (61, h - (25 if w >= 280 else 57))

        def near_end():
            app.seek(29.70)
            app.set("pause", False)

        def at_start(path):
            return (app.get("path") == str(path)
                    and (position := app.get("time-pos")) is not None and position < 1.5)

        app.click_pos(*repeat)
        wait(lambda: app.get("loop-file") == "inf", "Repeat one did not enable")
        near_end()
        wait(lambda: at_start(first), "Repeat one did not replay the first item")
        app.click_pos(*repeat)
        wait(lambda: app.get("loop-playlist") == "inf" and app.get("loop-file") is False,
             "Repeat playlist did not enable exclusively")
        near_end()
        wait(lambda: at_start(second), "Repeat playlist did not advance")
        near_end()
        wait(lambda: at_start(first), "Repeat playlist did not wrap")
        app.click_pos(*repeat)
        wait(lambda: app.get("loop-playlist") is False, "Repeat did not turn off")
    print("Verified repeat one, repeat playlist advancement and wrap, and repeat off.")


def check_photo_editor(player, root, preview):
    source = root / "Edit me.png"
    output = root / "Edit me-edited.png"
    unexpected_picker = root / "Unexpected picker.png"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=white:s=240x160",
                    "-frames:v", "1", "-threads", "1", source], check=True)
    original = source.read_bytes()
    with player(source, wait_for_media=False, locate=unexpected_picker) as app:
        wait(lambda: app.get("video-params") and app.label("Edit"), "Photo did not open")
        dims = app.get("osd-dimensions")
        center = (dims["w"] // 2, dims["h"] // 2)
        app.call("mouse", *center)
        app.call("keypress", "WHEEL_UP")
        wait(lambda: app.get("video-zoom") > 0, "Mouse wheel did not zoom the photo")
        wait(lambda: app.get("cursor-autohide") == "always", "Hand cursor did not replace the pointer")
        app.drag(*center, center[0] + 60, center[1] + 40)
        wait(lambda: abs(app.get("video-pan-y")) > .001, "Zoomed photo could not be dragged")
        app.call("keypress", "WHEEL_DOWN")
        wait(lambda: app.get("video-zoom") == 0, "Mouse wheel did not zoom back out")
        wait(lambda: app.get("cursor-autohide") != "always", "Ordinary cursor did not return")
        app.click_pos(145, 145, 2)
        app.click("Copy image")
        wait(lambda: "Image copied to" in app.ass(), "Copying the photo failed")
        app.click("Edit")
        wait(preview.is_file, "Photo editor did not render")
        x, y, w, h = map(int, preview.read_text().splitlines()[0].split())
        center = (x + w // 2, y + h // 2)
        old = preview.read_text().splitlines()[0]
        app.call("mouse", *center)
        app.call("keypress", "WHEEL_UP")
        wait(lambda: preview.read_text().splitlines()[0] != old, "Editor did not zoom")
        stamp = preview.stat().st_mtime_ns
        app.drag(*center, center[0] + 40, center[1] + 45)
        wait(lambda: preview.stat().st_mtime_ns != stamp, "Editor view did not pan")
        app.call("keypress", "WHEEL_DOWN")
        wait(lambda: preview.read_text().splitlines()[0] == old, "Editor did not restore fit")
        app.click_pos(24, 22)  # Crop
        wait(lambda: app.label("Drag to select the area to keep"), "Crop tool did not open")
        app.drag(x + w // 4, y + h // 4, x + w * 3 // 4, y + h * 3 // 4)
        wait(lambda: "120 × 80" in app.ass(), "Crop selection did not appear")
        shift = w // 10
        app.drag(x + w // 2, y + h // 2, x + w // 2 + shift, y + h // 2)
        moved = wait(lambda: re.search(r"120 × 80 · Offset (8[3-5]), 40", app.ass()),
                     "Crop selection did not move without resizing")
        right = x + round((int(moved[1]) + 120) * w / 240)
        app.drag(right, y + h // 2, right + shift, y + h // 2)
        resized = wait(lambda: re.search(r"(14[3-5]) × 80 · Offset", app.ass()),
                       "Crop edge did not resize")
        size = int(resized[1])
        app.click("Apply crop")
        wait(lambda: f"{size} × 80" in app.ass(), "Crop did not update the photo")
        app.click_pos(129, 22)  # Rotate right
        wait(lambda: f"80 × {size}" in app.ass(), "Rotate did not swap the dimensions")
        for x in (164, 199):   # Flip horizontally, then vertically
            stamp = preview.stat().st_mtime_ns
            app.click_pos(x, 22)
            wait(lambda: preview.stat().st_mtime_ns != stamp, "Flip did not change the preview")
        app.click_pos(59, 22)   # Pencil
        app.click("32px")
        wait(lambda: "Pencil · Red · 32 px" in app.ass(), "Pencil width did not change")
        app.click_pos(150, 55)  # Blue swatch
        wait(lambda: "Pencil · Blue · 32 px" in app.ass(), "Pencil color did not change")
        x, y, w, h = map(int, preview.read_text().splitlines()[0].split())

        def marked():
            return preview.read_text().splitlines()[1] == "76 148 255"

        app.drag(x + w // 4, y + h // 2, x + w * 3 // 4, y + h // 2)
        wait(marked, "Pencil did not mark the center of the preview")
        app.call("keypress", "Ctrl+z")
        wait(lambda: not marked(), "Ctrl+Z did not undo the stroke")
        app.drag(x + w // 4, y + h // 2, x + w * 3 // 4, y + h // 2)
        wait(marked, "The second stroke did not reach the center")
        app.call("keypress", "Ctrl+c")
        wait(lambda: app.label("Image copied to clipboard."), "Ctrl+C did not copy the edited photo")
        app.click("Discard")
        for label in ("Keep editing", "Discard"):
            button = wait(lambda: app.label(label), f"Discard prompt missing {label}")
            assert int(button[2]) < 43, f"{label} was not in the top bar"
        app.click("Keep editing")
        assert marked(), "Keeping edits lost the pencil stroke"
        app.click("Save copy")
        wait(output.is_file, "Edited photo was not saved")
        wait(lambda: app.label("Saved Edit me-edited.png"), "Save status did not appear")
        assert not unexpected_picker.exists(), "Photo save opened the file picker"
        app.click("Save copy")
        wait((root / "Edit me-edited-2.png").is_file, "Second copy did not get a fresh name")
        assert source.read_bytes() == original, "The original image was changed"
        rgba = subprocess.check_output(["ffmpeg", "-v", "error", "-i", output, "-frames:v", "1",
                                        "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        assert len(rgba) == 80 * size * 4
        center = (size // 2 * 80 + 40) * 4
        assert rgba[center:center + 4] == bytes((76, 148, 255, 255)), (
            "The blue marker was not saved at the center", list(rgba[center:center + 4]),
            "number of blue pixels", rgba.count(bytes((76, 148, 255, 255))),
            "number of red pixels", rgba.count(bytes((240, 68, 82, 255))))
        assert all(channel > 245 for channel in rgba[:4])
    with player(source, wait_for_media=False) as app:
        wait(lambda: app.get("video-params") and app.label("Edit"), "Photo did not reopen")
        app.call("keypress", "Ctrl+c")
        wait(lambda: "Image copied to" in app.ass(), "Ctrl+C did not copy the unedited photo")
    print("Verified photo zoom and pan in both modes, crop, rotate, flip, undo, top-bar Discard, and direct PNG export.")


def check_motion_photos(player, root, clip):
    motion = root / "Motion photos"
    motion.mkdir()
    base = motion / "Ordinary.jpg"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=160x96",
                    "-frames:v", "1", "-threads", "1", str(base)], check=True)
    short_clip = motion / "preview.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-i", clip, "-t", "1.5",
                    "-c", "copy", "-movflags", "+faststart", str(short_clip)], check=True)
    still, video = base.read_bytes(), short_clip.read_bytes()
    xmp_id = b"http://ns.adobe.com/xap/1.0/\0"
    camera = "http://ns.google.com/photos/1.0/camera/"

    def tagged(xml):
        xmp = xmp_id + xml.encode()
        return still[:2] + b"\xff\xe1" + struct.pack(">H", len(xmp) + 2) + xmp + still[2:]

    def pixel(length, extra=0):
        return tagged(f"""<x xmlns:g="{camera}" xmlns:c="http://ns.google.com/photos/1.0/container/"
            xmlns:i="http://ns.google.com/photos/1.0/container/item/" g:MotionPhoto="1">
            <c:Directory><c:Item i:Mime="image/jpeg" i:Semantic="Primary"/>
            <c:Item i:Mime="video/mp4" i:Semantic="MotionPhoto" i:Length="{length}"/>
            <c:Item i:Mime="image/jpeg" i:Semantic="GainMap" i:Length="{extra}"/>
            </c:Directory></x>""")

    def atom(kind, data):
        return struct.pack(">I4s", len(data) + 8, kind) + data

    fixture = Path(__file__).with_name("fixtures") / "grid.heic"
    material = {
        "Pixel.jpg": pixel(len(video), 4) + video + b"tail",
        "Older Pixel.jpg": tagged(f'<x xmlns:g="{camera}" g:MicroVideo="1" '
                                  f'g:MicroVideoOffset="{len(video)}"/>') + video,
        "HEIC motion.heic": fixture.read_bytes() + atom(b"mpvd", video),
        "iPhone.heic": fixture.read_bytes(),
        "Broken.jpg": pixel(len(video) * 2) + video,
    }
    block = struct.pack("<HHI", 0, 0x0A30, 16) + b"MotionPhoto_Data" + video
    directory = b"SEFH" + struct.pack("<IIHHII", 101, 1, 0, 0x0A30, len(block), len(block))
    material["Samsung.jpg"] = (tagged(f'<x xmlns:g="{camera}" g:MotionPhoto="1"/>')
                               + block + directory + struct.pack("<I4s", len(directory), b"SEFT"))
    for name, data in material.items():
        (motion / name).write_bytes(data)
    iphone_clip = motion / "iPhone.MOV"
    iphone_clip.write_bytes(video)

    def badge_in_place(app):
        badge = app.label("LIVE")
        dims = app.get("osd-dimensions")
        lines = app.ass().splitlines()
        if not (badge and dims and lines and dims["w"] > 0):
            return None
        width, height = map(int, lines[0].split())
        left = max(0, dims["ml"]) * width / dims["w"]
        top = max(0, dims["mt"]) * height / dims["h"]
        x, y = map(int, badge.groups())
        return badge if left <= x <= left + 110 and max(43, top) < y <= max(43, top) + 45 else None

    for name in ("Pixel.jpg", "Older Pixel.jpg", "Samsung.jpg", "HEIC motion.heic", "iPhone.heic"):
        photo = motion / name
        with player(photo, wait_for_media=False) as app:
            wait(lambda: app.label("Edit"), f"{name}: still didn't load")
            wait(lambda: badge_in_place(app), f"{name}: Live isn't at the top-left of the photo")
            count = app.get("playlist-count")
            app.click("LIVE")
            def playing():
                playing_path = app.get("path") or ""
                expected = playing_path == str(iphone_clip) if name == "iPhone.heic" else playing_path.startswith("coffee-ram://motion/")
                return expected and app.label("Stop") and app.get("video-params")
            wait(playing, f"{name}: motion clip didn't play")
            assert app.label("Fit") and app.label("Fill"), f"{name}: switched out of photo mode"
            if name == "Pixel.jpg":
                app.click("Stop")
            wait(lambda: app.get("path") == str(photo) and app.get("playlist-count") == count,
                 f"{name}: clip didn't return to the still and leave the queue")
        assert photo.read_bytes() == material[name], f"{name}: original changed"
    for photo in (base, motion / "Broken.jpg"):
        with player(photo, wait_for_media=False) as app:
            wait(lambda: app.label("Edit"), "ordinary still didn't open")
            assert not app.label("LIVE"), "invalid metadata displayed a Live button"
    print("Verified Pixel, legacy Pixel, Samsung, HEIC Motion Photos, and iPhone sidecars without leaving photo mode.")


def check_picture_settings(player, root, preview):
    folder = root / "picture settings"
    folder.mkdir()
    photo = folder / "Neutral.ppm"
    photo.write_bytes(b"P6\n240 160\n255\n" + (bytes((72, 72, 72)) * 100 +
                                               bytes((160, 160, 160)) * 140) * 160)
    video = folder / "Neutral.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-loop", "1", "-i", photo,
                    "-t", "3", "-c:v", "mpeg4", "-threads", "1", video], check=True)
    saved = root / "config/coffee/picture.json"
    screenshot = folder / "sample.png"

    def sample(app):
        def captured():
            try:
                app.call("screenshot-to-file", str(screenshot), "video")
                return True
            except AssertionError:
                return False  # The photo HUD can arrive before the first frame.

        wait(captured, "The picture-settings fixture did not present a frame")
        pixels = subprocess.check_output(["ffmpeg", "-v", "error", "-i", screenshot,
                                          "-pix_fmt", "rgb24", "-threads", "1", "-f", "rawvideo", "-"])
        return [pixels[(80 * 240 + x) * 3] for x in (60, 180)]

    def increase(app, label):
        match = wait(lambda: app.label(label), f"Missing picture control: {label}")
        width = int(app.ass().splitlines()[0].split()[0])
        app.click_pos(width - 40, int(match[2]))
        wait(lambda: app.get(label.lower()) == 5, f"{label} did not increase")

    def editor_pixel(app):
        preview.unlink(missing_ok=True)
        app.click("Edit")
        wait(preview.is_file, "The editor did not capture a photo")
        return preview.read_text().splitlines()[1]

    with player(photo) as app:
        wait(lambda: app.label("Edit"), "Photo didn't open")
        baseline = sample(app)
        neutral_editor = editor_pixel(app)
        app.click("Discard")
        wait(lambda: app.label("Edit"), "The unmodified editor did not close")
        app.call("keypress", "p")
        increase(app, "Brightness")
        brighter = sample(app)
        assert all(before + 3 < after for before, after in zip(baseline, brighter)), (baseline, brighter)
        assert app.get("contrast") == 0
        increase(app, "Contrast")
        contrasted = sample(app)
        assert contrasted[1] - contrasted[0] > brighter[1] - brighter[0], (brighter, contrasted)
        assert app.get("brightness") == 5
        assert json.loads(saved.read_text()) == {"brightness": 5, "contrast": 5}

        app.call("keypress", "ESC")
        captured = editor_pixel(app)
        assert captured == neutral_editor, (neutral_editor, captured)
        assert app.get("brightness") == app.get("contrast") == 5

    with player(video) as app:
        assert app.get("brightness") == app.get("contrast") == 5
        app.set("pause", True)
        adjusted = sample(app)
        app.call("keypress", "p")
        app.click("Reset Picture")
        wait(lambda: app.get("brightness") == app.get("contrast") == 0, "Reset Picture did not return to zero")
        wait(lambda: json.loads(saved.read_text()) == {"brightness": 0, "contrast": 0},
             "The reset was not saved")
        reset = sample(app)
        assert adjusted[1] - reset[1] > 3, (adjusted, reset)
    print("Verified live brightness and contrast on photos and video, neutral photo-editor capture, persistence, and reset.")


def check_gallery(player, root, clip, trace, picker_trace):
    album = root / "Gallery folder"
    album.mkdir()
    for i in range(1, 19):
        color = (200, 42, 32) if i % 2 else (12, 64, 215)
        w, h = (1320, 740) if i <= 7 else (240, 140)
        pixels = bytes(color) * (w * h)
        if i == 2:
            # Fine texture that used to shimmer in the separate fitted bitmap.
            rows = [bytes(color + (30, 55, 130)) * (w // 2),
                    bytes((30, 55, 130) + color) * (w // 2)]
            pixels = b"".join(rows) * (h // 2)
        (album / f"s{i}.ppm").write_bytes(f"P6\n{w} {h}\n255\n".encode() + pixels)
    (album / "s19.svg").write_text(
        '<svg xmlns="http://www.w3.org/2000/svg" width="240" height="140">'
        '<rect width="240" height="140" fill="green"/></svg>')
    (album / "ignore.txt").write_text("Not a photo")
    video = album / "s1.mov"
    subprocess.run(["ffmpeg", "-v", "error", "-i", clip, "-t", "1.5",
                    "-c", "copy", video], check=True)
    with player(locate=album) as app:
        app.click("Open")
        app.click("Open Folder as Gallery")
        wait(picker_trace.is_file, "Open Folder as Gallery did not ask for a directory")
        assert "--getexistingdirectory" in picker_trace.read_text()

    trace.unlink(missing_ok=True)
    with player("--gallery", album) as app:
        wait(lambda: app.label("Gallery · 1 / 19"), "Gallery background pass did not finish")
        assert app.get("path") == str(album / "s1.ppm")
        assert [Path(item["filename"]).name for item in app.get("playlist")] == [
            *(f"s{i}.ppm" for i in range(1, 19)), "s19.svg"]
        wait(lambda: trace.exists() and re.search(r"^6 add [1-9]\d*$", trace.read_text(), re.M),
             "The filmstrip did not draw thumbnail pixels")
        assert int(app.label("Fit")[2]) > int(app.label("Gallery · 1 / 19")[2]), (
            "The filmstrip must sit above the photo navigation bar")
        ratio = app.get("video-margin-ratio-bottom")
        assert ratio > 0
        dims = app.get("osd-dimensions")
        edge = round(dims["h"] * (1 - ratio))
        app.drag(dims["w"] // 2, edge + 5, dims["w"] // 2, edge - 42)
        wait(lambda: app.get("video-margin-ratio-bottom") > ratio + .04, "The filmstrip did not resize")
        ratio = app.get("video-margin-ratio-bottom")

        wait(lambda: app.label("LIVE"), "Gallery didn’t find the photo’s Live clip")
        app.click("LIVE")
        wait(lambda: app.get("path") == str(video) and app.label("Stop"), "Gallery Live did not play")
        assert app.label("Fit") and app.label("Gallery · 1 / 19")
        assert app.get("video-margin-ratio-bottom") == ratio
        app.click("Stop")
        wait(lambda: app.get("path") == str(album / "s1.ppm") and app.get("playlist-count") == 19,
             "Gallery Live didn’t return to the selected still")

        app.click("s2.ppm")
        wait(lambda: app.get("path") == str(album / "s2.ppm") and app.label("Gallery · 2 / 19"),
             "Clicking a thumbnail did not open the original photo")
        wait(lambda: app.get("video-out-params/w") == 1320 and app.get("video-out-params/h") == 740,
             "The player did not render the original photo dimensions")
        assert f"cached {album / 's2.ppm'}\n" in trace.read_text(), (
            "The foreground renderer did not receive the prefetched original")
        app.call("keypress", "RIGHT")
        wait(lambda: app.label("Gallery · 3 / 19"), "Arrow navigation didn’t update the gallery")
        app.call("keypress", "LEFT")
        wait(lambda: app.label("Gallery · 2 / 19"), "Previous didn’t restore the original")
        app.call("keypress", "RIGHT")
        wait(lambda: app.label("Gallery · 3 / 19"), "Next didn’t restore the original")

        app.call("mouse", dims["w"] // 2, round(dims["h"] * (1 - ratio)) + 25)
        app.call("keypress", "WHEEL_DOWN")
        wait(lambda: not app.label("s1.ppm"), "Scrolling didn’t move the filmstrip")
        assert app.get("path") == str(album / "s3.ppm"), "Scrolling changed the active photo"
        app.call("mouse", dims["w"] // 2, 100)
        app.call("keypress", "MBTN_RIGHT")
        wait(lambda: app.label("Open With") and app.label("Edit Photo"), "Photo actions are missing")
        app.call("keypress", "ESC")
        app.call("playlist-play-index", 3)
        wait(lambda: app.label("Gallery · 4 / 19"), "Gallery didn’t select the fourth photo")
        assert not re.search(r"^[78] add$", trace.read_text(), re.M), (
            "Gallery switching showed a separate bitmap instead of the native render")
    print("Verified gallery navigation from prefetched originals without a placeholder, filmstrip resizing and scrolling, and Live playback.")


def check_video_crop(player, root, preview):
    source, output = root / "Crop source.mp4", root / "Video crop.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=318x178:r=12:d=2",
                    "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libx264",
                    "-threads", "1", "-c:a", "aac", "-metadata", "title=Crop fixture", source], check=True)
    original = source.read_bytes()
    preview.unlink(missing_ok=True)
    with player(source, locate=output) as app:
        app.set("pause", True)
        app.click_pos(145, 145, 2)
        app.click("Crop Video")
        wait(preview.is_file, "Video crop preview did not open")
        x, y, w, h = map(int, preview.read_text().splitlines()[0].split())
        l, t, r, b = w // 4, h // 4, w * 3 // 4, h * 3 // 4
        app.drag(x + l, y + t, x + r, y + b)
        left, top = (int(l * 318 / w + .5) + 1) & ~1, (int(t * 178 / h + .5) + 1) & ~1
        width, height = (int(r * 318 / w + .5) & ~1) - left, (int(b * 178 / h + .5) & ~1) - top
        wait(lambda: f"{width} × {height}" in app.ass(), "Video crop did not align to the codec grid")
        app.click("Save crop")
        wait(output.is_file, "Cropped video was not saved", timeout=30)
        wait(lambda: app.label("Saved Video crop.mp4"), "Video export did not finish")

    assert source.read_bytes() == original
    meta = json.loads(subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_format", "-show_streams", "-of", "json", output]))
    assert meta["format"]["tags"]["title"] == "Crop fixture"
    assert "mp4" in meta["format"]["format_name"]
    assert [s["codec_name"] for s in meta["streams"]] == ["h264", "aac"]

    def ffmpeg(path, *args):
        return subprocess.check_output(
            ["ffmpeg", "-v", "error", "-flags", "+unaligned", "-i", path, *args, "-"])

    video = ("-map", "0:v", "-threads", "1", "-pix_fmt", "yuv420p", "-f", "rawvideo")
    assert ffmpeg(source, "-vf", f"crop={width}:{height}:{left}:{top}", *video) == ffmpeg(output, *video)
    audio = ("-map", "0:a", "-c", "copy", "-f", "data")
    assert ffmpeg(source, *audio) == ffmpeg(output, *audio)
    slices = ("-map", "0:v", "-c", "copy", "-bsf:v",
              "h264_mp4toannexb,filter_units=pass_types=1-5", "-f", "h264")
    assert ffmpeg(source, *slices) == ffmpeg(output, *slices)
    print("Verified the video crop kept the decoded pixels and encoded video slices and audio unchanged.")


def main(executable, probe):
    # libmpv IPC needs a short pathname, independently of the workspace path.
    with tempfile.TemporaryDirectory(prefix="coffee-history-") as name:
        root = Path(name)
        ipc, overlay, trace, preview, gallery_trace, picker_trace = (root / name for name in
            ("mpv.sock", "overlay", "transitions", "editor", "gallery", "directory-picker"))
        state = root / "state"
        saved = state / "coffee" / "playback-history.json"
        config = {"XDG_RUNTIME_DIR": name, "XDG_STATE_HOME": str(state),
                   "COFFEE_NO_UPDATE_CHECK": "1",
                   "XDG_CONFIG_HOME": str(root / "config"), "COFFEE_LIBMPV": probe,
                   "XDG_CACHE_HOME": str(root / "cache"),
                   "COFFEE_TEST_IPC": str(ipc), "COFFEE_TEST_OSD": str(overlay),
                   "COFFEE_TEST_PHOTO_TRANSITIONS": str(trace),
                   "COFFEE_TEST_GALLERY": str(gallery_trace),
                   "COFFEE_TEST_PICKER_TRACE": str(picker_trace),
                   "COFFEE_TEST_PHOTO_EDITOR": str(preview)}
        a, b, c, remember, recover = (root / entry for entry in
                                      ("Local clip.mp4", "remote.mp4", "next.mp4", "Remember.mp4", "recover.mp4"))
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=320x180:r=30:d=30",
                        "-c:v", "mpeg4", "-movflags", "+faststart", a], check=True)
        for path in (b, c, remember, recover):
            path.write_bytes(a.read_bytes())
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=20:d=16",
                        "-c:v", "mpeg4", "-movflags", "+faststart", root / "interrupted.mp4"], check=True)
        metadata = root / "chapters.txt"
        metadata.write_text(";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=12000\ntitle=First\n"
                            "[CHAPTER]\nTIMEBASE=1/1000\nSTART=12000\nEND=30000\ntitle=Second\n")
        chaptered = root / "Chapters.mkv"
        subprocess.run(["ffmpeg", "-v", "error", "-i", a, "-i", metadata, "-map_chapters", "1",
                        "-codec", "copy", chaptered], check=True)
        vod_playlist = root / "video.m3u8"
        subprocess.run(
            ["ffmpeg", "-v", "error", "-i", a, "-c:v", "libx264", "-preset", "ultrafast",
             "-g", "60", "-hls_time", "2", "-hls_playlist_type", "vod", vod_playlist], check=True)
        live_playlist = root / "live.m3u8"
        live_playlist.write_text(vod_playlist.read_text().replace("#EXT-X-PLAYLIST-TYPE:VOD\n", "")
                                 .replace("#EXT-X-ENDLIST\n", ""))
        server = ThreadingHTTPServer(("127.0.0.1", 0), partial(MediaServer, directory=name))
        server.available, server.unstall, server.complete = Event(), Event(), Event()
        Thread(target=server.serve_forever, daemon=True).start()
        host = f"http://127.0.0.1:{server.server_port}"
        remote, remote_other = host + "/remote.mp4?token=test", host + "/next.mp4"
        vod, live = host + "/video.m3u8", host + "/live.m3u8"
        offline, stall = host + "/recover.mp4", host + "/stall.mp4"
        interrupted = host + "/interrupted.mp4"
        renamed = root / "Renamed.mp4"
        picker = root / "kdialog"
        picker.write_text('''#!/bin/sh
for arg do
    if [ "$arg" = "--getexistingdirectory" ]; then
        printf '%s\\n' "$@" > "$COFFEE_TEST_PICKER_TRACE"
        exit 1
    fi
done
printf '%s\\n' "$COFFEE_TEST_LOCATED"
''')
        picker.chmod(0o755)

        @contextmanager
        def player(*paths, wait_for_media=True, locate=None):
            ipc.unlink(missing_ok=True)
            overlay.unlink(missing_ok=True)
            env = {**os.environ, **config}
            if locate is not None:
                env.update(XDG_CURRENT_DESKTOP="KDE", COFFEE_TEST_LOCATED=str(locate),
                           PATH=str(root) + os.pathsep + env["PATH"])
            with (root / "coffee.log").open("w+") as log:
                proc = subprocess.Popen([executable, *map(str, paths)],
                                        env=env, stdout=log, stderr=subprocess.STDOUT)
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
            check_repeat(player, a, root)
            check_photo_editor(player, root, preview)
            check_picture_settings(player, root, preview)
            check_motion_photos(player, root, a)
            check_gallery(player, root, a, gallery_trace, picker_trace)
            check_video_crop(player, root, preview)
            if os.environ.get("COFFEE_TEST_FEATURES_ONLY") == "1":
                return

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
                app.seek(17.2)
                app.call("keypress", "p")
                wait(lambda: app.label("Automatic HDR"), "Playback settings did not open")
                for _ in range(12):
                    if app.label("Up to 8 Mbps"):
                        break
                    app.call("keypress", "WHEEL_DOWN")
                    time.sleep(.06)
                app.click("Up to 8 Mbps")
                wait(lambda: "Loading media" not in app.ass()
                     and str(app.get("hls-bitrate")) == "8000000"
                     and app.get("pause") and abs((app.get("time-pos") or 0) - 17.2) < .3,
                     "HLS bitrate reload didn’t preserve the paused position")
            with player(live) as app:
                assert not app.get("duration") or not app.get("seekable") or app.get("partially-seekable")
            assert live not in positions(), "A live stream was given a bookmark"
            assert json.loads(saved.read_text())["streams"][:2] == [live, vod]
            print("Verified recent URL recall, local/HTTP/HLS resume across restarts, live stream history, and cleanup at EOF.")

            with player(remember) as app:
                app.seek(20)
            with player(remember) as app:
                wait(lambda: app.label("Resume from 0:20") and app.get("pause"),
                     "Media did not wait for a resume choice")
                time.sleep(5.25)  # Longer than the background checkpoint interval.
                assert app.get("time-pos") < 1 and positions()[str(remember)] == 20
            assert positions()[str(remember)] == 20
            with player() as app:
                app.click("Remember")
                wait(lambda: app.get("path") == str(remember) and (app.get("time-pos") or 0) >= 20
                     and not app.get("pause"), "Continue Watching did not open at the saved position")
            with player(remember) as app:
                app.click("Start over")
                wait(lambda: not app.get("pause") and (app.get("time-pos") or 0) < 2,
                     "Start over did not begin from the start")
                assert str(remember) not in positions()
                app.seek(15)
            remember.rename(renamed)
            with player(locate=renamed) as app:
                app.click("Remember")
                wait(lambda: app.get("path") == str(renamed) and (app.get("time-pos") or 0) >= 15,
                     "Locating a moved file didn’t relink and resume the bookmark")
            assert str(remember) not in positions() and str(renamed) in positions()
            with player(chaptered) as app:
                app.set("pause", True)
                app.call("keypress", "j")
                wait(lambda: app.label("0:12  ·  Second"), "Chapter list did not load from media")
                app.call("keypress", "DOWN")
                app.call("keypress", "DOWN")
                app.call("keypress", "ENTER")
                wait(lambda: abs((app.get("time-pos") or 0) - 12) < .3, "Keyboard didn't select the second chapter")
            print("Verified pending bookmarks, Continue Watching, relink, explicit restart, and keyboard chapter navigation.")

            with player(offline, wait_for_media=False) as app:
                wait(lambda: app.label("Retry"), "An unavailable stream did not offer Retry")
                server.available.set()
                app.click("Retry")
                wait(lambda: app.get("path") == offline and app.get("time-pos") is not None
                     and not app.label("Retry"), "Retry did not recover when the connection returned")

            with player(interrupted) as app:
                app.set("speed", 3)
                wait(lambda: app.label("Retry"), "A connection interrupted mid-file didn’t offer Retry")
                stopped = app.get("time-pos") or positions().get(interrupted, 0)
                assert 2 < stopped < 14, stopped
                app.set("speed", 1)
                server.complete.set()
                app.click("Retry")
                wait(lambda: not app.label("Retry") and not app.get("pause")
                     and not app.get("seeking") and abs((app.get("time-pos") or 0) - stopped) < .8,
                     "Retry did not return to the point where the stream was interrupted")

            try:
                with player(stall, c, wait_for_media=False) as app:
                    wait(lambda: app.label("Loading media"), "A slow stream did not show the loading panel")
                    app.click("Cancel")
                    wait(lambda: app.get("idle-active") and not app.label("Loading media"),
                         "Cancel did not return to the idle player")
                    assert [entry["filename"] for entry in app.get("playlist")] == [stall, str(c)]
            finally:
                server.unstall.set()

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
                loading = "Loading media"
                assert app.label(loading), "Opening a local file showed the empty screen first"
                first_frame = app.ass()
                assert not any(app.label(label) for label in ("Open Files", "Open Streams", "Coffee"))
                wait(lambda: app.ass() != first_frame, "The loading bar did not animate")
                writer = wait(open_writer, "Coffee did not try to open the local file")
                os.set_blocking(writer, True)
                with os.fdopen(writer, "wb") as pipe:
                    pipe.write(a.read_bytes())
                wait(lambda: app.get("time-pos") is not None and not app.label(loading),
                     "The loading bar stayed up after playback started")

            with player(root / "missing.mp4", wait_for_media=False) as app:
                wait(lambda: app.label("Open Files") and app.label("Open Streams")
                     and not app.label("Loading media") and app.label("Locate File"),
                     "A failed open did not return to the empty player")
            missing = root / "missing-queue-item.mp4"
            with player(a, missing, c) as app:
                app.call("playlist-play-index", 1)
                wait(lambda: app.label("Locate File") and app.label("Skip"),
                     "Missing queue item had no recovery actions")
                app.click("Skip")
                wait(lambda: app.get("path") == str(c) and not app.label("Skip"),
                     "Skip didn’t continue with the next playable queue item")
                assert [entry["filename"] for entry in app.get("playlist")] == [str(a), str(c)]
            with player(c) as app:
                app.call("keypress", "p")
                app.click("Smooth Playback")
                app.click("Use cache")
                app.click("Play prepared")
                wait(lambda: (app.get("current-tracks/video/title") or "").startswith("Coffee"),
                     "Smooth Playback did not select the prepared track")
                assert list((root / "cache" / "coffee" / "prepared").glob("v2-*.mp4"))
                assert not (root / "next-coffee.mp4").exists()
            print("Verified connection recovery, loading cancellation, missing queue entries, and the Smooth Playback cache.")

            midi = root / "Notes.mid"
            midi.write_bytes(bytes.fromhex(
                "4d546864 00000006 0000 0001 0060 4d54726b 0000000f "
                "00c000 00903c64 60803c00 00ff2f00"
            ))
            pls = root / "playlist.pls"
            pls.write_text("[playlist]\nFile2=next.mp4\nFile1=Notes.mid\nNumberOfEntries=2\nVersion=2\n")
            xspf = root / "playlist.xspf"
            xspf.write_text("""<playlist version="1" xmlns="http://xspf.org/ns/0/"><trackList>
              <track><location>Notes.mid</location></track>
              <track><location>next.mp4</location></track>
              </trackList></playlist>""")
            for document in [pls, xspf]:
                with player(locate=document) as app:
                    app.call("keypress", "l")
                    app.click("Load")
                    wait(lambda: app.get("path") == str(midi) and app.get("audio-codec-name") == "pcm_s16le",
                         f"{document.suffix} did not open the MIDI file as playable audio")
                    assert [entry["filename"] for entry in app.get("playlist")] == [str(midi), str(c)]
            print("Verified PLS and XSPF imports in the playlist UI, including a queued Standard MIDI file.")
            with player(a, locate=c) as app:
                app.click("Open")
                app.click("Add files to queue")
                wait(lambda: app.get("playlist-count") == 2, "Add did not append a file")
                app.call("keypress", "l")
                wait(lambda: app.label("02  next.mp4"), "The HUD did not show the appended file")
                assert app.get("path") == str(a), "Adding interrupted the current video"
            check_cached_navigation(player, root)
            check_slideshow(player, root, trace)
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    main(*(str(Path(arg).resolve()) for arg in sys.argv[1:]))
