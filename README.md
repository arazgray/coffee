<p align="center">
  <img src="assets/coffee.png" alt="Coffee logo" width="96">
  <h1 align="center" style="display:inline">Coffee</h1>
</p>

<p align="center">
  <strong>Everything you love to play, in one place</strong><br>
  <strong>Stupidly fast, highly optimized, and built for Linux, macOS, and Windows.</strong><br>
  A native media player for video, music, and photos, built with Rust, libmpv, and FFmpeg.
</p>

<p align="center">
  <a href="https://github.com/arazgray/coffee/releases">
    <img src="https://img.shields.io/github/v/release/arazgray/coffee?label=version&color=brightgreen" alt="Version">
  </a>
  <img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT">
  <img src="https://img.shields.io/github/last-commit/arazgray/coffee" alt="Last Commit">
  <img src="https://img.shields.io/github/languages/top/arazgray/coffee" alt="Top Language">
</p>

![Coffee playing a video on KDE Plasma, with the playback controls visible](screenshot.png)

## Download

**Coffee 1.24** · [Latest release](https://github.com/arazgray/coffee/releases/latest) · [SHA-256 checksums](https://github.com/arazgray/coffee/releases/download/v1.24/SHA256SUMS.txt)

| OS | Architecture |
| --- | --- |
| Linux — Ubuntu, Kubuntu, Debian (`.deb`) | [x86-64](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-amd64.deb) · [ARM64](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-arm64.deb) |
| Linux — Fedora (`.rpm`) | [x86-64](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-media-player-1.24.0-1.x86_64.rpm) · [ARM64](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-media-player-1.24.0-1.aarch64.rpm) |
| Linux — Arch and other distributions (`.tar.gz`) | [x86-64](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-linux-x86_64.tar.gz) · [ARM64](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-linux-aarch64.tar.gz) |
| macOS (`.zip`) | [Apple Silicon (ARM64)](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-macos-arm64.zip) · [Intel (x86-64)](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-macos-x86_64.zip) |
| Windows x64 | [Setup (.exe)](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-windows-x86_64-setup.exe) · [Portable (.zip)](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-windows-x86_64.zip) · [Runtime sources](https://github.com/arazgray/coffee/releases/download/v1.24/coffee-1.24.0-windows-x86_64-runtime-sources.zip) |

## Install

Coffee requires **libmpv 0.41 or newer**.

- **Ubuntu, Kubuntu, and Debian-based systems:** use the `.deb` on a release that provides libmpv 0.41 or newer. Older stock repositories may not supply a new enough version.
- **Fedora:** use the `.rpm` on Fedora 44 or newer. **Arch and other Linux distributions:** use the Linux `.tar.gz` with your distribution’s libmpv and `xdg-utils`. For file dialogs, install your desktop’s `xdg-desktop-portal` backend or KDialog. Coffee prefers KDialog on KDE. The archive contains `bin/` and `share/` directories that can be installed under a user or system prefix.
- **Windows x64:** the per-user setup `.exe` and portable ZIP include libmpv, LibRaw, libheif, and FFmpeg. Neither needs MSYS2.
- **macOS (Apple Silicon and Intel):** run `brew install --cask arazgray/tap/coffee` to install Coffee and its dependencies from the [project’s Homebrew tap](https://github.com/arazgray/homebrew-tap). For a manual install, run `brew install mpv libheif libraw ffmpeg` and extract the zip for your CPU. The app is not notarized, so macOS may block it on first launch.

To build from source, install Rust and run `cargo test --locked` and `cargo build --release --locked`. On Linux, `sh install.sh` installs the result for the current user. `coffee --smoke-test path/to/media` checks opening and decoding a file without creating a player window. `COFFEE_LIBMPV` can point to a different libmpv installation.

**Smooth Playback** needs the FFmpeg command-line program with `libx264` and `zscale` for the software path. Seek thumbnails also use it; the timeline still displays times and chapter names without it. Install `ffmpeg` from your Linux package manager or `brew install ffmpeg` on macOS. Set `COFFEE_FFMPEG` to use a different executable. On Linux, the subtitle font picker uses `fc-list` from the `fontconfig` package.

## Updating Coffee

Coffee checks GitHub in the background when the main window opens and periodically while it stays open. When a newer stable version is available, **Update** appears beside **Info** in the top bar, or inside **Info** in a narrow window. Clicking **Update** downloads the matching package, verifies its SHA-256, saves your playback position, and restarts Coffee after installation. The check alone never installs anything. Set `COFFEE_NO_UPDATE_CHECK=1` to turn off background checks, or use `coffee --check-update` for a one-time check.

Linux `.deb` and `.rpm` installs use the system package manager and may ask for administrator approval via PolicyKit (`pkexec`). On macOS, Coffee uses Homebrew for its cask in Applications or replaces a standalone `Coffee.app`; macOS may ask for approval. For the portable Windows build, keep Coffee in its own folder and close any separate photo windows before updating.

## Playback

- Music and video share one playback window. Open or drop more songs and videos to add them to the playlist and start the first new item. **Open → Add files to queue** appends without interrupting active playback.
- **Cancel** stops a slow open without clearing the playlist. A failure stays visible and offers **Retry**, **Locate File**, or **Skip** when there is another queued item.
- When you reopen a saved local video, song, or seekable on-demand stream, Coffee offers to resume from the saved position or start over without overwriting it. Coffee clears the bookmark when playback finishes.
- **Continue Watching** on the empty screen and in **Open** lists unfinished items and their progress. Select an item to resume directly, or open its options to start over, locate a moved file, or remove it from the list. History stays on this device and Coffee does not autoplay when launched without a file.
- Opening or dropping a photo creates a separate viewer without interrupting music or video.
- Open **Playback settings** (**P**) to adjust **Brightness** and **Contrast** for photos and video. Coffee remembers both values. Choose **Reset Picture** to return them to zero. These settings do not change the originals or photo exports.
- Click **Repeat**, just before the volume button, to cycle through **Off → Repeat one → Repeat playlist**. Repeat one stays on the current video or song. Repeat playlist goes back to the first item after the last one finishes.
- The **gear icon** opens playback settings, including HDR, decoder, and rendering. Use **−** and **+** around the current speed to step down or up from **1.0×**. The range is **−64×** (reverse) to **64×** (forward). Reverse is available for seekable media and uses software decoding for video. Some formats play more slowly in reverse, and embedded subtitles may not show.
- **Audio Tracks** and **Subtitles** have separate delay controls. Use **−** to bring the sound or captions forward and **+** to delay them, in **50 ms** steps. Click the delay value to reset it to zero. Delays apply only to the current file.
- Hover over the seek bar to see the timestamp and a thumbnail. For media with embedded chapters, the timeline marks chapter starts and the preview includes the chapter title. Press **J** or choose **Chapters** to jump directly. Hovering does not seek. Thumbnails use FFmpeg; seekable streams or unavailable frames show the timestamp without a thumbnail.
- With the player focused, use **Space** or **K** to play or pause, the **arrow keys** to seek or adjust volume, and **F** or **Enter** for fullscreen. Press **P** for playback settings. **Tab** and **Shift+Tab** focus controls, **↑/↓** choose menu items, and **Enter** activates the focused action. Compact windows keep the main controls visible and put extra actions under **More**. On macOS, **Command+O** opens files.
- Open a photo to browse nearby images with **Previous** and **Next**. Coffee reads ahead across five photos on each side and their Live clips, starting with the nearest photos in the direction you’re browsing. The RAM cache is bounded at 256 MiB (128 MiB per file); uncached files still open normally.
- Choose **Open → Open Folder as Gallery** to browse a folder without interrupting other playback. Click a thumbnail, scroll over the filmstrip above the navigation bar, or drag the strip’s top grip to resize it. Coffee reads ahead up to three photos on either side, within the same bounded RAM cache. The main view only shows the player’s normal render of the photo, not a temporary preview.
- Right-click a local photo and choose **Open With** to send the original file to an editor you select. On Linux, the app chooser comes from the desktop portal.
- The **Live** button sits on the photo’s top-left corner. It plays an iPhone Live Photo’s same-named `.MOV` or the video embedded in an Android Motion Photo without leaving the photo view or gallery. Click **Stop** to return to the still early. The clip doesn’t stay in the playlist.
- In Photo mode, open **Slideshow** to choose **Fade**, **Slide**, or **None** and set **Time per photo** (1, 2, 3, 5, 10, 15, 30, or 60 seconds). Coffee remembers both settings; the defaults are Fade and 5 seconds. Add music if you like, then choose **Play** to loop through the folder in fullscreen. Move the mouse to show the controls, or press **Esc** to stop.
- Scroll over a photo to zoom around the pointer. Drag with the hand cursor to pan; in the editor, turn off the crop or pencil tool first. **Fit**, **Fill**, and **100%** reset wheel zoom in the viewer. The selected preset carries over to the next photo.
- Press **Ctrl+C** (**Command+C** on macOS) to copy the photo or its edited version. In **Edit**, crop, draw with the pencil, rotate, or flip. **Save copy** writes `name-edited.ext` beside the original without asking where to save. Coffee uses a new numbered name if a copy already exists, or PNG if the source format can’t be exported. **Discard** and its confirmation are next to **Save copy** in the top bar. Editing or copying an animated image captures the current frame.
- Right-click a local **H.264 or H.265 video** in **MP4, MOV, or MKV**, choose **Crop Video**, and adjust the box on the paused frame. **Save crop** writes a new file in the original container. Coffee changes the crop headers and copies the encoded video and other tracks without re-encoding. The box snaps to the codec’s pixel grid. The hidden edges are still encoded in the file, so this cannot redact video. Coffee requires a single video track, square pixels, and FFmpeg with `ffprobe`; it refuses files it can’t crop this way.
- **Open Streams** accepts HTTP(S), HLS, DASH, RTSP and RTSPS feeds, and raw RTP or UDP. Paste with **Ctrl+V** (or **Command+V** where supported), or click a URL under **Recently streamed**, then choose **Open stream**. Changing the HLS bitrate cap reloads the stream and returns to the same position for seekable on-demand playback.
- The **Subtitles** panel has an **LTR | RTL** switch for text captions. Select the active direction again to return to the track’s default rendering. Forced direction uses plain text with the same subtitle font, size, and outline; it does not alter image-based subtitles. Use **Font** to search installed system fonts and choose one for text subtitles, or select **System default** to reset. Coffee remembers your choice. The **Encoding** dropdown can reload an external text track with UTF-8, Windows-1256 (Arabic), or another common encoding. Subtitles move above the playback bar when it appears.
- **Playlist → Load** imports `.m3u`, `.m3u8`, `.xspf`, `.pls`, `.asx`, `.wpl`, `.smil`, Winamp `.b4s`, QuickTime `.qtl`, and iTunes Music Library XML, plus native `.coffee.json` and older `.kahve.json` playlists. iTunes imports the library's track locations, not its named playlists. Relative paths resolve against the playlist's location. Playlists refer to paths and URLs; they don't copy media.
- Double-click a photo or video to toggle fullscreen. Double-click open space on either control bar to maximize or restore. Right-click for playback actions and the current item's containing folder or playlist entry.
- The player and stream dialog are always dark. On KDE Plasma 6, Coffee adds a dark window-frame rule scoped to `coffee`. Other Linux compositors may control their own decorations. Coffee requests a dark frame on Windows and macOS.

## Smooth Playback

Open **Playback settings → Smooth Playback** for any supported local video. Coffee also suggests it in the upper-right corner when a video keeps dropping frames or falling behind. Click **Start** in the panel to pause the original and make a reusable H.264 video track at up to 1080p, keeping the frame rate and converting HDR to SDR. The panel shows progress and an ETA; you can close the panel without stopping the job or click **Cancel** to discard the partial copy. Switching to another item also cancels preparation.

By default the prepared MP4 is saved beside its source: `Holiday.mov` becomes `Holiday-coffee.mp4`. Coffee adds a number if necessary to avoid overwriting an existing file. Choose **Use cache** instead for a read-only drive or to keep the prepared copy in Coffee’s user cache. If a prepared copy from Coffee 1.1 or earlier is still in the old cache, **Save copy** saves it beside the original without re-encoding it.

Select **Play prepared** to use the saved video track, or **Use original** to switch back. The MP4 itself is video-only; during playback Coffee keeps the original audio, subtitles, and playlist entry. On Linux, Coffee tries Vulkan processing and VA-API encoding when supported, and falls back to CPU conversion if needed. Coffee reuses a prepared MP4 that matches the current original.

## Supported media

Coffee uses the demuxers and decoders in its installed libmpv/FFmpeg build. The lists below cover Coffee’s media filters and commonly supported codecs. Use **All files** for other extensions. Container support does not guarantee support for every codec or profile inside it; hardware decoding also depends on the GPU and driver. See FFmpeg’s [full format and codec reference](https://ffmpeg.org/general.html#Supported-File-Formats_002c-Codecs-or-Features) for the broader list.

### Video

| Format / container | Extensions |
| --- | --- |
| MPEG-4 / QuickTime | `.mp4`, `.m4v`, `.mov`, `.qt`, `.3gp`, `.3g2` |
| Matroska / WebM / Ogg | `.mkv`, `.webm`, `.ogv` |
| Audio Video Interleave | `.avi` |
| MPEG video and program streams / DVD | `.mpeg`, `.mpg`, `.m1v`, `.m2v`, `.vob` |
| MPEG transport streams / AVCHD | `.ts`, `.m2t`, `.m2ts`, `.mts` |
| Windows Media / ASF and Flash Video | `.wmv`, `.asf`, `.flv`, `.f4v` |
| Broadcast and legacy formats | `.mxf`, `.dv`, `.rm`, `.rmvb`, `.nut`, `.gxf`, `.lxf`, `.nsv`, `.viv`, `.evo` |
| Elementary streams and test formats | `.h264`, `.264`, `.h265`, `.265`, `.hevc`, `.h266`, `.vvc`, `.obu`, `.ivf`, `.y4m`, `.apv`, `.drc` |
| Older animation and game video | `.mj2`, `.mjp2`, `.fli`, `.flc`, `.bik`, `.smk`, `.roq`, `.mve`, `.thp`, and other supported variants |

**Video codecs:** H.264/AVC, H.265/HEVC, AV1, VP9, VP8, VP6, MPEG-1 Video, MPEG-2 Video, MPEG-4 Part 2 (including DivX/Xvid), H.261, H.263, Theora, VC-1, WMV7/8/9, Sorenson, RealVideo, Motion JPEG, DV, Apple ProRes, DNxHD/DNxHR, FFV1, CineForm, HuffYUV, UT Video, Hap, and raw/uncompressed video.

Coffee’s package tests decode **H.266/VVC** and, where libmpv uses FFmpeg 8.1 or newer, **Apple ProRes RAW**. Ubuntu 26.04’s stock FFmpeg supports VVC but not ProRes RAW. Raw elementary streams may not carry reliable timestamps. **Blackmagic RAW** (`.braw`) is not supported by the stock runtime; use Blackmagic RAW Player or export a proxy from DaVinci Resolve.

The package tests also decode **Dolby Vision** profiles 5 and 8.1 in MP4 and check that the decoded frames retain PQ. Output depends on libmpv, the renderer and display. **Advanced Professional Video** (`.apv`) uses FFmpeg’s APV decoder where available.

**Streams:** HLS (`.m3u8`), MPEG-DASH (`.mpd`), and direct HTTP(S) media; RTSP/RTSPS camera URLs; and raw `rtp://` or `udp://` unicast and multicast. Examples: `rtsp://camera.local/live` and `udp://239.10.10.10:1234`. VLC-style `udp://@239.10.10.10:1234` also works. Use **Open Files** for a local `.sdp` session description when the RTP payload needs codec or channel details.

**Open Stream** also accepts RTMP/RTMPS, SRT, and RIST when the runtime provides those protocols. Older JPEG 2000-based RED `.r3d` clips can play; newer REDCODE variants are not guaranteed.

### Photos

- **JPEG** `.jpg`, `.jpeg`, `.jfif`, `.jpe`; **PNG/APNG** `.png`, `.apng`; **GIF** `.gif`; **WebP** `.webp` (lossy, lossless, transparency, and animation).
- **AVIF** `.avif`; **HEIC/HEIF** `.heic`, `.heif`, `.heics`, `.heifs`; **JPEG XL** `.jxl` (still and animated); **JPEG XR** `.jxr`, `.wdp`, `.hdp`; **JPEG 2000** `.jp2`, `.j2k`, `.j2c`; **QOI** `.qoi`.
- **TIFF**, **BMP/DIB**, **ICO/CUR**, **Targa**, **DDS**, **Radiance HDR**, **OpenEXR**, and **Netpbm**. The picker and photo controls also recognize **JPEG-LS**, **PCX**, **IFF ILBM**, **SGI**, **Sun Raster**, **X11 bitmaps**, **FITS**, **DPX**, and **PFM** where the runtime can decode them.
- **Farbfeld** `.ff` and static **SVG/SVGZ**. Coffee opens the saved composite in `.psd`, `.ora` and `.kra`, and the embedded thumbnail in `.procreate`. Projects aren’t opened as layers, and files without a usable preview may not open.
- **Camera RAW**: Coffee sends Canon `.crw`, Nikon `.nrw`, Sony `.srf`/`.sr2`, Samsung `.srw`, Leica `.rwl`, Hasselblad `.3fr`/`.fff`, Phase One `.iiq`/`.cap`, Pentax `.ptx`, Mamiya `.mef`, Kodak `.dcr`/`.kdc`/`.k25`/`.k26`, Minolta `.mrw`, Epson `.erf`, and Casio `.bay` to LibRaw, in addition to `.dng`, `.arw`, `.cr2`, `.cr3`, `.nef`, `.raf`, `.rw2`, `.orf` and `.pef`. Press **I** to check whether you’re viewing the full sensor decode or an embedded preview. Specific cameras and compressions depend on LibRaw 0.21 or later. On Linux, install your distribution’s `libraw` runtime if it is missing. GoPro `.gpr` requires a separate decoder and is not supported.

Coffee renders local SVG and SVGZ without an external decoder. Animations, scripts, and externally linked assets are not loaded.

Full-resolution tiled HEIC/HEIF (common on iPhones) uses libheif with an HEVC decoder. The Debian package recommends `libheif-plugin-libde265`; Fedora users may need `libheif-freeworld` from RPM Fusion. Local animated WebP works on older FFmpeg builds too. Experimental WebP v2 is not supported.

Coffee reconstructs HDR highlights from local **Ultra HDR JPEGs** and **ISO 21496-1 `tmap` HEIC/HEIF** stills with a supported SDR base. It sends a PQ image to mpv for HDR output or SDR tone mapping. Other gain-map variants, including older Apple proprietary gain maps, may display the SDR base. The photo editor and clipboard do not preserve RAW data or HDR gain maps.

Android **Motion Photos** are read from the original local file. Coffee supports Pixel’s JPEG directory and legacy video offset, Samsung’s JPEG motion trailer, and the `mpvd` video box in HEIC/AVIF. Apple Live Photos use the still and its matching `.MOV` sidecar. Coffee leaves both the photo and the clip unchanged.

Local JPEG XL doesn’t require FFmpeg’s optional decoder. The built-in JPEG XR decoder covers common RGB and grayscale files and floating-point scRGB images; it does not support JPEG XR transparency or CMYK.

### Music

| Format / codec | Extensions |
| --- | --- |
| MPEG audio layers I, II and III | `.mp1`, `.mp2`, `.mp3` |
| AAC (including AAC-LC / HE-AAC) | `.aac`, `.adts`, `.m4a`, `.m4b` |
| Apple Lossless | `.alac`, `.m4a`, `.m4b`, `.caf` |
| Lossless audio (FLAC, Monkey’s Audio, WavPack, True Audio) | `.flac`, `.ape`, `.wv`, `.tta` |
| PCM and other audio in WAV, AIFF, CAF and AU | `.wav`, `.wave`, `.aif`, `.aiff`, `.aifc`, `.caf`, `.au` |
| Vorbis and Opus | `.ogg`, `.oga`, `.opus` (also `.webm`, `.mka`) |
| Speex, Musepack and TAK | `.spx`, `.mpc`, `.tak` |
| Direct Stream Digital (DSD) | `.dsf`, `.dff` (decoded for normal audio output) |
| Tracker modules | `.mod`, `.xm`, `.s3m`, `.it` (local files) |
| Windows Media Audio | `.wma`, `.asf` |
| Dolby Digital / Digital Plus, DTS, and AMR | `.ac3`, `.eac3`, `.dts`, `.amr` |
| Matroska Audio | `.mka` |
| Standard MIDI (formats 0 and 1), RIFF MIDI, Doom DMX MUS | `.mid`, `.midi`, `.rmi`, `.mus` |
| Commodore 64 PSID and RSID (requires `sidplayfp`) | `.sid` |
| Other formats exposed by the runtime | Wave64 `.w64`, BWF `.bwf`, VOC `.voc`, Shorten `.shn`, WebM audio `.weba`, TrueHD `.thd`, and more |

Coffee renders local MIDI files using a built-in, synthesized General MIDI sound bank. Set `COFFEE_SOUNDFONT` to an `.sf2` file to use different instruments. MIDI uses the regular queue and seek controls; rendering is limited to 30 minutes per file. The built-in bank uses original waveforms generated by `tools/make-midi-soundfont.py`.

For SID, install `sidplayfp` separately and make it available on `PATH`, or set `COFFEE_SIDPLAYFP` to its executable. Coffee renders the default subtune to a seekable audio file. The default render is two minutes; `COFFEE_SID_SECONDS` accepts 1–600 seconds. Some RSID tunes also need system ROMs configured in the emulator.

### Captions, discs, and network inputs

- **Subtitles → Add a Subtitle File** accepts TTML/DFXP, binary EBU STL, and USF sidecars. Coffee preserves cue times and text, not author styling or positioning. Existing text-based Spruce STL files still use libmpv. For local Ogg Kate text captions, including tracks embedded in Ogg video, install libkate’s `katedec` separately. Coffee does not convert Kate graphics.
- ARIB captions require a libmpv runtime whose FFmpeg includes an ARIB caption decoder. Profile A text was verified with `libaribb24`; a stock runtime without that decoder can recognize the track but cannot render it. SCTE-27 is not supported.
- **Open → Open a Disc** uses the default drive. For an unencrypted disc folder or image, use **Open a Stream**, for example `dvd://menu/home/me/DVD.iso` or `bd://menu/home/me/Bluray`. Menus require libmpv 0.42 or newer built with disc navigation. Use the arrow keys and Enter in a disc menu, **Shift+D** to open it, or **Shift+B** for a Blu-ray popup. BD-J menus also require Java and the libbluray BD-J component.
- Audio CDs use the installed libmpv CDDA backend. Video CD and SVCD playback needs GNU VCDImager’s `vcdxrip`. For a BIN image, enter `vcd://1/home/me/disc.bin`; change `1` to play a different video sequence. Coffee extracts one sequence before playback and does not emulate Video CD menus.
- **Open a Stream** also accepts FTP, MMS (`mmsh://` or `mmst://` when the transport is known), SMB, NFS, and SFTP file addresses where supported. On Linux, Coffee can use the separately installed `libsmbclient.so.0` for guest SMB2/3 and `libnfs.so.14` for NFS. Windows can open ordinary SMB URLs via the system share client. SFTP host verification currently uses Linux `libssh.so.4`, a trusted `known_hosts` entry, and key-based authentication. Passwords in these URLs are not accepted.
- **Open → Browse Network Media** discovers UPnP/DLNA MediaServers on the local IPv4 network. Browse their folders and play HTTP(S) media served by the discovered device. Coffee does not act as a DLNA renderer for casting from other devices.
- Capture and tuner availability depends on libmpv/FFmpeg, OS permissions, and hardware. Examples: `av://v4l2:/dev/video0` or `av://alsa:default` on Linux, `av://avfoundation:0:none` on macOS, `av://dshow:video=Camera Name` on Windows. On Linux, `dvb://Channel Name` uses libmpv’s DVB tuner. Set `COFFEE_DVB_CHANNELS` to your channel list.

Many of the same audio codecs also play as tracks inside video containers, including AAC, AC-3, E-AC-3, DTS, TrueHD, FLAC, Opus, Vorbis, and PCM. Audio passthrough and multi-channel output depend on the audio hardware and system configuration.

Extra tracker formats such as `.mtm`, `.stm`, `.669`, `.med`, `.mo3` and `.umx` use FFmpeg’s libopenmpt demuxer where available. Open a `.cue` sheet with the referenced audio files beside it. **Load Playlist** imports ASX, WPL, RAM and SMIL media references in order, but doesn’t reproduce SMIL timing or parallel playback.

## HDR and hardware decoding

Coffee uses libmpv’s `gpu-next` renderer. On Wayland it tries Vulkan first. The controls use a fixed SDR palette; on an SDR display, Coffee no longer asks the compositor to tone-map the entire window when you select **Prefer native HDR**. **Playback** also contains **Off (SDR only)**, **Automatic HDR**, **Custom Mapping**, **Video decoder**, and **Rendering quality**.

For PQ/HDR10 or HLG played to a supported SDR target, Coffee uses the default SDR Reference White Tone Mapping Operator (RWTMO) from the [Skia revision pinned by Chrome 158](https://skia.googlesource.com/skia/+/3279352fdf1fbbd01a6dd024a52d3f178a6d5f07/src/codec/SkHdrAgtm.cpp). It prefers positive MaxCLL, then mastering-display maximum luminance, then 1,000 nits. It uses the video output's frame metadata, which mpv merges with stream metadata, and excludes renderer peak detection and MaxFALL. A PQ peak reported as exactly 10,000 nits with no corroborating metadata is indistinguishable from mpv's inferred nominal peak and is treated as unspecified.

The existing decoder and renderer handle sample range and the Y′CbCr matrix. In `gpu-next`, a cached 64³ conversion LUT takes the resulting nonlinear RGB and replaces libplacebo's source-to-target color map. It linearizes, applies one gain to all three channels in BT.2020, and converts to the reported SDR target gamut and transfer function. It does not read back frames, transcode the video, or use a separate video overlay. The options and LUT are updated after the renderer reports a change; mpv's normal mapping can be visible briefly while a new LUT is prepared.

Open **Custom Mapping** to override source peak, HDR reference white, and highlight compression. **Chrome default (RWTMO)** switches back without losing the manual values; **Reset to Chrome defaults** clears them. These controls do not affect SDR videos, HDR passthrough, or Smooth Playback's file generation. Dolby Vision, custom SMPTE ST 2094-50/AGTM curves, and targets with unknown or unhandled color profiles are outside this path.

On Linux with libmpv 0.41, the [render test](tests/hdr-tone-mapping.py) checks the PQ ramp and saturated swatches, HLG, metadata fallback, the manual controls, and SDR and PQ-output bypasses. Against GPU-composited Chrome 158.0.8127.88, the seven neutral PQ samples matched within two 8-bit sRGB codes per channel. The seven saturated swatches matched the scalar RWTMO reference within two codes on this setup, but differed from Chrome by up to 19 codes in one channel. Coffee does not reproduce Chrome's full color pipeline pixel for pixel.

**Video info** shows the actual decoder, display target, and dropped frames. Choosing a GPU cannot accelerate a codec that it does not support. The default rendering mode switches to lighter scaling and disables renderer peak detection for 4K at 50 fps or above. HDR presentation still depends on the GPU, driver, and display.

## Performance

In the Linux benchmark for the performance changes shipping in Coffee 1.20, 1080p H.264 startup fell from **2.24 s to 0.92 s** (59% less time), opening a 1,000-item playlist from **838 ms to 30 ms**, and rotating a 12 MP photo from **143 ms to 66 ms**. The [full benchmark](docs/performance.md) lists the exact test builds, the large-photo follow-up, and cases that stayed flat or got slower.

## Artwork and license

Coffee’s own source is licensed under [MIT](LICENSE). The bundled [Lucide](assets/LUCIDE-LICENSE) assets are converted to SDR vector paths at build time. `tools/sync-icons.mjs` refreshes them with `lucide` 1.80 installed; `tools/sync-logo.sh` uses ImageMagick to generate the app icons from `assets/coffee.png`. Neither is needed to build or run from bundled assets. The Windows downloads include third-party libraries under their own licenses; see [Windows runtime notices](packaging/WINDOWS-RUNTIME.txt).
