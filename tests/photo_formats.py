"""Generate small images for the package smoke tests."""
import gzip
from pathlib import Path
import struct
import sys
import zipfile
import zlib


def write_psd(path, width, height):
    header = struct.pack(">4sH6xHIIHHIIIH", b"8BPS", 1, 3, height, width, 8, 3, 0, 0, 0, 0)
    path.write_bytes(header + bytes(width * height * 2) + b"\xff" * (width * height))


def write_tiff(path, width, height):
    # Little-endian RGB TIFF with one uncompressed strip.
    bits = 8 + 2 + 10 * 12 + 4
    pixels = bytes([48, 96, 192]) * (width * height)
    tags = [
        (256, 4, 1, width), (257, 4, 1, height), (258, 3, 3, bits),
        (259, 3, 1, 1), (262, 3, 1, 2), (273, 4, 1, bits + 6),
        (277, 3, 1, 3), (278, 4, 1, height), (279, 4, 1, len(pixels)), (284, 3, 1, 1),
    ]
    entries = b"".join(struct.pack("<HHII", *tag) for tag in tags)
    path.write_bytes(struct.pack("<2sHIH", b"II", 42, 8, len(tags)) + entries
                     + struct.pack("<IHHH", 0, 8, 8, 8) + pixels)


def write_extended(root):
    width, height = 32, 24
    swatch = bytes([180, 80, 40])
    svg = (b'<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24">'
           b'<rect width="32" height="24" fill="#b45028"/></svg>')
    (root / "swatch.svgz").write_bytes(gzip.compress(svg))
    rgba16 = struct.pack(">4H", *(v * 257 for v in [*swatch, 255]))
    (root / "swatch.ff").write_bytes(b"farbfeld" + struct.pack(">II", width, height)
                                     + rgba16 * width * height)

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    rows = (b"\0" + swatch * width) * height
    png = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
    for extension, entry in (
        ("ora", "mergedimage.png"), ("kra", "mergedimage.png"),
        ("procreate", "QuickLook/Thumbnail.png"),
    ):
        with zipfile.ZipFile(root / f"swatch.{extension}", "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr(entry, png)

    # PCX: 8-bit planar RGB, RLE-encoded scanlines.
    header = bytearray(128)
    header[:4] = bytes([10, 5, 1, 8])
    struct.pack_into("<4H", header, 4, 0, 0, width - 1, height - 1)
    header[65] = 3
    struct.pack_into("<2H", header, 66, width, 1)
    line = b"".join(bytes([0xc0 | width, value]) for value in swatch)
    (root / "swatch.pcx").write_bytes(header + line * height)


def write_dng(path, width=128, height=96, phase=0):
    """Uncompressed 12-bit RGGB ramp in a 16-bit TIFF strip."""
    def short(*values):
        return struct.pack("<" + "H" * len(values), *values)

    def long(*values):
        return struct.pack("<" + "I" * len(values), *values)

    pixels = b"".join(short(64 + (x * 17 + y * 31 + phase) % 4000)
                      for y in range(height) for x in range(width))
    matrix = b"".join(struct.pack("<ii", n, 10000)
                      for n in (32406, -15372, -4986, -9689, 18758, 415, 557, -2040, 10570))
    tags = [
        (254, 4, long(0)), (256, 4, long(width)), (257, 4, long(height)),
        (258, 3, short(16)), (259, 3, short(1)), (262, 3, short(32803)),
        (271, 2, b"Coffee\0"), (272, 2, b"Synthetic RAW\0"),
        (273, 4, None), (274, 3, short(1)), (277, 3, short(1)),
        (278, 4, long(height)), (279, 4, long(len(pixels))), (284, 3, short(1)),
        (33421, 3, short(2, 2)), (33422, 1, bytes([0, 1, 1, 2])),
        (50706, 1, bytes([1, 4, 0, 0])), (50707, 1, bytes([1, 1, 0, 0])),
        (50708, 2, b"Coffee Synthetic RAW\0"), (50710, 1, bytes([0, 1, 2])),
        (50711, 3, short(1)), (50714, 3, short(64)), (50717, 4, long(4095)),
        (50721, 10, matrix), (50722, 10, matrix),
        (50728, 5, long(1, 1, 1, 1, 1, 1)), (50778, 3, short(17)), (50779, 3, short(21)),
    ]
    header = struct.pack("<2sHIH", b"II", 42, 8, len(tags))
    entry_end = len(header) + 12 * len(tags) + 4
    sizes = {1: 1, 2: 1, 3: 2, 4: 4, 5: 8, 10: 8}
    extra = bytearray()
    entries = bytearray()
    strip = entry_end + sum((len(data) + 1) & ~1 for _, _, data in tags if data and len(data) > 4)
    for tag, kind, data in tags:
        if data is None:
            data = long(strip)
        entries.extend(struct.pack("<HHI", tag, kind, len(data) // sizes[kind]))
        if len(data) <= 4:
            entries.extend(data.ljust(4, b"\0"))
        else:
            entries.extend(long(entry_end + len(extra)))
            extra.extend(data)
            if len(extra) % 2:
                extra.append(0)
    path.write_bytes(header + entries + long(0) + extra + pixels)


if __name__ == "__main__":
    root = Path(sys.argv[1])
    root.mkdir(parents=True, exist_ok=True)
    write_psd(root / "preview.psd", 64, 48)
    write_dng(root / "sensor.dng")
    for ext in ("tif", "tiff", "tff"):
        write_tiff(root / f"preview.{ext}", 64, 48)
    (root / "preview.svg").write_text("""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 48">
        <rect x="2" y="2" width="60" height="44" rx="4" fill="#c87242"/>
        <text x="12" y="30" font-family="sans-serif" font-size="18" fill="white">Coffee</text>
    </svg>""", encoding="utf-8")
