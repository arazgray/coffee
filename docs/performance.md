# Coffee 1.20 performance benchmark

## Performance changes compared with Coffee 1.18.1

Baseline: `v1.18.1` (`7f63348`). Both executables were built with
`cargo build --release --locked`. Five measured samples per build after a
warmup, on an Intel Core i7-8550U with Linux x86-64, Xvfb, libmpv 0.41.0, and
FFmpeg 8.1.2. The numbers below are medians in milliseconds unless marked
otherwise. The [raw samples](performance-1.19-samples.json) label the two
builds `before` and `after`. The development build (`18c1f77` in the tables)
includes the performance changes and the fix for cached photos in large
folders. It predates the 1.20 top bar and photo editing changes.

### Launch to the first HUD or playback frame

| Workload | 1.18.1 | Optimized |
| --- | ---: | ---: |
| Empty window | 743 | 620 |
| Start of libmpv initialization | 289 | 200 |
| 12 MP JPEG | 1,016 | 950 |
| 4K PNG | 1,196 | 1,069 |
| SVG with text | 1,080 | 974 |
| SVG without text | 1,075 | 867 |
| Animated WebP | 1,000 | 844 |
| Tiled HEIC | 993 | 839 |
| 1080p H.264 | 2,245 | 924 |
| WAV | 758 | 639 |
| MIDI | 963 | 660 |
| HTTP video (loopback) | 1,876 | 893 |
| HLS video (loopback) | 2,216 | 969 |
| PQ video, first SDR LUT applied | 2,056 | 1,647 |
| HLG video, first SDR LUT applied | 2,299 | 1,464 |

### Photos and editing

| Workload | 1.18.1 | Optimized |
| --- | ---: | ---: |
| Open a 4,096-item photo folder | 1,208 | 995 |
| Next photo | 81.3 | 95.0 |
| Previous photo | 95.5 | 80.8 |
| Fill zoom | 2.6 | 0.7 |
| Copy a 12 MP photo | 354 | 354 |
| Start a Live Photo clip | 1,101 | 183 |
| Enter slideshow fullscreen | 0.6 | 1.4 |
| Advance to next slideshow frame | 215 | 179 |
| Open the 12 MP photo editor | 262 | 197 |
| Rotate | 142.9 | 65.8 |
| Flip horizontally | 75.2 | 24.7 |
| Flip vertically | 81.7 | 34.9 |
| Drag photo crop | 12.9 | 9.3 |
| Apply photo crop | 19.1 | 17.6 |
| Undo photo crop | 31.8 | 28.4 |
| Drag pencil | 21.0 | 33.4 |
| Undo pencil stroke | 27.7 | 26.1 |
| Export 12 MP PNG | 167 | 169 |

### Queues, video and resources

| Workload | 1.18.1 | Optimized |
| --- | ---: | ---: |
| Import 1,000 playlist entries | 184.8 | 50.5 |
| Import playlist to first video frame | 1,516 | 396 |
| Open that playlist panel | 838.3 | 29.6 |
| Open video info | 53.7 | 29.2 |
| Exact video seek | 172.1 | 150.8 |
| Next video in queue | 217.4 | 56.6 |
| First seek thumbnail | 107.0 | 126.0 |
| Cached thumbnail | 29.2 | 30.0 |
| Add subtitles | 16.8 | 30.8 |
| Open video crop | 202.4 | 214.7 |
| Reopen crop on the same video | 187.3 | 51.3 |
| Drag video crop | 17.0 | 13.3 |
| Export cropped video | 306.1 | 307.3 |
| Smooth Playback, prepare 3 s of 720p | 1,680 | 1,529 |
| Switch to prepared video | 9.4 | 9.9 |
| Empty window CPU, ms/s | 1,185 | 30 |
| Empty window main thread CPU, ms/s | 15 | 15 |
| Empty window RSS, MiB | 305 | 301 |
| Empty trial synchronous mpv reads | 1,543 | 120 |
| Empty trial wall time inside synchronous mpv reads, ms | 211.3 | 4.3 |
| 4,096-item folder RSS, MiB | 345 | 342 |
| 1080p playback CPU, ms/s | 733 | 700 |
| 1080p playback RSS, MiB | 505 | 377 |
| 1080p dropped frames over 3 seconds (median) | 0 | 0 |

The large idle CPU drop was measured under Xvfb. It does not measure battery
life, and steady 1080p playback used only about 5% less CPU. Video crop export,
PNG export, and copying a photo were roughly flat. The first seek thumbnail
took 19 ms longer at the median; Next Photo, starting video crop, pencil
drag, and adding subtitles added about 12–14 ms each. Previous Photo was
15 ms faster. The two directions did not move consistently in an earlier run,
so treat the navigation difference as specific to these samples.

A [four-sample experiment](performance-1.19-thumbnail-followup.json) tried
warming the thumbnail index as soon as the first video frame arrived.
It reduced the first-thumbnail median from
133 ms to 126 ms, but raised the worst sample from 161 ms to 213 ms and
increased median exact-seek time from 156 ms to 176 ms. That experiment
didn’t ship.

The startup path no longer spawns `vulkaninfo` or loads mpv's unused built-in
UI scripts. On a detected Intel/AMD display GPU without Vulkan Video, Auto
tries VA-API first and retains mpv's full fallback. The HUD uses libmpv
property notifications and formats only visible playlist rows. Batches of
direct loads preserve read-ahead for photos in large folders. Photo flips
operate in place when the buffer is unshared,
rotations use tiles, and crop dragging reuses the scaled background. Video
crop reuses unchanged inspection results without skipping export validation.
SVG loads fonts on demand and HDR writes the same decimal LUT values with a
fixed-width formatter.

## Large JPEG follow-up

The [three paired runs](performance-large-jpeg-samples.json) compared the
development build before and after the album read-ahead changes, before the
editor changes. A cold open of a 39 MB, 60-megapixel JPEG on an external
spinning USB drive fell from **2.25 s to 1.90 s**. The first Next click went
from **1.32 s to 1.23 s**, and subsequent switches to photos already in
memory took **1.10 s vs. 1.06 s**. These are full-resolution frames.
Read-ahead overlaps disk work but does not cache decoded 60-megapixel
frames.

## Reproduce

Build both versions with the release profile. Keep a copy of the baseline executable before rebuilding, so both binaries use the same system libmpv, FFmpeg, drivers, and display. `tests/benchmark.py` builds a small Linux libmpv probe, creates synthetic media, and uses a temporary config, history, and clipboard session under Xvfb. It does not use the user's media or make requests to public streaming or update servers.

```sh
env -u WAYLAND_DISPLAY xvfb-run -a -s '-screen 0 1280x800x24 +extension GLX' \
  python3 tests/benchmark.py \
  --build before=target/perf/coffee-baseline \
  --build after=target/perf/coffee-fixed \
  --repeat 5 --json target/perf/samples.json
```

The runner discards one warmup per binary and alternates which binary runs first. Each launch is a fresh process; the OS file cache is not flushed. Empty launch ends at the first submitted home-screen HUD. Media launch and seek end at libmpv's playback-restart event, not at a display's physical refresh. Editor and thumbnail timings end at a submitted preview; export timings end when the app reports completion. Scripted file selection excludes the time a person spends in a dialog.

CPU is Coffee's process CPU time per second of wall time (1,000 ms/s is one full core). It includes libmpv but excludes subprocesses such as FFmpeg, Xvfb, and the fixture server. Memory is resident memory, not peak allocation. HTTP and HLS use loopback fixtures. HDR tests measure the first LUT applied to a forced SDR target; separate pixel tests check color correctness.

The workload covers empty launch; JPEG, PNG, SVG, animated WebP, tiled HEIC, H.264, WAV, MIDI, HTTP and HLS launch; a large photo folder; navigation, zoom, copy, Live Photo and slideshow; the photo editor; playlist import and display; exact seek, thumbnails, subtitles, video crop, Smooth Playback, and PQ/HLG conversion. It does not simulate a physical HDR screen, remote network conditions, every codec, or the native Windows and macOS desktops.
