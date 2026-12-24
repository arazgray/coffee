"""Exercise Coffee's gpu-next color conversion on an SDR desktop (X11/Wayland).

Pass the Coffee executable, the libmpv probe from playback-history.py, and
optionally a neutral PQ ramp with the same sample codes (e.g. Chrome's clip).
Requires FFmpeg with libx265 and Pillow. If mkvmerge is on PATH, also test
container-only HDR metadata. This test reads pixels via mpv's screenshot command.
"""

from collections import Counter
import os
from pathlib import Path
import runpy
import shutil
import socket
import struct
import subprocess
import sys
import tempfile

from PIL import Image


helpers = runpy.run_path(str(Path(__file__).with_name("playback-history.py")))
Player, wait = helpers["Player"], helpers["wait"]
CODES = [64, 450, 509, 573, 636, 723, 789]
CHROME_158 = [0, 98, 135, 186, 222, 254, 255]
SATURATED_YUV = [(488, 563, 590), (364, 566, 626), (503, 434, 457), (472, 481, 624),
                 (563, 436, 409), (458, 655, 470), (613, 471, 472)]
# Exact scalar RWTMO after the limited-range BT.2020 non-constant-luminance matrix.
SATURATED_REFERENCE = [(248, 46, 195), (186, 0, 110), (0, 172, 14), (255, 0, 63),
                       (0, 234, 6), (0, 64, 255), (49, 234, 121)]


def make_clip(root, transfer, suffix="", params="", swatches=None):
    w, h = 448, 192
    if swatches is None:
        swatches = [(y, 512, 512) for y in CODES]
    image = b"".join(
        b"".join(struct.pack("<H", sample) * (w // (len(swatches) * subsample)) for sample in plane)
        * (h // subsample)
        for plane, subsample in zip(zip(*swatches), (1, 2, 2))
    )
    path = root / f"{transfer}{suffix}.mkv"
    subprocess.run([
        "ffmpeg", "-v", "error", "-f", "rawvideo", "-pixel_format", "yuv420p10le",
        "-video_size", f"{w}x{h}", "-framerate", "12", "-i", "pipe:0",
        "-vf", f"setparams=range=limited:color_primaries=bt2020:color_trc={transfer}:colorspace=bt2020nc",
        "-c:v", "libx265", "-preset", "ultrafast",
        "-x265-params", ("lossless=1:pools=1:frame-threads=1:log-level=error:"
                         f"colorprim=bt2020:transfer={transfer}:colormatrix=bt2020nc:range=limited") + params,
        "-pix_fmt", "yuv420p10le", "-colorspace", "bt2020nc", "-color_range", "tv",
        "-color_primaries", "bt2020", "-color_trc", transfer, path,
    ], input=image * 24, check=True)
    return path


def sample(app, path):
    app.call("screenshot-to-file", str(path), "video")
    with Image.open(path) as image:
        rgb = image.convert("RGB")
        w, h = image.size
        return [rgb.getpixel((w * (2 * i + 1) // 14, h // 2)) for i in range(7)]


def same_ramp(a, b, tolerance=1):
    assert max_delta(a, b) <= tolerance, (a, b)


def max_delta(a, b):
    return max(abs(x - y) for p, q in zip(a, b) for x, y in zip(p, q))


def wait_for_ramp(app, path, reference, tolerance):
    # The LUT property can change before gpu-next has drawn with it.
    actual = []

    def presented():
        actual[:] = sample(app, path)
        return max_delta(actual, reference) <= tolerance

    try:
        wait(presented, "The new LUT did not reach the renderer")
    except AssertionError as error:
        raise AssertionError((actual, reference)) from error
    return actual


def hud_palette(app, path):
    app.call("screenshot-to-file", str(path), "window")
    with Image.open(path) as image:
        rgb = image.convert("RGB")
        pixels = getattr(rgb, "get_flattened_data", rgb.getdata)
        colors = Counter(pixel for pixel in pixels()
                         if max(pixel) - min(pixel) >= 4)
    # A large opaque settings background stands out against the neutral ramp.
    panel, count = colors.most_common(1)[0]
    assert count > 200, (panel, count)
    return panel


def main(exe, probe, pq_clip=None):
    with tempfile.TemporaryDirectory(prefix="coffee-hdr-") as name:
        root = Path(name)
        pq = Path(pq_clip) if pq_clip else make_clip(root, "smpte2084")
        hlg = make_clip(root, "arib-std-b67")
        sdr = make_clip(root, "bt709")
        mdcv = ":master-display=G(8500,39850)B(6550,2300)R(35400,14600)WP(15635,16450)L(40000000,50)"
        tagged = make_clip(root, "smpte2084", "-cll", mdcv + ":max-cll=250,50")
        master = make_clip(root, "smpte2084", "-master", mdcv + ":max-cll=0,50")
        cll_only = make_clip(root, "smpte2084", "-cll-only", ":max-cll=250,50")
        saturated = make_clip(root, "smpte2084", "-saturated", swatches=SATURATED_YUV)
        containers = {}
        if mkvmerge := shutil.which("mkvmerge"):
            for label, fields in {
                "stream-cll": ["--max-content-light", "0:250"],
                "stream-mdcv": ["--max-luminance", "0:4000", "--min-luminance", "0:0.005"],
                "stream-fall": ["--max-frame-light", "0:600"],
            }.items():
                path = root / f"{label}.mkv"
                subprocess.run([mkvmerge, "-q", "-o", path, *fields, pq], check=True)
                containers[label] = path
        ipc, overlay = root / "mpv.sock", root / "overlay"
        env = {
            **os.environ, "XDG_RUNTIME_DIR": name, "XDG_STATE_HOME": str(root / "state"),
            "XDG_CONFIG_HOME": str(root / "config"), "COFFEE_LIBMPV": probe,
            "COFFEE_TEST_IPC": str(ipc), "COFFEE_TEST_OSD": str(overlay),
        }
        # Use a private Coffee owner without disconnecting the display from
        # a real Wayland session (relative sockets otherwise use the temp dir).
        if (display := os.environ.get("WAYLAND_DISPLAY")) and not Path(display).is_absolute():
            env["WAYLAND_DISPLAY"] = str(Path(os.environ["XDG_RUNTIME_DIR"]) / display)
        with (root / "coffee.log").open("w+") as log:
            proc = subprocess.Popen([exe, pq], env=env, stdout=log, stderr=subprocess.STDOUT)
            try:
                wait(ipc.is_socket, "Coffee IPC did not start")
                with socket.socket(socket.AF_UNIX) as peer:
                    peer.settimeout(5)
                    peer.connect(str(ipc))
                    with peer.makefile("rwb") as pipe:
                        app = Player(pipe, overlay)
                        wait(lambda: app.get("video-params") and app.get("video-target-params"),
                             "Video did not reach the renderer")
                        assert app.get("video-params/gamma") == "pq"
                        wait(lambda: app.get("lut"),
                             "PQ did not activate the conversion on an automatic SDR target")
                        auto_target = app.get("video-target-params/gamma")
                        app.set("pause", True)
                        if auto_target == "srgb":
                            same_ramp(sample(app, root / "pq-auto.png"), [(ref,) * 3 for ref in CHROME_158], 2)
                        app.call("keypress", "p")
                        wait(lambda: app.label("Off (SDR only)"), "Playback settings did not open")
                        palette = [hud_palette(app, root / "hud-auto.png")]
                        app.click("Off (SDR only)")
                        wait(lambda: app.get("target-trc") == "srgb"
                             and app.get("video-target-params/gamma") == "srgb" and app.get("lut"),
                             "SDR sRGB conversion did not activate")
                        actual = sample(app, root / "pq.png")
                        palette.append(hud_palette(app, root / "hud-off.png"))
                        print("libmpv:", app.get("mpv-version"), "automatic SDR transfer:", auto_target, flush=True)
                        print("PQ sRGB (Coffee):", actual, "Chrome 158:", CHROME_158, flush=True)
                        same_ramp(actual, [(ref,) * 3 for ref in CHROME_158], 2)

                        app.click("Prefer native HDR")
                        wait(lambda: app.get("target-colorspace-hint") in (True, "yes")
                             and app.get("video-target-params/gamma") == auto_target and app.get("lut"),
                             "Prefer native HDR sent an HDR surface to this SDR desktop")
                        assert app.get("target-colorspace-hint-mode") == "target"
                        palette.append(hud_palette(app, root / "hud-prefer.png"))
                        app.click("Off (SDR only)")
                        wait(lambda: app.get("target-trc") == "srgb" and app.get("lut"),
                             "SDR mode did not return")
                        assert app.get("treat-srgb-as-power22") == "input"
                        assert max_delta(palette[:1] * len(palette), palette) <= 2, palette
                        print("Playback settings palette stays stable across all three HDR modes:", palette)

                        # Edit a single parameter in the real Playback UI and
                        # check that a new GPU LUT and different pixels result.
                        first = app.get("lut")
                        app.click("Custom Mapping")
                        app.click("Use custom values")
                        original_mapping_panel = hud_palette(app, root / "hud-custom-before.png")
                        match = wait(lambda: app.label("Auto"), "Missing manual source peak")
                        w, h = map(int, app.ass().splitlines()[0].split())
                        size = app.get("osd-dimensions")
                        x = round((int(match[1]) + 65) * size["w"] / w)
                        y = round(int(match[2]) * size["h"] / h)
                        app.call("mouse", x, y)
                        app.call("mouse", x, y, 0)
                        wait(lambda: app.label("250 nits") and app.get("lut") not in (None, "", first),
                             "Manual peak did not change the active conversion")
                        custom_pixels = sample(app, root / "custom.png")
                        assert custom_pixels != actual
                        new_mapping_panel = hud_palette(app, root / "hud-custom-after.png")
                        same_ramp([original_mapping_panel], [new_mapping_panel], 2)
                        custom_lut = app.get("lut")
                        app.click("Chrome default (RWTMO)")
                        wait(lambda: app.get("lut") and app.get("lut") != custom_lut,
                             "Default conversion did not return")
                        app.call("keypress", "ESC")
                        app.call("keypress", "ESC")

                        app.open(tagged)
                        wait(lambda: app.get("video-params/max-cll") == 250
                             and app.get("video-params/max-luma") == 4000 and app.get("lut"),
                             "MaxCLL/MDCV did not reach the render frame")
                        cll_pixels = sample(app, root / "cll.png")
                        same_ramp(cll_pixels, custom_pixels)

                        app.open(cll_only)
                        wait(lambda: app.get("video-out-params/max-cll") == 250 and app.get("lut"),
                             "MaxCLL without MDCV did not reach the render frame")
                        same_ramp(sample(app, root / "cll-only.png"), custom_pixels)

                        app.open(master)
                        wait(lambda: app.get("video-params/max-luma") == 4000 and app.get("lut"),
                             "Mastering metadata did not reach the render frame")
                        master_pixels = sample(app, root / "mdcv.png")
                        assert master_pixels[5][1] < actual[5][1] - 10
                        print("Decoded MaxCLL overrides MDCV; zero MaxCLL uses MDCV.", flush=True)

                        for label, field, value, ref in [
                            ("stream-cll", "max-cll", 250, custom_pixels),
                            ("stream-mdcv", "max-luma", 4000, master_pixels),
                            ("stream-fall", "max-fall", 600, actual),
                        ]:
                            if label not in containers:
                                continue
                            app.open(containers[label])
                            wait(lambda: app.get(f"video-out-params/{field}") == value and app.get("lut"),
                                 f"{label} did not reach the render frame")
                            same_ramp(sample(app, root / f"{label}.png"), ref)
                        if containers:
                            print("Container-only MaxCLL/MDCV fallback and ignored MaxFALL verified.", flush=True)

                        app.open(saturated)
                        wait(lambda: app.get("video-out-params/max-luma") == 10000
                             and app.get("video-out-params/max-fall") == 0 and app.get("lut"),
                             "Saturated PQ fixture did not activate the fallback curve")
                        colors = wait_for_ramp(app, root / "saturated.png", SATURATED_REFERENCE, 3)
                        print("Saturated PQ (Coffee):", colors, flush=True)

                        # Exercise the bypass using a forced PQ swapchain; this
                        # is a routing test, not a native-HDR display measure.
                        app.set("target-trc", "pq")
                        wait(lambda: app.get("video-target-params/gamma") == "pq" and not app.get("lut"),
                             "PQ output did not bypass the SDR mapping")
                        app.set("target-trc", "srgb")
                        app.open(hlg)
                        wait(lambda: app.get("video-params/gamma") == "hlg" and app.get("lut"),
                             "HLG did not activate the GPU conversion")
                        hlg_rgb = sample(app, root / "hlg.png")
                        assert hlg_rgb[0] == (0, 0, 0) and all(
                            a[1] < b[1] for a, b in zip(hlg_rgb, hlg_rgb[1:]))
                        print("HLG sRGB (Coffee):", [p[1] for p in hlg_rgb], flush=True)

                        app.open(sdr)
                        wait(lambda: app.get("video-params/gamma") not in ("pq", "hlg") and not app.get("lut"),
                             "SDR playback did not bypass the conversion")
                        print("Custom controls, HLG, SDR input and PQ output bypass verified.", flush=True)
            except Exception:
                log.seek(0)
                print(log.read(), flush=True)
                raise
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=8)


if __name__ == "__main__":
    main(*(str(Path(arg).resolve()) for arg in sys.argv[1:]))
