"""Local-only multicast, RTP/SDP, and optional RTSP/RTMP/SRT smoke tests.

Usage: python3 tests/network-streams.py target/debug/coffee [path/to/mediamtx]
Requires FFmpeg with libx264. Multicast stays on the local loopback interface.
"""

from contextlib import contextmanager
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def port(kind):
    with socket.socket(socket.AF_INET, kind) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def process(args, logfile):
    with logfile.open("w+") as log:
        child = subprocess.Popen(args, cwd=logfile.parent, stdout=log, stderr=subprocess.STDOUT)
        try:
            yield child
        except BaseException:
            log.seek(0)
            print(log.read(), file=sys.stderr)
            raise
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)


def check(url, label):
    result = subprocess.run([coffee, "--smoke-test", url], text=True, capture_output=True, timeout=30)
    assert result.returncode == 0 and "160 × 90" in result.stdout, (label, result.stdout, result.stderr)
    print(f"Decoded {label}")


def wait_ready(check, child, message):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline and child.poll() is None:
        if check():
            return
        time.sleep(.04)
    raise AssertionError(message)


def accepts_connection(host, number):
    try:
        with socket.create_connection((host, number), timeout=.1):
            return True
    except OSError:
        return False


coffee = str(Path(sys.argv[1]).resolve())
mediamtx = str(Path(sys.argv[2]).resolve()) if len(sys.argv) > 2 else None
with tempfile.TemporaryDirectory(prefix="coffee-stream-smoke-") as name:
    root = Path(name)
    sample = root / "test.ts"
    subprocess.run(
        ["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=160x90:r=12:d=3",
         "-c:v", "mpeg2video", "-g", "6", "-threads", "1", "-f", "mpegts", sample], check=True,
    )
    ffmpeg = ["ffmpeg", "-nostdin", "-loglevel", "warning", "-re", "-stream_loop", "-1", "-i", sample]
    for protocol, mux, address in [
        ("udp", "mpegts", "239.255.10.21"), ("rtp", "rtp_mpegts", "239.255.10.22")
    ]:
        number = port(socket.SOCK_DGRAM)
        dest = f"{protocol}://{address}:{number}?localaddr=127.0.0.1"
        with process([*ffmpeg, "-c", "copy", "-f", mux, dest + "&ttl=0"], root / f"{protocol}.log"):
            check(dest, f"{protocol.upper()} multicast")

    sdp = root / "channel.sdp"
    number = port(socket.SOCK_DGRAM)
    video = ["-an", "-c:v", "libx264", "-preset", "ultrafast", "-threads", "1", "-g", "6"]
    with process([*ffmpeg, *video, "-sdp_file", sdp, "-f", "rtp", f"rtp://127.0.0.1:{number}"],
                 root / "sdp.log") as sender:
        wait_ready(lambda: sdp.is_file() and sdp.stat().st_size > 0, sender, "FFmpeg did not write SDP")
        check(str(sdp), "H.264 RTP from an SDP file")

    if mediamtx:
        rtsp_port = port(socket.SOCK_STREAM)
        rtmp_port = port(socket.SOCK_STREAM)
        srt_port = port(socket.SOCK_DGRAM)
        config = root / "mediamtx.yml"
        config.write_text(f"""rtspAddress: 127.0.0.1:{rtsp_port}
rtspTransports: [tcp]
rtmpAddress: 127.0.0.1:{rtmp_port}
hls: false
webrtc: false
srtAddress: 127.0.0.1:{srt_port}
moq: false
paths:
  camera:
""")
        with process([mediamtx, config], root / "rtsp-server.log") as server:
            wait_ready(lambda: accepts_connection("127.0.0.1", rtsp_port), server, "RTSP server did not listen")
            url = f"rtsp://127.0.0.1:{rtsp_port}/camera"
            with process([*ffmpeg, *video, "-f", "rtsp", "-rtsp_transport", "tcp", url],
                         root / "rtsp-sender.log"):
                wait_ready(lambda: "is publishing" in (root / "rtsp-server.log").read_text(),
                           server, "No camera feed was published")
                check(url, "RTSP camera over TCP")
                check(f"rtmp://127.0.0.1:{rtmp_port}/camera", "RTMP camera")
                protocols = subprocess.check_output(["ffmpeg", "-hide_banner", "-protocols"], text=True).split()
                if "srt" in protocols:
                    check(f"srt://127.0.0.1:{srt_port}?streamid=read:camera", "SRT camera")
