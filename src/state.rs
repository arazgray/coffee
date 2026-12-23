use crate::engine::Engine;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hdr {
    Off,
    #[default]
    Auto,
    Prefer,
}

impl Hdr {
    pub fn apply(self, mpv: &Engine) -> Result<(), String> {
        let (hint, mode, transfer, primaries) = match self {
            Self::Off => ("no", "target", "srgb", "bt.709"),
            Self::Auto => ("auto", "target", "auto", "auto"),
            // Request HDR in the display's preferred color space, not the
            // source's. Sending a PQ surface to an SDR Wayland compositor
            // makes it tone-map the entire window, including Coffee's HUD.
            Self::Prefer => ("yes", "target", "auto", "auto"),
        };
        mpv.set("target-trc", transfer)?;
        mpv.set("target-prim", primaries)?;
        mpv.set("target-colorspace-hint-mode", mode)?;
        mpv.set("target-colorspace-hint", hint)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Empty,
    Video,
    Music,
    Image,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoZoom {
    #[default]
    Fit,
    Fill,
    Actual,
}

impl PhotoZoom {
    pub fn options(self) -> [(&'static str, &'static str); 2] {
        [
            ("panscan", if self == Self::Fill { "1" } else { "0" }),
            (
                "video-unscaled",
                if self == Self::Actual { "yes" } else { "no" },
            ),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Decrease,
    Increase,
}

impl Step {
    pub fn next_speed(self, speed: f64, seekable: bool) -> Option<f64> {
        // Quarter steps around normal speed, then larger steps so the
        // extremes are reachable without hundreds of clicks.
        const STOPS: &[f64] = &[
            0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 3.5, 4.0, 5.0, 6.0, 7.0, 8.0,
            12.0, 16.0, 24.0, 32.0, 48.0, 64.0,
        ];
        let speed = if speed.is_finite() { speed } else { 1.0 };
        let mut choices = STOPS
            .iter()
            .filter(|_| seekable)
            .rev()
            .map(|&rate| -rate)
            .chain(STOPS.iter().copied());
        match self {
            Self::Increase => choices.find(|&rate| rate > speed + 0.0001),
            Self::Decrease => choices.rfind(|&rate| rate < speed - 0.0001),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelayTrack {
    Audio,
    Subtitle,
}

impl DelayTrack {
    pub fn label(self) -> &'static str {
        match self {
            Self::Audio => "Audio delay",
            Self::Subtitle => "Subtitle delay",
        }
    }

    pub fn property(self) -> &'static str {
        match self {
            Self::Audio => "audio-delay",
            Self::Subtitle => "sub-delay",
        }
    }

    pub fn current(self, mpv: &Engine) -> SyncDelay {
        let seconds = mpv.get(self.property()).as_f64().unwrap_or_default();
        SyncDelay((seconds * 1000.0).round() as i32)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncDelay(i32);

impl SyncDelay {
    pub fn advance(self, step: Step) -> Option<Self> {
        let delta = match step {
            Step::Decrease => -50,
            Step::Increase => 50,
        };
        const LIMIT_MS: i32 = 30_000;
        let next = self.0.saturating_add(delta).clamp(-LIMIT_MS, LIMIT_MS);
        (next != self.0).then_some(Self(next))
    }

    pub fn seconds(self) -> f64 {
        f64::from(self.0) / 1000.0
    }

    pub fn label(self) -> String {
        match self.0.cmp(&0) {
            std::cmp::Ordering::Less => format!("−{} ms", self.0.unsigned_abs()),
            std::cmp::Ordering::Equal => "0 ms".into(),
            std::cmp::Ordering::Greater => format!("+{} ms", self.0),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderMode {
    #[default]
    Auto,
    Quality,
    Fast,
}

fn high_rate_4k(width: Option<i64>, height: Option<i64>, fps: Option<f64>) -> bool {
    (width.is_some_and(|w| w >= 3840) || height.is_some_and(|h| h >= 2160))
        && fps.is_some_and(|fps| fps >= 49.0)
}

impl RenderMode {
    pub fn fast(self, high_rate_4k: bool) -> bool {
        match self {
            Self::Auto => high_rate_4k,
            Self::Quality => false,
            Self::Fast => true,
        }
    }

    pub fn apply(fast: bool, mpv: &Engine) -> Result<(), String> {
        // Leave the output color space, HDR hint, and dithering alone.
        for (key, lighter, quality) in [
            ("scale", "bilinear", "lanczos"),
            ("dscale", "bilinear", "hermite"),
            ("correct-downscaling", "no", "yes"),
            ("linear-downscaling", "no", "yes"),
            ("sigmoid-upscaling", "no", "yes"),
            ("hdr-compute-peak", "no", "auto"),
            ("allow-delayed-peak-detect", "yes", "no"),
        ] {
            mpv.set(key, if fast { lighter } else { quality })?;
        }
        Ok(())
    }
}

pub const RAW_EXTENSIONS: &str = "arw dng cr2 cr3 crw nef nrw raf rw2 orf pef ptx srf sr2 srw rwl 3fr fff iiq cap mef dcr kdc k25 k26 mrw erf bay";
pub const PHOTO_EXTENSIONS: &str = "jpg jpeg jfif jif jpe png apng webp gif avif bmp dib tif tiff tff psd svg svgz jxl jxr wdp hdp heic heif heics heifs qoi ico cur jp2 j2k j2c jpf jpx jls tga vda icb vst dds hdr exr pbm pgm ppm pnm pam pcx ilbm lbm ras sgi rgb rgba bw xbm xpm xwd pict pct fits fit fts dpx pfm ff ora kra procreate";

pub fn image_path(path: &str) -> bool {
    let url = if is_stream(path) {
        url::Url::parse(path).ok()
    } else {
        None
    };
    Path::new(url.as_ref().map_or(path, |url| url.path()))
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            PHOTO_EXTENSIONS
                .split_whitespace()
                .any(|ext| ext.eq_ignore_ascii_case(s))
                || (url.is_none() && crate::raw_source::extension(s))
        })
}

pub fn is_stream(path: &str) -> bool {
    crate::library::stream_scheme(path).is_some()
}

pub fn display_name(path: &str) -> String {
    if is_stream(path) {
        if let Ok(url) = url::Url::parse(path) {
            return url
                .path_segments()
                .and_then(|mut items| items.next_back())
                .filter(|s| !s.is_empty())
                .or_else(|| url.host_str())
                .unwrap_or(path)
                .to_owned();
        }
    }
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
        .to_owned()
}

#[derive(Debug)]
pub struct Track {
    pub kind: String,
    pub id: i64,
    pub title: String,
    pub selected: bool,
    pub cover: bool,
}

pub struct Chapter {
    pub seconds: f64,
    pub title: String,
}

impl Chapter {
    pub fn read(mpv: &Engine) -> Vec<Self> {
        let value = mpv.get("chapter-list");
        let mut chapters: Vec<Self> = value
            .as_array()
            .into_iter()
            .flatten()
            .take(2048)
            .enumerate()
            .filter_map(|(index, entry)| {
                let seconds = entry["time"]
                    .as_f64()
                    .filter(|time| time.is_finite() && *time >= 0.0)?;
                let title = entry["title"]
                    .as_str()
                    .filter(|title| !title.trim().is_empty())
                    .map_or_else(|| format!("Chapter {}", index + 1), str::to_owned);
                Some(Self { seconds, title })
            })
            .collect();
        chapters.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
        chapters
    }
}

#[derive(Default)]
pub struct Media {
    pub path: String,
    pub title: String,
    pub kind: Kind,
    pub cover: bool,
    pub track: String,
    pub artist: String,
    pub album: String,
    pub infos: Vec<(String, String)>,
    pub tracks: Vec<Track>,
    pub playlist: Vec<String>,
    pub index: Option<usize>,
    pub source_range: String,
    pub output_range: String,
    pub tone_signal: Option<crate::tone_mapping::Signal>,
    pub decoder: String,
    pub software_av1: bool,
    pub high_rate_4k: bool,
    pub hls: bool,
    pub video_crop: bool,
}

fn string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn label(value: String) -> String {
    if value.is_empty() {
        "Not reported".into()
    } else {
        value
    }
}

fn range(gamma: &Value) -> String {
    match gamma.as_str().unwrap_or_default() {
        "pq" | "st2084" | "smpte2084" => "HDR (PQ)".into(),
        "hlg" | "arib-std-b67" => "HDR (HLG)".into(),
        "" | "auto" | "unknown" => "Not reported".into(),
        _ => "SDR".into(),
    }
}

impl Media {
    pub fn containing_folder(&self) -> Option<PathBuf> {
        let path = PathBuf::from(crate::library::normalize(&self.path)?);
        path.is_absolute()
            .then(|| path.parent().map(Path::to_owned))
            .flatten()
    }

    pub fn read(mpv: &Engine) -> Self {
        let mut media = Self::read_metadata(mpv);
        media.read_queue(mpv);
        media
    }

    pub fn read_metadata(mpv: &Engine) -> Self {
        let path = string(&mpv.get("path"));
        if path.is_empty() {
            return Self::default();
        }
        let format = string(&mpv.get("file-format"));
        let hls = is_stream(&path)
            && (format.contains("hls")
                || url::Url::parse(&path)
                    .is_ok_and(|url| url.path().to_ascii_lowercase().ends_with(".m3u8")));
        let source = mpv.get("video-params");
        let target = mpv.get("video-target-params");
        let raw_tracks = mpv.get("track-list");
        let tracks: Vec<_> = raw_tracks
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let kind = item["type"].as_str()?;
                let id = item["id"].as_i64()?;
                let mut text = [
                    item["title"].as_str(),
                    item["lang"].as_str(),
                    item["codec"].as_str(),
                ]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                if text.is_empty() {
                    text = format!("Track {id}");
                }
                Some(Track {
                    kind: kind.to_owned(),
                    id,
                    title: text,
                    selected: item["selected"].as_bool().unwrap_or(false),
                    cover: item["albumart"].as_bool().unwrap_or(false),
                })
            })
            .collect();
        let cover = tracks.iter().any(|item| item.cover);
        let title = display_name(&path);
        let fallback_track = Path::new(&title)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&title);
        let kind = if image_path(&path) {
            Kind::Image
        } else if tracks.iter().any(|item| item.kind == "audio")
            && !tracks
                .iter()
                .any(|item| item.kind == "video" && !item.cover)
        {
            Kind::Music
        } else {
            Kind::Video
        };
        let meta = mpv.get("metadata");
        let tag = |key: &str| {
            meta.as_object().and_then(|m| {
                m.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .and_then(|(_, v)| v.as_str().filter(|s| !s.is_empty()))
            })
        };
        let track = tag("title").unwrap_or(fallback_track).to_owned();
        let artist = tag("artist")
            .or_else(|| tag("album_artist"))
            .unwrap_or("Unknown artist")
            .to_owned();
        let album = tag("album").unwrap_or("Unknown album").to_owned();
        let video = raw_tracks
            .as_array()
            .and_then(|tracks| {
                tracks.iter().find(|track| {
                    track["type"].as_str() == Some("video")
                        && track["selected"].as_bool() == Some(true)
                })
            })
            .unwrap_or(&Value::Null);
        let width = source["crop-w"]
            .as_i64()
            .or_else(|| source["w"].as_i64())
            .or_else(|| video["demux-w"].as_i64());
        let height = source["crop-h"]
            .as_i64()
            .or_else(|| source["h"].as_i64())
            .or_else(|| video["demux-h"].as_i64());
        let resolution = match (width, height) {
            (Some(w), Some(h)) => format!("{w} × {h}"),
            _ => "Not reported".into(),
        };
        let video_crop = kind == Kind::Video
            && video["codec"]
                .as_str()
                .is_some_and(|codec| crate::video_crop::available(&path, codec));
        let fps = mpv
            .get("container-fps")
            .as_f64()
            .filter(|n| *n > 0.0)
            .or_else(|| video["demux-fps"].as_f64().filter(|n| *n > 0.0))
            .or_else(|| mpv.get("estimated-vf-fps").as_f64().filter(|n| *n > 0.0));
        let high_rate_4k = kind == Kind::Video && high_rate_4k(width, height, fps);
        let fps = fps.map_or_else(|| "Not reported".into(), |n| format!("{n:.2} fps"));
        let source_range = range(&source["gamma"]);
        let output_range = range(&target["gamma"]);
        let tone_signal = (kind == Kind::Video)
            .then(|| crate::tone_mapping::Signal::read(mpv, video, &target))
            .flatten();
        let hwdec = string(&mpv.get("hwdec-current"));
        let software_av1 = hwdec == "no" && video["codec"].as_str() == Some("av1");
        let decoder = match hwdec.as_str() {
            "" => "Not reported".into(),
            "no" if video["decoder"]
                .as_str()
                .is_some_and(|s| s.contains("libdav1d")) =>
            {
                "Software (dav1d)".into()
            }
            "no" => "Software".into(),
            "vaapi" => "VA-API".into(),
            "vaapi-copy" => "VA-API (copy)".into(),
            "nvdec" => "NVDEC".into(),
            "nvdec-copy" => "NVDEC (copy)".into(),
            _ => hwdec,
        };
        let infos = match kind {
            Kind::Image => {
                let mut infos = vec![
                    ("Format".into(), label(format)),
                    ("Resolution".into(), resolution),
                ];
                if let Some(mode) = mpv.raw_mode() {
                    infos.push(("RAW rendering".into(), mode.into()));
                }
                if source_range.starts_with("HDR") {
                    infos.push(("Source range".into(), source_range.clone()));
                }
                infos
            }
            Kind::Music => vec![
                ("Format".into(), label(format)),
                (
                    "Audio codec".into(),
                    label(string(&mpv.get("audio-codec-name"))),
                ),
                (
                    "Duration".into(),
                    time(mpv.get("duration").as_f64().unwrap_or(0.0)),
                ),
                ("Artist".into(), artist.clone()),
                ("Album".into(), album.clone()),
            ],
            _ => vec![
                ("Format".into(), label(format)),
                ("Video codec".into(), label(string(&video["codec-desc"]))),
                (
                    "Audio codec".into(),
                    label(string(&mpv.get("audio-codec-name"))),
                ),
                ("Frame rate".into(), fps),
                ("Resolution".into(), resolution),
                ("Source range".into(), source_range.clone()),
                ("Display output".into(), output_range.clone()),
                ("Decoder".into(), decoder.clone()),
                (
                    "Dropped frames".into(),
                    mpv.get("frame-drop-count")
                        .as_i64()
                        .map_or_else(|| "Not reported".into(), |n| n.to_string()),
                ),
                (
                    "Duration".into(),
                    time(mpv.get("duration").as_f64().unwrap_or(0.0)),
                ),
            ],
        };
        Self {
            path,
            title,
            kind,
            cover,
            track,
            artist,
            album,
            infos,
            tracks,
            source_range,
            output_range,
            tone_signal,
            decoder,
            software_av1,
            high_rate_4k,
            hls,
            video_crop,
            ..Self::default()
        }
    }

    pub fn read_queue(&mut self, mpv: &Engine) {
        self.playlist = mpv
            .get("playlist")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["filename"].as_str().map(str::to_owned))
            .collect();
        self.index = mpv
            .get("playlist-pos")
            .as_i64()
            .and_then(|i| usize::try_from(i).ok());
    }
}

pub fn time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "0:00".into();
    }
    let seconds = seconds as u64;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_stepper_uses_quarter_steps_near_normal_and_is_bounded() {
        use Step::*;
        assert_eq!(Increase.next_speed(1.0, true), Some(1.25));
        assert_eq!(Increase.next_speed(1.25, true), Some(1.5));
        assert_eq!(Decrease.next_speed(1.0, true), Some(0.75));
        assert_eq!(Decrease.next_speed(0.25, true), Some(-0.25));
        assert_eq!(Increase.next_speed(-0.25, true), Some(0.25));
        assert_eq!(Decrease.next_speed(0.25, false), None);
        assert_eq!(Increase.next_speed(48.0, true), Some(64.0));
        assert_eq!(Decrease.next_speed(-48.0, true), Some(-64.0));
        assert_eq!(Increase.next_speed(64.0, true), None);
        assert_eq!(Decrease.next_speed(-64.0, true), None);
    }

    #[test]
    fn sync_delay_uses_signed_50_millisecond_steps_and_returns_to_zero() {
        let zero = SyncDelay::default();
        let earlier = zero.advance(Step::Decrease).unwrap();
        let later = zero.advance(Step::Increase).unwrap();
        assert_eq!(earlier.label(), "−50 ms");
        assert_eq!(later.label(), "+50 ms");
        assert_eq!(earlier.seconds(), -0.05);
        assert_eq!(later.seconds(), 0.05);
        assert_eq!(earlier.advance(Step::Increase), Some(zero));
        assert_eq!(later.advance(Step::Decrease), Some(zero));
        assert_eq!(SyncDelay(30_000).advance(Step::Increase), None);
        assert_eq!(SyncDelay(-30_000).advance(Step::Decrease), None);
    }

    #[test]
    fn rendering_profile_is_fast_by_default_only_for_high_rate_4k() {
        let rate = |w, h, f| high_rate_4k(Some(w), Some(h), Some(f));
        assert!(RenderMode::Auto.fast(rate(3840, 2160, 59.94)));
        assert!(RenderMode::Auto.fast(rate(4096, 1716, 50.)));
        assert!(!RenderMode::Auto.fast(rate(3840, 2160, 24.)));
        assert!(!RenderMode::Auto.fast(rate(1920, 1080, 60.)));
        assert!(!RenderMode::Auto.fast(high_rate_4k(Some(3840), Some(2160), None)));
        assert!(!RenderMode::Quality.fast(true));
        assert!(RenderMode::Fast.fast(false));
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepeatMode {
    #[default]
    Off,
    One,
    Playlist,
}

impl RepeatMode {
    pub fn read(mpv: &crate::engine::Engine) -> Self {
        Self::from_loops(&mpv.get("loop-file"), &mpv.get("loop-playlist"))
    }

    pub fn from_loops(file: &Value, playlist: &Value) -> Self {
        if file.as_str() == Some("inf") {
            Self::One
        } else if playlist.as_str() == Some("inf") {
            Self::Playlist
        } else {
            Self::Off
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::One,
            Self::One => Self::Playlist,
            Self::Playlist => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Repeat off",
            Self::One => "Repeat one",
            Self::Playlist => "Repeat playlist",
        }
    }

    pub fn apply(self, mpv: &crate::engine::Engine) -> Result<(), String> {
        // Disable the other type of loop before starting a new one.
        match self {
            Self::One => {
                mpv.set("loop-playlist", "no")?;
                mpv.set("loop-file", "inf")
            }
            _ => {
                mpv.set("loop-file", "no")?;
                mpv.set(
                    "loop-playlist",
                    if self == Self::Playlist { "inf" } else { "no" },
                )
            }
        }
    }

    pub fn adjacent(self, index: usize, total: usize, direction: i32) -> Option<usize> {
        if index >= total {
            return None;
        }
        index
            .checked_add_signed(direction as isize)
            .filter(|&next| next < total)
            .or_else(|| {
                (self == Self::Playlist && total > 1)
                    .then(|| if direction < 0 { total - 1 } else { 0 })
            })
    }
}
