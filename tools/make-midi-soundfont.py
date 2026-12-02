#!/usr/bin/env python3
"""Generate Coffee's small General MIDI sound bank from original waveforms.

No recordings, external soundfonts, or third-party samples are used.
"""

from array import array
import math
from pathlib import Path
import random
import struct
import sys

RATE = 22050
PERIOD = 50
PITCH = 69
SAMPLES = array("h")
HEADERS = []


def chunk(tag, data):
    return tag + struct.pack("<I", len(data)) + data + b"\0" * (len(data) % 2)


def group(tag, parts):
    return chunk(b"LIST", tag + b"".join(parts))


def label(name):
    return name.encode("ascii")[:19].ljust(20, b"\0")


def words(*numbers):
    return struct.pack("<" + "H" * len(numbers), *(value & 65535 for value in numbers))


def cents(seconds):
    return round(1200 * math.log2(seconds))


def sample(name, wave, loop=False):
    index = len(HEADERS)
    start = len(SAMPLES)
    peak = max(1.0, max(map(abs, wave)))
    SAMPLES.extend(round(amplitude * 24500 / peak) for amplitude in wave)
    end = len(SAMPLES)
    SAMPLES.extend([0] * 46)
    loop_start = start + PERIOD * 2 if loop else start + 1
    loop_end = end - PERIOD * 2 if loop else end - 1
    HEADERS.append(struct.pack("<20sIIIIIBbHH", label(name), start, end, loop_start,
                               loop_end, RATE, PITCH, -4 if loop else 0, 0, 1))
    return index


# The 128 General MIDI program numbers map to the 16 instrument families.
# Values include harmonic amplitudes plus attack, decay, sustain, release.
FAMILIES = [
    ("Piano",   [1, .28, .14, .06, .035],  .003, .8,  155, .35),
    ("Bells",   [1, .025, .36, 0, .2],     .003, .7,  350, .65),
    ("Organ",   [1, .4, .28, .15, .1],     .021, .6,    0, .12),
    ("Guitar",  [1, .43, .29, .14, .09],   .004, .34, 185, .23),
    ("Bass",    [1, .25, .2, .02],        .009, .36,  75, .18),
    ("Strings", [1, .34, .3, .24, .2],    .100, .55,  24, .35),
    ("Ensemble",[1, .14, .29, .14, .08],   .120, .6,   36, .4),
    ("Brass",   [1, .57, .44, .31, .22],   .038, .3,   40, .19),
    ("Reed",    [1, .03, .43, .01, .2],    .027, .5,   18, .15),
    ("Pipe",    [1, .13, .05, .01],        .041, .3,   22, .17),
    ("Lead",    [1, .58, .4, .3, .18],     .012, .6,   12, .17),
    ("Pad",     [1, .1, .16, .07, .025],   .32,  .8,   28, .65),
    ("FX",      [1, .19, .29, .12, .24],   .13,  .4,   90, .65),
    ("World",   [1, .47, .12, .21, .06],   .006, .47, 135, .23),
    ("Mallet",  [1, .01, .19, .035, .07],  .002, .38, 315, .27),
    ("Effects", [1, .03, .12, .06, .09],   .05,  .6,  180, .38),
]

INSTRUMENTS = []
for name, harmonics, attack, decay, sustain, release in FAMILIES:
    period = [sum(gain * math.sin(math.tau * (harmonic + 1) * frame / PERIOD)
                  for harmonic, gain in enumerate(harmonics)) for frame in range(PERIOD)]
    sample_id = sample(name, period * 32, loop=True)
    INSTRUMENTS.append((name, [[(34, cents(attack)), (36, cents(decay)),
        (37, sustain), (38, cents(release)), (54, 1), (53, sample_id)]]))


def noise_drum(name, frequency, duration, decay, color):
    rng = random.Random(name)
    wave = []
    previous = 0.0
    for frame in range(round(duration * RATE)):
        t = frame / RATE
        phase = math.tau * (frequency * t + 5.0 * (1 - math.exp(-t * 24)))
        noise = rng.uniform(-1, 1)
        bright = (noise - previous) * .6
        previous = noise
        attack = min(1, frame / 15)
        pulse = math.sin(phase) * (1 - color) + bright * color
        wave.append(pulse * attack * math.exp(-t * decay))
    return sample(name, wave)


DRUMS = [
    (noise_drum("Kick", 53, .29, 19, .05), {35, 36}),
    (noise_drum("Snare", 177, .24, 22, .68), {38, 39, 40}),
    (noise_drum("Tom", 104, .32, 14, .07), {41, 43, 45, 47, 48, 50, 60, 61, 62, 63, 64}),
    (noise_drum("Closed Hat", 540, .14, 54, .98), {42, 44}),
    (noise_drum("Cymbal", 490, .36, 13, .97), {46, 49, 51, 52, 55, 57, 59, 81}),
    (noise_drum("Click", 660, .11, 39, .38), {37, 56, 58, 75, 76, 77, 80}),
    (noise_drum("Percussion", 290, .22, 24, .34), set()),
]
drum_zones = []
for key in range(35, 82):
    sample_id = next((i for i, keys in DRUMS if key in keys), DRUMS[-1][0])
    drum_zones.append([(43, key | key << 8), (34, -12000), (38, cents(.13)),
                       (58, key), (53, sample_id)])
INSTRUMENTS.append(("GM Percussion", drum_zones))


def presets():
    headers, bags, generators = [], [], []
    for bank, program in [(0, i) for i in range(128)] + [(128, 0)]:
        instrument = program // 8 if bank == 0 else len(INSTRUMENTS) - 1
        name = FAMILIES[instrument][0] + f" {program + 1}" if bank == 0 else "GM Percussion"
        headers.append(struct.pack("<20sHHHIII", label(name), program, bank, len(bags), 0, 0, 0))
        bags.append(words(len(generators), 0))
        generators.append(words(41, instrument))
    headers.append(struct.pack("<20sHHHIII", label("EOP"), 0, 0, len(bags), 0, 0, 0))
    bags.append(words(len(generators), 0))
    generators.append(words(0, 0))
    return [chunk(b"phdr", b"".join(headers)), chunk(b"pbag", b"".join(bags)),
            chunk(b"pmod", bytes(10)), chunk(b"pgen", b"".join(generators))]


def instruments():
    headers, bags, generators = [], [], []
    for name, zones in INSTRUMENTS:
        headers.append(label(name) + words(len(bags)))
        for zone in zones:
            bags.append(words(len(generators), 0))
            generators.extend(words(op, value) for op, value in zone)
    headers.append(label("EOI") + words(len(bags)))
    bags.append(words(len(generators), 0))
    generators.append(words(0, 0))
    return [chunk(b"inst", b"".join(headers)), chunk(b"ibag", b"".join(bags)),
            chunk(b"imod", bytes(10)), chunk(b"igen", b"".join(generators))]


if sys.byteorder != "little":
    SAMPLES.byteswap()
metadata = group(b"INFO", [chunk(b"ifil", words(2, 1)), chunk(b"isng", b"EMU8000\0"),
                           chunk(b"INAM", b"Coffee GM Lite\0\0")])
samples = group(b"sdta", [chunk(b"smpl", SAMPLES.tobytes())])
headers = HEADERS + [label("EOS") + bytes(26)]
layout = group(b"pdta", presets() + instruments() + [chunk(b"shdr", b"".join(headers))])
destination = Path(__file__).resolve().parents[1] / "assets" / "Coffee-GM.sf2"
destination.write_bytes(chunk(b"RIFF", b"sfbk" + metadata + samples + layout))
