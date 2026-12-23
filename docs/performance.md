# Coffee 1.19 performance benchmark

## Coffee 1.19 vs. 1.18.1

Baseline: `v1.18.1` (`7f63348`). Both executables were built with
`cargo build --release --locked`. Five measured samples per build after a
warmup, on an Intel Core i7-8550U with Linux x86-64, Xvfb, libmpv 0.41.0, and
FFmpeg 8.1.2. The numbers below are medians in milliseconds unless marked
otherwise. The [raw samples](performance-1.19-samples.json) label the two
builds `before` and `after`; the after build was measured before the version
string was bumped to `1.19.0`.

### Launch to the first HUD or playback frame

| Workload | 1.18.1 | 1.19 |
| --- | ---: | ---: |
| Empty window | 804 | 680 |
| Start of libmpv initialization | 344 | 214 |
| 12 MP JPEG | 1,087 | 958 |
| 4K PNG | 1,190 | 1,158 |
| SVG with text | 1,150 | 1,068 |
| SVG without text | 1,182 | 1,024 |
| Animated WebP | 1,123 | 882 |
| Tiled HEIC | 1,178 | 894 |
| 1080p H.264 | 2,158 | 968 |
| WAV | 863 | 701 |
| MIDI | 1,045 | 723 |
| HTTP video (loopback) | 2,162 | 967 |
| HLS video (loopback) | 2,125 | 1,010 |
| PQ video, first SDR LUT applied | 1,979 | 1,690 |
| HLG video, first SDR LUT applied | 2,065 | 1,719 |

### Photos and editing

| Workload | 1.18.1 | 1.19 |
| --- | ---: | ---: |
| Open a 4,096-item photo folder | 1,355 | 1,052 |
| Next photo | 93.1 | 92.8 |
| Previous photo | 106.3 | 85.6 |
| Fill zoom | 2.8 | 0.7 |
| Copy a 12 MP photo | 424 | 355 |
| Start a Live Photo clip | 1,429 | 186 |
| Enter slideshow fullscreen | 3.3 | 0.9 |
| Advance to next slideshow frame | 214 | 218 |
| Open the 12 MP photo editor | 260 | 193 |
| Rotate | 145.1 | 70.5 |
| Flip horizontally | 91.9 | 23.5 |
| Flip vertically | 101.5 | 28.1 |
| Drag photo crop | 10.7 | 14.1 |
| Apply photo crop | 19.3 | 23.8 |
| Undo photo crop | 27.7 | 29.3 |
| Drag pencil | 29.9 | 25.6 |
| Undo pencil stroke | 29.8 | 27.2 |
| Export 12 MP PNG | 188 | 158 |

### Queues, video and resources

| Workload | 1.18.1 | 1.19 |
| --- | ---: | ---: |
| Import 1,000 playlist entries | 193.9 | 32.5 |
| Import playlist to first video frame | 1,655 | 417 |
| Open that playlist panel | 604.0 | 29.4 |
| Open video info | 54.8 | 29.4 |
| Exact video seek | 189.4 | 151.7 |
| Next video in queue | 222.0 | 57.6 |
| First seek thumbnail | 108.6 | 124.0 |
| Cached thumbnail | 28.6 | 29.8 |
| Add subtitles | 17.6 | 20.8 |
| Open video crop | 232.1 | 205.0 |
| Reopen crop on the same video | 205.8 | 36.7 |
| Drag video crop | 25.2 | 10.7 |
| Export cropped video | 316.0 | 311.4 |
| Smooth Playback, prepare 3 s of 720p | 1,607 | 1,592 |
| Switch to prepared video | 19.2 | 28.2 |
| Empty window CPU, ms/s | 1,180 | 20 |
| Empty window main thread CPU, ms/s | 20 | 15 |
| Empty window RSS, MiB | 305 | 301 |
| Empty trial synchronous mpv reads | 1,525 | 120 |
| Empty trial wall time inside synchronous mpv reads, ms | 234 | 3.7 |
| 4,096-item folder RSS, MiB | 345 | 343 |
| 1080p playback CPU, ms/s | 727 | 707 |
| 1080p playback RSS, MiB | 511 | 380 |
| 1080p dropped frames over 3 seconds (median) | 0 | 0 |

The idle CPU drop was reproduced in this Xvfb run; it is not a battery-life or
native desktop claim. Steady 1080p playback CPU changed much less. Next photo,
slideshow advance, video export, and actual transcode time were roughly flat.
Some short actions got slower: photo crop apply (+4.5 ms), the first seek
thumbnail (+15.4 ms), and switching to a prepared track (+9 ms). The slowest
observed photo crop drag did fall from 29.9 to 18.3 ms. The sample is too small
to treat a few milliseconds of movement as a reliable platform-wide change.

A [four-sample follow-up](performance-1.19-thumbnail-followup.json) tried warming the thumbnail index as soon as the
first video frame arrived. It reduced the first-thumbnail median from
133 ms to 126 ms, but raised the worst sample from 161 ms to 213 ms and
increased median exact-seek time from 156 ms to 176 ms. That experiment
didn't ship in 1.19.

The startup path no longer spawns `vulkaninfo` or loads mpv's unused built-in
UI scripts. On a detected Intel/AMD display GPU without Vulkan Video, Auto
tries VA-API first and retains mpv's full fallback. The HUD uses libmpv
property notifications, loads local queues in batches, and formats visible
playlist rows only. Photo flips operate in place when the buffer is unshared,
rotations use tiles, and crop dragging reuses the scaled background. Video
crop reuses unchanged inspection results without skipping export validation.
SVG loads fonts on demand and HDR writes the same decimal LUT values with a
fixed-width formatter.

## Reproduce

Build both versions with the release profile. Keep a copy of the baseline executable before rebuilding, so both binaries use the same system libmpv, FFmpeg, drivers, and display. `tests/benchmark.py` builds a small Linux libmpv probe, creates synthetic media, and uses a temporary config, history, and clipboard session under Xvfb. It does not use the user's media or make requests to public streaming or update servers.

```sh
env -u WAYLAND_DISPLAY xvfb-run -a -s '-screen 0 1280x800x24 +extension GLX' \
  python3 tests/benchmark.py \
  --build before=target/perf/coffee-baseline \
  --build after=target/perf/coffee-optimized \
  --repeat 5 --json target/perf/samples.json
```

The runner discards one warmup per binary and alternates which binary runs first. Each launch is a fresh process; the OS file cache is not flushed. Empty launch ends at the first submitted home-screen HUD. Media launch and seek end at libmpv's playback-restart event, not at a display's physical refresh. Editor and thumbnail timings end at a submitted preview; export timings end when the app reports completion. Scripted file selection excludes the time a person spends in a dialog.

CPU is Coffee's process CPU time per second of wall time (1,000 ms/s is one full core). It includes libmpv but excludes subprocesses such as FFmpeg, Xvfb, and the fixture server. Memory is resident memory, not peak allocation. HTTP and HLS use loopback fixtures. HDR tests measure the first LUT applied to a forced SDR target; separate pixel tests check color correctness.

The workload covers empty launch; JPEG, PNG, SVG, animated WebP, tiled HEIC, H.264, WAV, MIDI, HTTP and HLS launch; a large photo folder; navigation, zoom, copy, Live Photo and slideshow; the photo editor; playlist import and display; exact seek, thumbnails, subtitles, video crop, Smooth Playback, and PQ/HLG conversion. It does not simulate a physical HDR screen, remote network conditions, every codec, or the native Windows and macOS desktops.
