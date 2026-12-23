"""Verify first decoded frames using the runtime the package actually loads."""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.request import urlopen

from photo_formats import write_dng


FIXTURES = Path(__file__).with_name("fixtures")
VVC_URL = "https://fate-suite.ffmpeg.org/vvc/wpp-single-slice-pic.vvc"
VVC_DIGEST = "3e84f434f351d6b6a38be6d398b15fa5f6ab184efab6e26b29e869e71612c4bb"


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("coffee")
    parser.add_argument("--prores-raw", action="store_true",
                        help="also test ProRes RAW on an FFmpeg 8.1+ runtime")
    args = parser.parse_args()
    exe = Path(args.coffee)
    binary = str(exe.resolve()) if exe.is_file() else args.coffee
    with tempfile.TemporaryDirectory(prefix="coffee-formats-") as directory:
        root = Path(directory)
        raw = root / "RAW café.DNG"
        write_dng(raw)
        smoke(binary, raw, "RAW rendering: Full sensor decode", "128 × 96")
        smoke(binary, FIXTURES / "gainmap.heic", "Source range: HDR (PQ)", "16 × 16", preload=True)
        if args.prores_raw:
            smoke(binary, FIXTURES / "prores-raw.mov", "Video codec: Apple ProRes RAW", "128 × 96")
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
