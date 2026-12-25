"""Generate a small MPEG-TS with an original ARIB STD-B24 caption."""

import binascii
from pathlib import Path
import subprocess
import sys
import tempfile

PMT = 0x1000
CAPTION = 0x120


def crc32_mpeg(data):
    remainder = 0xFFFFFFFF
    for byte in data:
        remainder ^= byte << 24
        for _ in range(8):
            remainder = ((remainder << 1) ^ (0x04C11DB7 if remainder & 0x80000000 else 0)) & 0xFFFFFFFF
    return remainder.to_bytes(4, "big")


def caption_packet(text, ticks, continuity):
    unit = b"\x1f\x20" + len(text).to_bytes(3, "big") + text
    statement = b"\x3f" + len(unit).to_bytes(3, "big") + unit
    group = b"\x04\x00\x00" + len(statement).to_bytes(2, "big") + statement
    group += binascii.crc_hqx(group, 0xFFFF).to_bytes(2, "big")
    payload = b"\x80\xff\xf0" + group
    pts = bytes([
        0x21 | ((ticks >> 29) & 0x0E), (ticks >> 22) & 0xFF,
        ((ticks >> 14) & 0xFE) | 1, (ticks >> 7) & 0xFF, (ticks << 1 & 0xFE) | 1,
    ])
    pes = b"\x00\x00\x01\xbd" + (8 + len(payload)).to_bytes(2, "big") + b"\x84\x80\x05" + pts + payload
    padding = 183 - len(pes)
    assert padding > 0
    packet = bytes([0x47, 0x40 | (CAPTION >> 8), CAPTION & 0xFF, 0x30 | continuity, padding, 0])
    return packet + b"\xff" * (padding - 1) + pes


def make(destination):
    with tempfile.TemporaryDirectory(prefix="coffee-arib-") as folder:
        source = Path(folder) / "video.ts"
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
             "color=blue:s=320x240:r=25:d=4", "-c:v", "mpeg2video", "-threads", "1",
             "-muxdelay", "0", "-muxpreload", "0", "-f", "mpegts", source],
            check=True,
        )
        data = source.read_bytes()
    assert len(data) % 188 == 0
    assert all(data[i] == 0x47 for i in range(0, len(data), 188))
    output = bytearray()
    captions = 0
    pmt_count = 0
    for i in range(0, len(data), 188):
        packet = data[i:i + 188]
        pid = int.from_bytes(packet[1:3], "big") & 0x1FFF
        if pid == PMT and packet[1] & 0x40:
            assert packet[3] & 0x30 == 0x10 and packet[4] == 0 and packet[5] == 2
            size = int.from_bytes(packet[6:8], "big") & 0xFFF
            section = bytearray(packet[5:5 + 3 + size - 4])
            desc = b"\x52\x01\x30\xfd\x02\x00\x08"
            section.extend(bytes([6, 0xE0 | (CAPTION >> 8), CAPTION & 0xFF, 0xF0, len(desc)]))
            section.extend(desc)
            size = len(section) + 1
            section[1:3] = (0xB000 | size).to_bytes(2, "big")
            updated = packet[:5] + section + crc32_mpeg(section)
            output.extend(updated.ljust(188, b"\xff"))
            pmt_count += 1
            if pmt_count == 5:
                output.extend(caption_packet(b"\x0eARIB caption probe", 90_000, captions))
                captions += 1
            elif pmt_count == 18:
                output.extend(caption_packet(b"\x0c", 270_000, captions))
                captions += 1
        else:
            output.extend(packet)
    assert captions == 2
    destination.write_bytes(output)


if __name__ == "__main__":
    make(Path(sys.argv[1]))
