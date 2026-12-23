"""Verify first decoded frames using the runtime the package actually loads."""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.request import urlopen

from audio_formats import write_dsd, write_modules, write_rmi_and_cue
from photo_formats import write_dng, write_extended


FIXTURES = Path(__file__).with_name("fixtures")
VVC_URL = "https://fate-suite.ffmpeg.org/vvc/wpp-single-slice-pic.vvc"
VVC_DIGEST = "3e84f434f351d6b6a38be6d398b15fa5f6ab184efab6e26b29e869e71612c4bb"
FATE = "https://fate-suite.ffmpeg.org"


def smoke(binary, media, *labels, preload=False):
    args = [binary, "--smoke-test", *(["--preload"] if preload else []), media.resolve()]
    test = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=40)
    output = test.stdout.decode("utf-8", errors="replace")
    # GitHub's redirected Windows stdout may use CP1252. Keep the UTF-8
    # decoder log (including mpv's track marker) intact in the CI output.
    sys.stdout.buffer.write(output.encode("utf-8"))
    assert test.returncode == 0, (media, test.returncode)
    for label in labels:
        assert label in output, (media, label)


def verified_fixture(root, slug, size, digest):
    path = root / slug.split("/")[-1]
    if directory := os.environ.get("COFFEE_TEST_FORMATS"):
        data = (Path(directory) / path.name).read_bytes()
    else:
        with urlopen(f"{FATE}/{slug}", timeout=30) as response:
            data = response.read(size + 1)
    assert len(data) == size and hashlib.sha256(data).hexdigest() == digest, slug
    path.write_bytes(data)
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("coffee")
    parser.add_argument("--prores-raw", action="store_true",
                        help="also test ProRes RAW on an FFmpeg 8.1+ runtime")
    parser.add_argument("--apv", action="store_true",
                        help="also test APV on a runtime with an APV decoder")
    args = parser.parse_args()
    exe = Path(args.coffee)
    binary = str(exe.resolve()) if exe.is_file() else args.coffee
    with tempfile.TemporaryDirectory(prefix="coffee-formats-") as directory:
        root = Path(directory)
        raw = root / "RAW café.DNG"
        write_dng(raw)
        smoke(binary, raw, "RAW rendering: Full sensor decode", "128 × 96")
        smoke(binary, FIXTURES / "gainmap.heic", "Source range: HDR (PQ)", "16 × 16", preload=True)
        smoke(binary, FIXTURES / "swatch.jxl", "32 × 24", "Format: png_pipe", preload=True)
        smoke(binary, FIXTURES / "animated.jxl", "32 × 24", "Format: apng", preload=True)
        smoke(binary, FIXTURES / "swatch.jxr", "32 × 24", "Format: png_pipe")
        smoke(binary, FIXTURES / "scrgb.jxr", "32 × 24", "Source range: HDR (PQ)")
        smoke(binary, FIXTURES / "sample.spx", "Audio codec: speex")
        write_extended(root)
        for extension in ("svgz", "ff", "ora", "kra", "procreate", "pcx"):
            smoke(binary, root / f"swatch.{extension}", "32 × 24", preload=True)
        write_rmi_and_cue(root)
        for filename in ("one-note.rmi", "album.cue"):
            smoke(binary, root / filename, "Audio codec: pcm_s16le")
        write_dsd(root)
        write_modules(root)
        for extension in ("dsf", "dff"):
            smoke(binary, root / f"silence.{extension}", "Audio codec: dsd_")
        for filename in ("one-note.mod", "empty.xm", "empty.s3m", "empty.it"):
            smoke(binary, root / filename, "Audio codec: pcm_s16le")
        for name, size, digest in (
            ("dovi-p5.mp4", 4182, "11fe599fd77e31e26fbf855bae1cd9931df9f261a0a7b1dce9fad9b236677c4b"),
            ("dovi-p81.mp4", 3941, "3313278f3dc49b0b3680ec7c3d72622ec0a770faff9721c5842aaf899d5471c5"),
        ):
            clip = verified_fixture(root, "mov/" + name, size, digest)
            smoke(binary, clip, "Video codec: H.265 / HEVC", "Source range: HDR (PQ)")
        if args.prores_raw:
            smoke(binary, FIXTURES / "prores-raw.mov", "Video codec: Apple ProRes RAW", "128 × 96")
        if args.apv:
            clip = verified_fixture(root, "apv/profile_400-10.apv", 81636,
                                    "a2fefc03d916fd7621b7c2927dd2f7422083178fde4842e730fb77802cc0b0e8")
            smoke(binary, clip, "Video codec: Advanced Professional Video", "320 × 180")
        path = root / "sample.vvc"
        if fixture := os.environ.get("COFFEE_TEST_VVC"):
            data = Path(fixture).read_bytes()
        else:
            with urlopen(VVC_URL, timeout=30) as response:
                data = response.read(2048)
        assert hashlib.sha256(data).hexdigest() == VVC_DIGEST
        path.write_bytes(data)
        smoke(binary, path, "Video codec: H.266 / VVC", "256 × 256")


if __name__ == "__main__":
    main()
