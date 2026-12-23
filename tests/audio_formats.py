"""Generate small local audio files without platform-specific encoders."""
import math
import struct
import wave


def write_rmi_and_cue(root):
    events = b"\0\xc0\0\0\x90\x3c\x64\x60\x80\x3c\0\0\xff\x2f\0"
    midi = (b"MThd" + struct.pack(">I3H", 6, 0, 1, 96)
            + b"MTrk" + struct.pack(">I", len(events)) + events)
    body = b"RMIDdata" + struct.pack("<I", len(midi)) + midi + bytes(len(midi) % 2)
    (root / "one-note.rmi").write_bytes(b"RIFF" + struct.pack("<I", len(body)) + body)
    with wave.open(str(root / "album.wav"), "wb") as out:
        out.setparams((2, 2, 44100, 0, "NONE", "not compressed"))
        out.writeframes(bytes(44100 * 2 * 2 * 2))
    (root / "album.cue").write_text('FILE "album.wav" WAVE\n'
                                     '  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n'
                                     '  TRACK 02 AUDIO\n    INDEX 01 00:01:00\n', encoding="ascii")


def write_dsd(root):
    """About 0.1 s of quiet DSD64 at 2.8224 MHz."""
    data = bytes([0x69]) * (9 * 4096 * 2)
    header = b"DSD " + struct.pack("<QQQ", 28, 28 + 52 + 12 + len(data), 0)
    fmt = b"fmt " + struct.pack("<QIIIIIIQII", 52, 1, 0, 2, 2, 2822400, 1, len(data) * 4, 4096, 0)
    (root / "silence.dsf").write_bytes(header + fmt + b"data" + struct.pack("<Q", 12 + len(data)) + data)

    def chunk(tag, payload):
        return tag + struct.pack(">Q", len(payload)) + payload + (b"\0" if len(payload) % 2 else b"")

    sound = (b"SND " + chunk(b"FS  ", struct.pack(">I", 2822400))
             + chunk(b"CHNL", struct.pack(">H4s4s", 2, b"SLFT", b"SRGT"))
             + chunk(b"CMPR", b"DSD \x03DSD"))
    (root / "silence.dff").write_bytes(
        chunk(b"FRM8", b"DSD " + chunk(b"FVER", bytes([1, 5, 0, 0]))
              + chunk(b"PROP", sound) + chunk(b"DSD ", data)))


def write_modules(root):
    """A looping sample in MOD and structurally valid empty tracker patterns."""
    name = b"Coffee tracker test"
    sample = b"Sine".ljust(22, b"\0") + struct.pack(">HBBHH", 16, 0, 48, 0, 16)
    pattern = bytearray(1024)
    pattern[:4] = bytes([1, 0xac, 0x10, 0])
    wave = bytes(round(100 * math.sin(math.tau * i / 32)) % 256 for i in range(32))
    (root / "one-note.mod").write_bytes(
        name.ljust(20, b"\0") + sample + bytes(30 * 30) + bytes([1, 0x7f])
        + bytes(128) + b"M.K." + pattern + wave)

    xm = (b"Extended Module: " + name.ljust(20, b"\0") + b"\x1a" + b"Coffee".ljust(20, b"\0")
          + struct.pack("<HI8H", 0x0104, 276, 1, 0, 4, 1, 0, 1, 6, 125) + bytes(256)
          + struct.pack("<IBHH", 9, 0, 64, 0))
    (root / "empty.xm").write_bytes(xm)

    s3m = bytearray(96)
    s3m[:28] = name.ljust(28, b"\0")
    s3m[28:30] = b"\x1a\x10"
    struct.pack_into("<6H", s3m, 32, 2, 0, 1, 0, 0x1320, 1)
    s3m[44:52] = b"SCRM\x40\x06\x7d\xb0"
    s3m[64:96] = b"\0" + b"\xff" * 31
    pattern = bytes(64)
    (root / "empty.s3m").write_bytes(s3m + b"\0\xff" + struct.pack("<H", 7)
                                     + bytes(12) + struct.pack("<H", len(pattern) + 2) + pattern)

    it = bytearray(192)
    it[:30] = b"IMPM" + name.ljust(26, b"\0")
    struct.pack_into("<8H", it, 32, 2, 0, 0, 1, 0x0214, 0x0214, 1, 0)
    it[48:54] = bytes([128, 128, 6, 125, 128, 0])
    it[64:128] = b"\x20" + b"\xff" * 63
    it[128:192] = b"\x40" * 64
    (root / "empty.it").write_bytes(it + b"\0\xff" + struct.pack("<IHHI", 198, 64, 64, 0) + pattern)
