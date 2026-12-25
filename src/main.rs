#![cfg_attr(windows, windows_subsystem = "windows")]

mod branding;
mod caption_source;
mod crop;
mod device_source;
mod engine;
mod extended_photo;
mod fonts;
mod gallery;
mod gpu;
mod hdr_photo;
mod heif_source;
mod history;
mod image_source;
mod kate;
mod launch;
mod library;
mod media_helper;
mod midi;
mod motion_photo;
mod photo_edit;
mod photo_transition;
mod photos;
mod picture;
mod platform;
mod preload;
mod prepare;
mod raw_source;
#[cfg(target_os = "linux")]
mod remote_share;
mod scale;
mod seek_preview;
#[cfg(target_os = "linux")]
mod sftp;
mod sid;
mod slideshow;
mod state;
mod subtitles;
mod tone_mapping;
mod tracker;
mod ui;
mod updates;
mod upnp;
mod video_cd;
mod video_crop;

use engine::{Engine, Event, PlaybackPosition, PointerEvent};
use gpu::{DecodeChoice, Devices};
use history::{History, Watch};
use launch::{Mode as OpenMode, Request as OpenRequest};
use photo_edit::{Edit, Editor};
use photo_transition::PhotoTransition;
use photos::{PanBounds, PhotoFolder};
use slideshow::Transition;
use state::{
    Chapter, DelayTrack, Hdr, Kind, Media, PhotoZoom, RenderMode, RepeatMode, Step, SyncDelay,
    display_name, image_path, is_stream,
};
#[cfg(target_os = "linux")]
use std::process::Command;
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use ui::{Action, Frame, Menu, View};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Files,
    Gallery,
    Add,
    SlideshowMusic,
    Subtitles,
    Save,
    SaveVideo,
    Load,
    Locate,
}

enum Input {
    #[cfg(target_os = "macos")]
    Launch(Vec<String>),
    #[cfg(target_os = "macos")]
    MacKey(String, bool),
    #[cfg(target_os = "macos")]
    Quit,
    Picked(Picker, Result<Vec<String>, String>),
    KateReady(u64, bool, Result<tempfile::NamedTempFile, String>),
    NetworkReady(u64, Result<Vec<upnp::Item>, String>),
    PhotoAppOpened(Result<(), String>),
    PhotoSaved(Option<i64>, Result<photo_edit::SavedCopy, String>),
    PhotoCopied(Option<arboard::Clipboard>, Result<(), String>),
    VideoCropReady(i64, Result<video_crop::Plan, String>),
    VideoCropSaved(i64, Result<PathBuf, String>),
    FontsLoaded(fonts::Catalog),
    UpdateChecked(Result<Option<updates::Update>, String>),
    UpdateProgress(u8),
    UpdatePrepared(Result<updates::Prepared, String>),
}

struct KateJob {
    id: u64,
    cancelled: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for KateJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
struct Timings {
    paused: bool,
    muted: bool,
    repeat: RepeatMode,
    fullscreen: bool,
    maximized: bool,
    border: bool,
    buffering: bool,
    eof: bool,
    duration: f64,
    position: f64,
    buffered: f64,
    volume: f64,
    speed: f64,
    reverse: bool,
    seekable: bool,
    resume_supported: bool,
    dimensions: (i32, i32),
    photo_origin: (i32, i32),
    backing_scale: f64,
    pan_bounds: PanBounds,
    mouse: Option<(i32, i32)>,
}

fn mouse_position(mpv: &Engine) -> Option<(i32, i32)> {
    let mouse = mpv.get("mouse-pos");
    if mouse["hover"].as_bool() != Some(true) {
        return None;
    }
    Some((mouse["x"].as_f64()? as i32, mouse["y"].as_f64()? as i32))
}

impl Timings {
    fn read(mpv: &Engine) -> Self {
        let properties = mpv.hud_properties();
        let get = |name| properties.get(name);
        let dimensions = get("osd-dimensions");
        let size = (
            dimensions["w"].as_i64().unwrap_or_default() as i32,
            dimensions["h"].as_i64().unwrap_or_default() as i32,
        );
        let seekable = get("seekable").as_bool() == Some(true);
        let duration = get("duration").as_f64().unwrap_or_default();
        Self {
            paused: get("pause").as_bool().unwrap_or(true),
            muted: get("mute").as_bool().unwrap_or(false),
            repeat: RepeatMode::from_loops(&get("loop-file"), &get("loop-playlist")),
            fullscreen: get("fullscreen").as_bool().unwrap_or(false),
            maximized: get("window-maximized").as_bool().unwrap_or(false),
            border: get("border").as_bool().unwrap_or(false),
            buffering: get("paused-for-cache").as_bool().unwrap_or(false),
            eof: get("eof-reached").as_bool() == Some(true),
            duration,
            position: get("time-pos").as_f64().unwrap_or_default(),
            buffered: get("demuxer-cache-duration").as_f64().unwrap_or_default(),
            volume: get("volume").as_f64().unwrap_or(100.0),
            speed: get("speed").as_f64().unwrap_or(1.0),
            reverse: get("play-direction").as_str() == Some("backward"),
            seekable,
            resume_supported: seekable
                && duration.is_finite()
                && duration > 0.0
                && get("partially-seekable").as_bool() != Some(true),
            dimensions: size,
            photo_origin: (
                dimensions["ml"].as_i64().unwrap_or_default() as i32,
                dimensions["mt"].as_i64().unwrap_or_default() as i32,
            ),
            // Cocoa reports the video surface and pointer in backing pixels.
            #[cfg(target_os = "macos")]
            backing_scale: get("display-hidpi-scale")
                .as_f64()
                .filter(|scale| scale.is_finite() && *scale > 0.0)
                .unwrap_or(1.0),
            #[cfg(not(target_os = "macos"))]
            backing_scale: 1.0,
            pan_bounds: PanBounds::from_margins(
                size,
                ["ml", "mr", "mt", "mb"].map(|k| dimensions[k].as_i64().unwrap_or_default()),
            ),
            mouse: mouse_position(mpv),
        }
    }
}

struct LivePreview {
    photo_id: i64,
    clip_id: i64,
}

const SLIDE_CONTROLS_TIMEOUT: Duration = Duration::from_secs(2);

struct Slideshow {
    // None while waiting for a new photo's first frame and transition.
    next: Option<Instant>,
    music: Option<Engine>,
    reveal_after: Instant,
    controls_until: Option<Instant>,
}

struct PhotoDrag {
    origin: (i32, i32),
    position: [f64; 2],
    bounds: PanBounds,
    moved: bool,
}

struct StreamInput {
    text: String,
    cursor: usize,
    all: bool,
    invalid: bool,
    recent: Vec<String>,
    history_offset: usize,
}

impl StreamInput {
    fn open(recent: &[String]) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            all: false,
            invalid: false,
            recent: recent.to_vec(),
            history_offset: 0,
        }
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8)
    }

    fn clear_selection(&mut self) -> bool {
        if !self.all {
            return false;
        }
        self.text.clear();
        self.cursor = 0;
        self.all = false;
        true
    }

    fn insert(&mut self, text: &str) {
        let input: String = text
            .chars()
            .filter(|c| !c.is_control())
            .take(4096)
            .collect();
        if input.is_empty() {
            return;
        }
        self.clear_selection();
        if self.text.len() + input.len() > 8192 {
            return;
        }
        self.text.insert_str(self.cursor, &input);
        self.cursor += input.len();
        self.invalid = false;
    }
}

#[derive(Default)]
struct QueueSnapshot {
    ids: Vec<i64>,
    current: Option<i64>,
}

struct Opening {
    id: i64,
    since: Instant,
}

#[derive(Clone, Copy)]
struct Restore {
    id: i64,
    position: Option<f64>,
    paused: bool,
    start_over: bool,
}

struct PlaybackFailure {
    id: i64,
    source: String,
    message: String,
    missing: bool,
    restore: Option<f64>,
}

struct Relink {
    source: String,
    queue_id: Option<i64>,
    resume: bool,
}

struct StreamProgress {
    id: i64,
    position: f64,
    duration: f64,
}

impl QueueSnapshot {
    fn read(mpv: &Engine) -> Self {
        let mut snapshot = Self::default();
        let value = mpv.get("playlist");
        for entry in value.as_array().into_iter().flatten() {
            let Some(id) = entry["id"].as_i64() else {
                continue;
            };
            snapshot.ids.push(id);
            if entry["current"].as_bool() == Some(true) {
                snapshot.current = Some(id);
            }
        }
        snapshot
    }

    fn appended_start(&self, new: &Self) -> Option<usize> {
        (new.ids.len() > self.ids.len() && new.ids.starts_with(&self.ids)).then_some(self.ids.len())
    }

    fn index(&self, id: i64) -> Option<usize> {
        self.ids.iter().position(|&item| item == id)
    }
}

const DROP_BATCH: Duration = Duration::from_millis(40);

const DOUBLE_CLICK: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClickArea {
    Video,
    TopBar,
    BottomBar,
}

struct PendingClick {
    area: ClickArea,
    point: (i32, i32),
    at: Instant,
}

impl PendingClick {
    fn matches(&self, area: ClickArea, point: (i32, i32), now: Instant) -> bool {
        self.area == area
            && now.duration_since(self.at) < DOUBLE_CLICK
            && self
                .point
                .0
                .abs_diff(point.0)
                .max(self.point.1.abs_diff(point.1))
                <= 8
    }
}

const CONTROLS_FADE: Duration = Duration::from_millis(200);

struct ControlsFade {
    from: f64,
    visible: bool,
    started: Instant,
}

impl ControlsFade {
    fn new(now: Instant) -> Self {
        Self {
            from: 1.0,
            visible: true,
            started: now,
        }
    }
    fn active(&self, now: Instant) -> bool {
        self.from != self.target() && now.duration_since(self.started) < CONTROLS_FADE
    }
    fn hide_now(&mut self, now: Instant) {
        self.from = 0.0;
        self.visible = false;
        self.started = now;
    }
    fn target(&self) -> f64 {
        if self.visible { 1.0 } else { 0.0 }
    }
    fn opacity(&self, now: Instant) -> f64 {
        let p =
            (now.duration_since(self.started).as_secs_f64() / CONTROLS_FADE.as_secs_f64()).min(1.0);
        self.from + (self.target() - self.from) * p
    }
    fn update(&mut self, visible: bool, now: Instant) -> u8 {
        if self.visible != visible {
            self.from = self.opacity(now);
            self.visible = visible;
            self.started = now;
        }
        (self.opacity(now) * 255.0).round() as u8
    }
}

struct App {
    mpv: Engine,
    playback: Option<launch::Playback>,
    tx: Sender<Input>,
    rx: Receiver<Input>,
    media: Media,
    timing: Timings,
    frame: Option<Frame>,
    menu: Option<Menu>,
    context_anchor: Option<(i32, i32)>,
    context_gallery_photo: Option<usize>,
    scroll: usize,
    hdr: Hdr,
    mapping: tone_mapping::Controls,
    tone_renderer: tone_mapping::Renderer,
    tone_ready: bool,
    devices: Devices,
    decoder: DecodeChoice,
    render_mode: RenderMode,
    fast_render: bool,
    picture: picture::Settings,
    quality: &'static str,
    toast: (String, Instant),
    hovered: Instant,
    controls: ControlsFade,
    pressed: Option<Action>,
    drag_origin: Option<(i32, i32)>,
    photo_drag: Option<PhotoDrag>,
    photo_pan: [f64; 2],
    photo_zoom_steps: i32,
    hand_cursor: bool,
    editor: Option<Editor>,
    video_inspection: Option<i64>,
    video_edit: Option<VideoEdit>,
    video_crop_plan: Option<std::sync::Arc<video_crop::Plan>>,
    copying_photo: bool,
    photo_clipboard: Option<arboard::Clipboard>,
    pending_click: Option<PendingClick>,
    last_volume: f64,
    picker: bool,
    recent: PathBuf,
    photo_transition: Option<PhotoTransition>,
    active_file: Option<i64>,
    opening: Option<Opening>,
    cancelled_open: Option<i64>,
    restore: Option<Restore>,
    failure: Option<PlaybackFailure>,
    relink: Option<Relink>,
    active_source: Option<(i64, String)>,
    stream_progress: Option<StreamProgress>,
    reported_stream_end: Option<i64>,
    chapters: Vec<Chapter>,
    history_detail: Option<String>,
    focus: Option<Action>,
    keyboard_mode: bool,
    focus_after_scroll: Option<bool>,
    photo_switch: Option<(i64, usize)>,
    zoom: PhotoZoom,
    slideshow: Option<Slideshow>,
    slideshow_settings: slideshow::Settings,
    slideshow_music: Option<String>,
    photos: Option<PhotoFolder>,
    gallery: Option<gallery::Gallery>,
    gallery_margin: (i32, i32),
    photo_direction: i32,
    live: Option<LivePreview>,
    live_restoring: Option<i64>,
    motion_clip: Option<motion_photo::Clip>,
    stream: Option<StreamInput>,
    history: History,
    watch: Option<Watch>,
    subtitles: subtitles::Subtitles,
    caption_files: Vec<tempfile::NamedTempFile>,
    kate_job: Option<KateJob>,
    kate_serial: u64,
    network_browser: upnp::Browser,
    fonts: fonts::Catalog,
    font_query: String,
    font_input: bool,
    prepare_target: Option<prepare::Target>,
    prepare_job: Option<prepare::Job>,
    prepared_track: Option<(i64, i64)>,
    playback_health: prepare::PlaybackHealth,
    reverse_hwdec: Option<String>,
    seek_preview: seek_preview::Preview,
    queue_snapshot: QueueSnapshot,
    playlist_changed: Option<Instant>,
    next_update_check: Option<Instant>,
    update: Option<updates::Update>,
    update_progress: Option<u8>,
}

struct VideoEdit {
    plan: std::sync::Arc<video_crop::Plan>,
    was_paused: bool,
}

impl App {
    fn check_update(&mut self) {
        if self
            .next_update_check
            .is_none_or(|due| Instant::now() < due)
            || self.update_progress.is_some()
        {
            return;
        }
        self.next_update_check = Some(Instant::now() + updates::CHECK_INTERVAL);
        let tx = self.tx.clone();
        thread::spawn(move || {
            // Offline playback works normally; a failed check is silent.
            let _ = tx.send(Input::UpdateChecked(updates::check()));
        });
    }

    fn start_update(&mut self) {
        if self.update_progress.is_some() {
            return;
        }
        let Some(update) = self.update.clone() else {
            return;
        };
        self.menu = None;
        self.focus = None;
        self.update_progress = Some(0);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = updates::prepare(update, |progress| {
                let _ = tx.send(Input::UpdateProgress(progress));
            });
            let _ = tx.send(Input::UpdatePrepared(result));
        });
    }

    fn stream_dialog(&mut self, cancel: bool) -> Result<(), String> {
        if cancel {
            self.stream = None;
            self.mpv.command(&["disable-section", "coffee-stream"])
        } else {
            self.mpv.command(&[
                "define-section",
                "coffee-stream",
                include_str!("../assets/stream-input.conf"),
                "force",
            ])?;
            self.mpv
                .command(&["enable-section", "coffee-stream", "exclusive"])?;
            let recent = if self.playback.is_some() {
                StreamInput::open(self.history.streams())
            } else {
                // Photo windows can display the history but only the shared
                // playback window owns and updates it.
                StreamInput::open(History::open().streams())
            };
            self.stream = Some(recent);
            self.pending_click = None;
            Ok(())
        }
    }

    fn submit_stream(&mut self) -> Result<(), String> {
        let Some(stream) = &mut self.stream else {
            return Ok(());
        };
        let input = stream.text.trim();
        let Some(url) = library::normalize_stream(input)
            .or_else(|| device_source::Source::parse(input).map(|source| source.url()))
        else {
            stream.invalid = true;
            return Ok(());
        };
        self.stream_dialog(true)?;
        self.open_files([url], OpenMode::Play);
        Ok(())
    }

    fn recall_stream(&mut self, index: usize) {
        if let Some(input) = &mut self.stream
            && let Some(url) = input.recent.get(index)
        {
            input.text.clone_from(url);
            input.cursor = input.text.len();
            input.all = false;
            input.invalid = false;
        }
    }

    fn save_history(&mut self, sample: Option<PlaybackPosition>) {
        if let (Some(sample), Some(watch)) = (sample, &self.watch)
            && !watch.awaiting_choice()
        {
            if sample.finished
                && !(is_stream(&self.media.path) && sample.seconds + 2.0 < sample.duration)
            {
                self.history.finish(watch);
            } else {
                self.history
                    .checkpoint(watch, sample.seconds, sample.duration);
            }
        }
        if let Err(error) = self.history.flush() {
            eprintln!("Couldn’t save playback history: {error}");
        }
    }

    fn resume_offer(&self) -> Option<f64> {
        self.watch
            .as_ref()
            .filter(|_| self.timing.resume_supported)?
            .offer(self.timing.duration)
    }

    fn resume_playback(&mut self, seconds: f64) -> Result<(), String> {
        if self.resume_offer() == Some(seconds) {
            self.playback_health.interrupt();
            self.seek_exact(seconds)?;
            if let Some(watch) = &mut self.watch {
                watch.choose(Some(seconds));
            }
            self.mpv.set("pause", "no")?;
        }
        Ok(())
    }

    fn seek_exact(&self, seconds: f64) -> Result<(), String> {
        self.mpv
            .command(&["seek", &seconds.to_string(), "absolute+exact"])
    }

    fn start_over(&mut self) -> Result<(), String> {
        if self.resume_offer().is_none() {
            return Ok(());
        }
        self.seek_exact(0.0)?;
        if let Some(watch) = &mut self.watch {
            self.history.start_over(watch);
            watch.choose(Some(0.0));
        }
        self.save_history(None);
        self.mpv.set("pause", "no")
    }

    fn begin_locate(&mut self, source: String, queue_id: Option<i64>, resume: bool) {
        if !self.picker && !is_stream(&source) {
            self.relink = Some(Relink {
                source,
                queue_id,
                resume,
            });
            self.choose(Picker::Locate);
        }
    }

    fn open_bookmark(&mut self, source: String, resume: bool) -> Result<(), String> {
        let Some(mark) = self
            .history
            .bookmarks()
            .iter()
            .find(|mark| mark.source == source)
        else {
            return Err("That item is no longer in playback history.".into());
        };
        let position = resume.then_some(mark.seconds);
        if !is_stream(&source) && !Path::new(&source).is_file() {
            self.begin_locate(source, None, resume);
            return Ok(());
        }
        self.queue_playback(OpenRequest {
            files: vec![source],
            mode: OpenMode::Play,
        })?;
        self.restore = self.opening.as_ref().map(|opening| Restore {
            id: opening.id,
            position,
            paused: false,
            start_over: !resume,
        });
        Ok(())
    }

    fn reload_index(
        &mut self,
        index: usize,
        position: Option<f64>,
        paused: bool,
    ) -> Result<(), String> {
        self.play_index(index)?;
        self.restore = self.opening.as_ref().map(|opening| Restore {
            id: opening.id,
            position,
            paused,
            start_over: false,
        });
        Ok(())
    }

    fn retry_failed(&mut self) -> Result<(), String> {
        let Some(failed) = self.failure.as_ref() else {
            return Ok(());
        };
        let queue = QueueSnapshot::read(&self.mpv);
        if let Some(index) = queue.index(failed.id) {
            return self.reload_index(index, failed.restore, false);
        }
        let source = failed.source.clone();
        let position = failed.restore;
        if source.is_empty() {
            return Err("Open the media again from the Open menu.".into());
        }
        self.queue_playback(OpenRequest {
            files: vec![source],
            mode: OpenMode::Play,
        })?;
        self.restore = self.opening.as_ref().map(|opening| Restore {
            id: opening.id,
            position,
            paused: false,
            start_over: false,
        });
        Ok(())
    }

    fn report_failure(
        &mut self,
        id: i64,
        source: String,
        error: String,
        interrupted: bool,
        position: Option<f64>,
    ) {
        let missing = !source.is_empty()
            && !is_stream(&source)
            && device_source::Source::parse(&source).is_none()
            && !Path::new(&source).exists();
        let message = if missing {
            "The file may have moved or the drive is disconnected.".into()
        } else if is_stream(&source) && !interrupted {
            format!("Check your connection and the stream URL. ({error})")
        } else if Path::new(&source)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif"))
        {
            format!("Check that libheif and its HEVC decoder are installed. ({error})")
        } else {
            error
        };
        self.menu = None;
        self.focus = None;
        self.failure = Some(PlaybackFailure {
            id,
            source,
            message,
            missing,
            restore: position,
        });
    }

    fn skip_failed(&mut self) -> Result<(), String> {
        let Some(failed) = self.failure.take() else {
            return Ok(());
        };
        let queue = QueueSnapshot::read(&self.mpv);
        let Some(index) = queue.index(failed.id) else {
            return Ok(());
        };
        let next = queue.ids.get(index + 1).copied();
        self.mpv.command(&["playlist-remove", &index.to_string()])?;
        self.queue_snapshot = QueueSnapshot::read(&self.mpv);
        if self.queue_snapshot.current.is_none()
            && let Some(index) = next.and_then(|id| self.queue_snapshot.index(id))
        {
            self.play_index(index)?;
        }
        Ok(())
    }

    fn cancel_open(&mut self) -> Result<(), String> {
        if let Some(opening) = self.opening.take() {
            self.restore = None;
            self.cancelled_open = Some(opening.id);
            self.mpv.command_async(&["stop", "keep-playlist"])?;
        }
        Ok(())
    }

    fn finish_relink(&mut self, request: Relink, replacement: String) -> Result<(), String> {
        if !Path::new(&replacement).is_file() {
            return Err("The replacement file isn’t available.".into());
        }
        if self.playback.is_some() && image_path(&replacement) {
            return Err("Select a video or audio file to replace this item.".into());
        }
        let moved = self.history.relocate(&request.source, &replacement);
        self.save_history(None);
        if let Some(index) = request
            .queue_id
            .and_then(|id| QueueSnapshot::read(&self.mpv).index(id))
        {
            let before = QueueSnapshot::read(&self.mpv);
            self.mpv.command(&["loadfile", &replacement, "append"])?;
            self.mpv.command(&[
                "playlist-move",
                &before.ids.len().to_string(),
                &index.to_string(),
            ])?;
            self.play_index(index)?;
            if let Some(old) = request
                .queue_id
                .and_then(|id| QueueSnapshot::read(&self.mpv).index(id))
            {
                self.mpv.command(&["playlist-remove", &old.to_string()])?;
            }
            self.queue_snapshot = QueueSnapshot::read(&self.mpv);
        } else if let Some(moved) = moved {
            self.open_bookmark(moved, request.resume)?;
        } else {
            self.queue_playback(OpenRequest {
                files: vec![replacement],
                mode: OpenMode::Play,
            })?;
        }
        Ok(())
    }

    fn stream_key(&mut self, key: &str) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        let result = match key {
            "stream-submit" => self.submit_stream(),
            "stream-cancel" => {
                self.stop_slideshow();
                self.stream_dialog(true)
            }
            "stream-paste" => {
                let paste = self.mpv.get("clipboard/text");
                if let Some(text) = paste.as_str() {
                    let text = text.trim();
                    if stream.text == "https://"
                        && (is_stream(text) || device_source::Source::parse(text).is_some())
                    {
                        stream.all = true;
                    }
                    stream.insert(text);
                }
                Ok(())
            }
            "stream-all" => {
                stream.all = true;
                Ok(())
            }
            "stream-backspace" | "stream-delete" => {
                if !stream.clear_selection() {
                    let (start, end) = if key == "stream-backspace" {
                        (stream.previous(), stream.cursor)
                    } else {
                        (stream.cursor, stream.next())
                    };
                    stream.text.replace_range(start..end, "");
                    stream.cursor = start;
                }
                stream.invalid = false;
                Ok(())
            }
            "stream-left" | "stream-right" | "stream-home" | "stream-end" => {
                stream.cursor = match key {
                    "stream-home" => 0,
                    "stream-end" => stream.text.len(),
                    "stream-left" => stream.previous(),
                    _ => stream.next(),
                };
                stream.all = false;
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.note(error);
        }
    }

    fn refresh_media(&mut self) {
        self.read_media(true);
    }

    fn read_media(&mut self, refresh_queue: bool) {
        if self.photo_switch.is_some() || self.live.is_some() {
            // Keep the outgoing photo HUD until mpv has loaded the new
            // still. A Live clip is never the user-facing media item.
            return;
        }
        let mut media = Media::read_metadata(&self.mpv);
        if refresh_queue {
            media.read_queue(&self.mpv);
        } else {
            // Playlist notifications and explicit actions refresh this. Don't
            // serialize thousands of entries merely to update decoder stats.
            media.playlist = std::mem::take(&mut self.media.playlist);
            media.index = self.media.index;
        }
        self.media = media;
        if self.media.kind == Kind::Video {
            self.subtitles.refresh(&self.mpv);
        }
        if let Err(error) = self.update_render_profile() {
            self.note(error);
        }
    }

    fn update_render_profile(&mut self) -> Result<(), String> {
        let fast = self.render_mode.fast(self.media.high_rate_4k);
        if fast != self.fast_render {
            RenderMode::apply(fast, &self.mpv)?;
            self.fast_render = fast;
        }
        Ok(())
    }

    fn update_tone_mapping(&mut self) -> Result<(), String> {
        let signal = if self.tone_ready && self.live.is_none() {
            self.media.tone_signal
        } else {
            None
        };
        self.tone_renderer.update(&self.mpv, signal, self.mapping)
    }

    fn adjust_picture(&mut self, settings: picture::Settings) -> Result<(), String> {
        if settings != self.picture {
            if let Err(error) = settings.apply(self.picture, &self.mpv) {
                let _ = self.picture.apply(settings, &self.mpv);
                return Err(error);
            }
            self.picture = settings;
            if let Err(error) = settings.save() {
                self.note(format!("Couldn’t save picture settings: {error}"));
            }
        }
        Ok(())
    }

    fn open_files(&mut self, files: impl IntoIterator<Item = String>, mode: OpenMode) {
        let (request, photos) = OpenRequest::split(files, mode);
        for path in photos {
            if let Err(error) = launch::open_photo(&path) {
                self.note(format!("Could not open {}: {error}", display_name(&path)));
            }
        }
        if !request.files.is_empty() {
            let result = if self.playback.is_some() {
                self.queue_playback(request)
            } else {
                request.spawn().map_err(|error| error.to_string())
            };
            if let Err(error) = result {
                self.note(error);
            }
        }
    }

    fn queue_playback(&mut self, request: OpenRequest) -> Result<(), String> {
        let Some((first, rest)) = request.files.split_first() else {
            return Ok(());
        };
        let index = self.mpv.get("playlist-count").as_u64().unwrap_or_default() as usize;
        let (flag, start) = match request.mode {
            // An early append can let mpv select the first entry while
            // initializing, but still leave the core idle.
            OpenMode::Play if index == 0 => ("replace", Some(0)),
            OpenMode::Play => ("append", Some(index)),
            OpenMode::Add => ("append-play", None),
            OpenMode::Replace(current) => ("replace", Some(current)),
        };
        let result = (|| {
            self.mpv.command(&["loadfile", first, flag])?;
            self.mpv.append_files(rest.iter().map(Path::new))?;
            if let Some(start) = start {
                self.menu = None;
                self.focus = None;
                self.restore = None;
                self.failure = None;
                // A replace already starts the first item.
                if self.mpv.get("playlist-pos").as_u64() != Some(start as u64) {
                    self.mpv
                        .command(&["playlist-play-index", &start.to_string()])?;
                }
                self.mpv.set("pause", "no")?;
            }
            Ok(())
        })();
        self.queue_snapshot = QueueSnapshot::read(&self.mpv);
        // The window can become visible before libmpv emits Start or
        // populates its path. Treat an explicit open as pending right away.
        if result.is_ok()
            && let Some(id) = start.and_then(|index| self.queue_snapshot.ids.get(index).copied())
        {
            self.opening = Some(Opening {
                id,
                since: Instant::now(),
            });
        }
        result
    }

    fn receive_launch(&mut self, request: OpenRequest) {
        if request.files.is_empty() {
            let _ = self.mpv.set("window-minimized", "no");
            return;
        }
        if self.playback.is_some() && !matches!(request.mode, OpenMode::Add) {
            let _ = self.mpv.set("window-minimized", "no");
        }
        self.open_files(request.files, request.mode);
    }

    fn prepare_photos(&mut self) {
        self.motion_clip = None;
        if self.media.kind != Kind::Image {
            self.close_gallery();
            self.photos = None;
            self.mpv.preload(Vec::new());
            return;
        }
        self.motion_clip = motion_photo::Clip::find(Path::new(&self.media.path));
        if self
            .photos
            .as_mut()
            .is_some_and(|folder| folder.select(Path::new(&self.media.path)))
        {
            if let (Some(gallery), Some(folder)) = (&mut self.gallery, &self.photos) {
                gallery.select(folder.index);
            }
            self.warm_photos();
            return;
        }
        self.close_gallery();
        self.photos = PhotoFolder::scan(&self.media.path);
        self.warm_photos();
        if let Some(folder) = &self.photos
            && self.media.playlist.len() == 1
            && folder.files().len() > 1
        {
            // Eagerly queue the siblings, not their pixels. Keep the
            // currently decoded still and don't touch an explicit playlist.
            let _ = self.mpv.append_files(
                folder.files()[..folder.index]
                    .iter()
                    .chain(&folder.files()[folder.index + 1..])
                    .map(PathBuf::as_path),
            );
            if folder.index != 0 {
                let _ = self
                    .mpv
                    .command(&["playlist-move", "0", &(folder.index + 1).to_string()]);
            }
            self.queue_snapshot = QueueSnapshot::read(&self.mpv);
            self.refresh_media();
        }
    }

    fn close_gallery(&mut self) {
        if let Some(mut gallery) = self.gallery.take() {
            gallery.draw(&self.mpv, None);
        }
    }

    fn gallery_visible(&self) -> bool {
        self.gallery.is_some()
            && self.media.kind == Kind::Image
            && self.slideshow.is_none()
            && self.editor.is_none()
    }

    fn update_gallery_margin(&mut self, (w, h): (i32, i32), scale: f64) {
        let margin = if h > 0 && w > 0 && self.gallery_visible() {
            ui::gallery_margin((w, h), scale, self.gallery.as_ref().unwrap().height)
        } else {
            0
        };
        if self.gallery_margin != (margin, h) {
            if margin != 0 || self.gallery_margin.0 != 0 {
                let ratio = f64::from(margin) / f64::from(h.max(1));
                let _ = self
                    .mpv
                    .set("video-margin-ratio-bottom", &ratio.to_string());
            }
            self.gallery_margin = (margin, h);
        }
    }

    fn warm_photos(&self) {
        self.mpv.preload(
            self.photos
                .as_ref()
                .map(|folder| folder.preload_paths(self.photo_direction, self.gallery.is_some()))
                .unwrap_or_default(),
        );
    }

    fn play_dropped_files(&mut self) {
        if !self
            .playlist_changed
            .is_some_and(|at| at.elapsed() >= DROP_BATCH)
        {
            return;
        }
        self.playlist_changed = None;
        let after = QueueSnapshot::read(&self.mpv);
        if let Some(start) = self.queue_snapshot.appended_start(&after) {
            let playlist = self.mpv.get("playlist");
            let mut photos = Vec::new();
            let mut playback = Vec::new();
            let mut first_playback = None;
            let mut remove = Vec::new();
            for (index, entry) in playlist
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .skip(start)
            {
                let Some(path) = entry["filename"].as_str().and_then(library::normalize) else {
                    continue;
                };
                if image_path(&path) {
                    photos.push(path);
                    remove.push(index);
                } else if self.playback.is_none() {
                    playback.push(path);
                    remove.push(index);
                } else {
                    first_playback.get_or_insert(index - remove.len());
                }
            }
            // mpv has already appended the drop. Pull the photos out of
            // the playback queue without reloading its current item.
            for index in remove.into_iter().rev() {
                if let Err(error) = self.mpv.command(&["playlist-remove", &index.to_string()]) {
                    self.note(error);
                }
            }
            self.open_files(photos.into_iter().chain(playback), OpenMode::Play);
            if let Some(index) = first_playback {
                self.menu = None;
                self.pending_click = None;
                if let Err(error) = self
                    .mpv
                    .command(&["playlist-play-index", &index.to_string()])
                    .and_then(|()| self.mpv.set("pause", "no"))
                {
                    self.note(error);
                }
            }
        }
        self.queue_snapshot = QueueSnapshot::read(&self.mpv);
        if self.photo_switch.is_none() {
            // Coffee may already have updated its ID snapshot when it queued
            // files. The HUD still needs the names from this notification.
            self.media.read_queue(&self.mpv);
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.toast = (text.into(), Instant::now());
        self.hovered = Instant::now();
    }

    fn panel(&mut self, menu: Menu) {
        self.menu = (self.menu != Some(menu)).then_some(menu);
        self.focus = None;
        self.focus_after_scroll = None;
        self.scroll = 0;
        if self.menu == Some(Menu::Playlist) {
            self.scroll = self.media.index.unwrap_or(0).saturating_sub(3);
        }
        if self.menu == Some(Menu::SubtitleFont) {
            self.font_query.clear();
            if matches!(
                self.fonts,
                fonts::Catalog::Unloaded | fonts::Catalog::Failed
            ) {
                let tx = self.tx.clone();
                self.fonts = fonts::Catalog::Loading;
                thread::spawn(move || {
                    let _ = tx.send(Input::FontsLoaded(fonts::discover()));
                });
            }
        }
    }

    fn focus_step(&mut self, backward: bool, tab: bool) {
        self.keyboard_mode = true;
        self.hovered = Instant::now();
        let Some(frame) = &self.frame else { return };
        let targets = frame.focus_targets(tab);
        if targets.is_empty() {
            self.focus = None;
            return;
        }
        let current = self
            .focus
            .as_ref()
            .and_then(|focus| targets.iter().position(|target| target == focus));
        let at_edge = current.is_some_and(|index| {
            if backward {
                index == 0
            } else {
                index + 1 == targets.len()
            }
        });
        if !tab
            && at_edge
            && let Some((scroll, max)) = frame.menu_scroll
        {
            let next = if backward {
                scroll.saturating_sub(1)
            } else {
                (scroll + 1).min(max)
            };
            if scroll != next {
                self.scroll = next;
                self.focus_after_scroll = Some(!backward);
                return;
            }
        }
        let next = match current {
            Some(index) if backward => (index + targets.len() - 1) % targets.len(),
            Some(index) => (index + 1) % targets.len(),
            None if backward => targets.len() - 1,
            None => 0,
        };
        self.focus = Some(targets[next].clone());
    }

    fn activate_focus(&mut self) -> bool {
        if !self.keyboard_mode && self.menu.is_none() {
            return false;
        }
        if self.focus.is_none() && self.menu.is_some() {
            self.focus_step(false, false);
        }
        let Some(action) = self.focus.clone() else {
            return self.menu.is_some();
        };
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.focus_targets(true).contains(&action))
        {
            self.action(action);
        }
        true
    }

    fn sync_font_input(&mut self) {
        let wanted = self.menu == Some(Menu::SubtitleFont) && self.stream.is_none();
        if wanted != self.font_input {
            self.font_input = wanted;
            let args: &[&str] = if wanted {
                &["enable-section", "coffee-subtitle-font", "exclusive"]
            } else {
                &["disable-section", "coffee-subtitle-font"]
            };
            let _ = self.mpv.command(args);
        }
    }

    fn type_font_query(&mut self, text: &str) {
        let room = 96usize.saturating_sub(self.font_query.chars().count());
        self.font_query
            .extend(text.chars().filter(|c| !c.is_control()).take(room));
        self.scroll = 0;
        self.hovered = Instant::now();
    }

    fn font_key(&mut self, key: &str) {
        if self.menu != Some(Menu::SubtitleFont) {
            return;
        }
        match key {
            "font-backspace" => {
                self.font_query.pop();
            }
            "font-clear" => self.font_query.clear(),
            "font-space" => self.type_font_query(" "),
            "font-paste" => {
                let paste = self.mpv.get("clipboard/text");
                if let Some(text) = paste.as_str() {
                    self.type_font_query(text);
                }
            }
            _ => return,
        }
        self.scroll = 0;
    }

    fn sample_playback(&mut self, now: Instant) {
        if self.prepare_target.is_none() || self.playback_health.detected() {
            return;
        }
        if self.timing.paused
            || self.timing.buffering
            || self.timing.reverse
            || (self.timing.speed - 1.0).abs() > 0.01
            || self.timing.position < 0.25
            || self.timing.duration - self.timing.position < 0.5
        {
            self.playback_health.interrupt();
            return;
        }
        if !self.playback_health.due(now) {
            return;
        }
        if self.mpv.get("seeking").as_bool() == Some(true) {
            self.playback_health.interrupt();
            return;
        }
        let count = |property| self.mpv.get(property).as_u64().unwrap_or_default();
        let drops = count("frame-drop-count").saturating_add(count("decoder-frame-drop-count"));
        let fps = self
            .mpv
            .get("container-fps")
            .as_f64()
            .filter(|fps| fps.is_finite() && *fps > 0.0)
            .unwrap_or(30.0);
        self.playback_health
            .observe(now, self.timing.position, self.timing.speed, fps, drops);
        if self.playback_health.detected() {
            // Reveal the offer even when playback controls were hidden.
            self.hovered = now;
        }
    }

    fn step_playback_speed(&mut self, step: Step) -> Result<(), String> {
        if !matches!(self.media.kind, Kind::Video | Kind::Music) || self.live.is_some() {
            return Ok(());
        }
        let was_reverse = self.mpv.get("play-direction").as_str() == Some("backward");
        let current = self.mpv.get("speed").as_f64().unwrap_or(1.0);
        let current = if was_reverse { -current } else { current };
        let Some(speed) = step.next_speed(current, self.timing.seekable) else {
            return Ok(());
        };
        let reverse = speed < 0.0;
        self.playback_health.interrupt();
        if reverse && !was_reverse && self.media.kind == Kind::Video {
            // mpv has to retain whole decoded GOPs in reverse. Keeping those
            // frames in hardware surfaces can exhaust the GPU decoder pool.
            let old = match self.mpv.get("hwdec") {
                serde_json::Value::String(mode) => mode,
                serde_json::Value::Array(modes) if modes.is_empty() => "no".into(),
                serde_json::Value::Array(modes) => modes
                    .iter()
                    .filter_map(|mode| mode.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
                _ => "auto-safe".into(),
            };
            self.mpv.set("file-local-options/hwdec", "no")?;
            self.reverse_hwdec = Some(old);
        }
        if reverse != was_reverse {
            self.mpv.set(
                "file-local-options/play-direction",
                if reverse { "backward" } else { "forward" },
            )?;
        }
        if !reverse && let Some(old) = &self.reverse_hwdec {
            self.mpv.set("file-local-options/hwdec", old)?;
            self.reverse_hwdec = None;
        }
        self.mpv
            .set("file-local-options/speed", &speed.abs().to_string())?;
        if reverse && !was_reverse && self.timing.position <= 0.1 && self.timing.duration > 0.25 {
            self.mpv.command(&[
                "seek",
                &(self.timing.duration - 0.1).to_string(),
                "absolute+exact",
            ])?;
        }
        Ok(())
    }

    fn adjust_delay(&self, track: DelayTrack, step: Option<Step>) -> Result<(), String> {
        if !matches!(self.media.kind, Kind::Video | Kind::Music) || self.live.is_some() {
            return Ok(());
        }
        let current = track.current(&self.mpv);
        let delay = match step {
            Some(step) => current.advance(step),
            None => Some(SyncDelay::default()),
        };
        if let Some(delay) = delay.filter(|delay| *delay != current) {
            self.mpv.set(
                &format!("file-local-options/{}", track.property()),
                &format!("{:.3}", delay.seconds()),
            )?;
        }
        Ok(())
    }

    fn preview_original(&mut self) {
        let source = (self.media.kind == Kind::Video && self.live.is_none())
            .then(|| library::normalize(&self.media.path).map(PathBuf::from))
            .flatten()
            .filter(|path| path.is_absolute() && path.is_file())
            .map(|path| (path, self.media.source_range.starts_with("HDR")));
        self.seek_preview.source(&self.mpv, source);
    }

    fn start_preparation(&mut self) -> Result<(), String> {
        if self.prepare_job.as_ref().is_some_and(|job| {
            matches!(
                job.status(),
                prepare::Status::Running(..) | prepare::Status::Ready
            )
        }) {
            return Ok(());
        }
        let target = self
            .prepare_target
            .clone()
            .ok_or("Open a local video first.")?;
        if target.cached {
            return Ok(());
        }
        let duration = self.mpv.get("duration").as_f64().unwrap_or_default();
        let was_paused = self.timing.paused;
        self.mpv.set("pause", "yes")?;
        match prepare::Job::start(target, duration, self.devices.preparation_device()) {
            Ok(job) => {
                self.prepare_job = Some(job);
                Ok(())
            }
            Err(error) => {
                if !was_paused {
                    let _ = self.mpv.set("pause", "no");
                }
                Err(error)
            }
        }
    }

    fn prepare_in_cache(&mut self) -> Result<(), String> {
        if self
            .prepare_job
            .as_ref()
            .is_some_and(|job| matches!(job.status(), prepare::Status::Running(..)))
        {
            return Ok(());
        }
        let target = self
            .prepare_target
            .clone()
            .ok_or("Open a local video first.")?
            .in_cache()?;
        self.prepare_job = None;
        self.prepare_target = Some(target);
        self.start_preparation()
    }

    fn play_prepared(&mut self) -> Result<(), String> {
        if self.prepared_track.is_some() {
            return Ok(());
        }
        let target = self
            .prepare_target
            .as_ref()
            .ok_or("Open a local video first.")?;
        if !target.cached
            && !self
                .prepare_job
                .as_ref()
                .is_some_and(|job| matches!(job.status(), prepare::Status::Ready))
        {
            return Err("The prepared video isn’t ready yet.".into());
        }
        if !target.still_matches() {
            return Err("The prepared copy or original changed. Reopen the original video.".into());
        }
        let original = self
            .mpv
            .get("current-tracks/video/id")
            .as_i64()
            .ok_or("No active video track.")?;
        self.mpv.command(&[
            "video-add",
            &target.output.to_string_lossy(),
            "select",
            "Coffee · Prepared 1080p SDR",
        ])?;
        let prepared = self
            .mpv
            .get("current-tracks/video/id")
            .as_i64()
            .filter(|id| *id != original)
            .ok_or("Couldn’t select the prepared video.")?;
        self.prepared_track = Some((original, prepared));
        self.seek_preview
            .source(&self.mpv, Some((target.output.clone(), false)));
        self.menu = None;
        self.mpv.set("pause", "no")
    }

    fn play_original(&mut self) -> Result<(), String> {
        if let Some((original, prepared)) = self.prepared_track {
            self.mpv.set("vid", &original.to_string())?;
            self.prepared_track = None;
            self.mpv.command(&["video-remove", &prepared.to_string()])?;
            self.preview_original();
        }
        self.menu = None;
        Ok(())
    }

    fn next(&mut self, direction: i32) {
        // Use the already selected entry, even mid-load. Avoid a full
        // metadata refresh or GPU readback on the navigation hot path.
        let current = self
            .photo_switch
            .map(|(_, index)| index)
            .or_else(|| {
                self.live.as_ref().and_then(|live| {
                    self.queue_snapshot
                        .ids
                        .iter()
                        .position(|id| *id == live.photo_id)
                })
            })
            .or_else(|| {
                self.mpv
                    .get("playlist-pos")
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
            });
        if self.media.kind == Kind::Image
            && let Some(folder) = &mut self.photos
            && let Some(path) = current.and_then(|index| self.media.playlist.get(index))
            && folder.select(Path::new(path))
        {
            let Some(path) = folder
                .adjacent(direction)
                .map(|p| p.to_string_lossy().into_owned())
            else {
                return;
            };
            self.photo_direction = direction;
            if let Err(error) = self.select_photo(path) {
                self.note(error);
            }
            return;
        }
        let Some(index) = current else {
            return;
        };
        let repeat = if self.media.kind == Kind::Image || self.live.is_some() {
            RepeatMode::Off
        } else {
            self.timing.repeat
        };
        let next = repeat.adjacent(index, self.media.playlist.len(), direction);
        if let Some(index) = next {
            if let Err(error) = self.play_index(index) {
                self.note(error);
            }
        } else if self.media.kind == Kind::Image {
            self.note(if direction < 0 {
                "First image in the folder."
            } else {
                "Last image in the folder."
            });
        }
    }

    fn select_photo(&mut self, path: String) -> Result<(), String> {
        let index = if let Some(index) = self.media.playlist.iter().position(|entry| entry == &path)
        {
            index
        } else {
            self.mpv.command(&["loadfile", &path, "append"])?;
            self.queue_snapshot = QueueSnapshot::read(&self.mpv);
            self.media.playlist.push(path);
            self.queue_snapshot
                .ids
                .len()
                .checked_sub(1)
                .ok_or("Could not queue photo")?
        };
        self.play_index(index)
    }

    fn start_slideshow(&mut self) -> Result<(), String> {
        if self.media.kind != Kind::Image
            || self.photos.is_none()
            || self.picker
            || self.slideshow.is_some()
        {
            return Ok(());
        }
        self.mpv.set("fullscreen", "yes")?;
        self.menu = None;
        let mut music = None;
        if let Some(path) = &self.slideshow_music {
            match Engine::soundtrack(path, self.timing.volume, self.timing.muted) {
                Ok(player) => music = Some(player),
                Err(error) => self.note(format!("Couldn’t start slideshow music: {error}")),
            }
        }
        let now = Instant::now();
        self.controls.hide_now(now);
        self.slideshow = Some(Slideshow {
            next: (self.photo_switch.is_none() && self.photo_transition.is_none())
                .then(|| now + self.slideshow_settings.interval()),
            music,
            // Fullscreen can move the reported pointer without user input.
            reveal_after: now + Duration::from_millis(400),
            controls_until: None,
        });
        Ok(())
    }

    fn stop_slideshow(&mut self) {
        if self.slideshow.take().is_some() {
            self.clear_photo_transition();
            self.menu = None;
            let _ = self.mpv.set("fullscreen", "no");
        }
    }

    fn slide_visible(&mut self, now: Instant) {
        if let Some(slideshow) = &mut self.slideshow
            && self.photo_switch.is_none()
            && self.media.kind == Kind::Image
        {
            slideshow
                .next
                .get_or_insert(now + self.slideshow_settings.interval());
        }
    }

    fn update_slideshow_settings(&mut self, settings: slideshow::Settings) -> Result<(), String> {
        self.panel(Menu::Slideshow);
        if self.slideshow_settings == settings {
            return Ok(());
        }
        self.slideshow_settings = settings;
        settings
            .save()
            .map_err(|error| format!("Couldn’t save slideshow settings: {error}"))
    }

    fn audio_controls(&self) -> &Engine {
        self.slideshow
            .as_ref()
            .and_then(|slideshow| slideshow.music.as_ref())
            .unwrap_or(&self.mpv)
    }

    fn tick_slideshow(&mut self) {
        let Some(slideshow) = &mut self.slideshow else {
            return;
        };
        if let Some(mpv) = &slideshow.music {
            let mut failed = None;
            for _ in 0..8 {
                match mpv.event(0.0) {
                    Some(Event::End {
                        error: Some(error), ..
                    }) => {
                        failed = Some(error);
                        break;
                    }
                    Some(Event::Shutdown) => {
                        failed = Some("audio player stopped".into());
                        break;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            if let Some(error) = failed {
                slideshow.music = None;
                self.note(format!("Couldn’t play slideshow music: {error}"));
                return;
            }
        }
        if self.photo_switch.is_some()
            || self.photo_drag.is_some()
            || self.live.is_some()
            || self.photo_transition.is_some()
            || slideshow.next.is_none_or(|next| Instant::now() < next)
        {
            return;
        }
        if let Some(path) = self.photos.as_ref().and_then(PhotoFolder::next_slide) {
            let path = path.to_string_lossy().into_owned();
            self.photo_direction = 1;
            if let Err(error) = self.select_photo(path) {
                self.stop_slideshow();
                self.note(error);
            }
        } else {
            slideshow.next = Some(Instant::now() + self.slideshow_settings.interval());
        }
    }

    fn live_photo(&mut self) -> Result<(), String> {
        if self.live.is_some() {
            self.finish_live(true);
            return Ok(());
        }
        if self.media.kind != Kind::Image || self.photo_switch.is_some() {
            return Err("No Live Photo clip".into());
        }
        let queue = QueueSnapshot::read(&self.mpv);
        let photo_id = queue.current.ok_or("No active photo")?;
        let clip = if let Some(clip) = self.embedded_motion() {
            self.mpv.stage_motion(clip.clone())
        } else {
            self.photos
                .as_ref()
                .and_then(PhotoFolder::live_clip)
                .ok_or("No Live Photo clip")?
                .to_string_lossy()
                .into_owned()
        };
        let index = queue.ids.len();
        // Retain the clip's final frame for the return blend. A Live Photo
        // preview plays once, regardless of the player's repeat mode.
        if let Err(error) = self.mpv.command(&[
            "loadfile",
            &clip,
            "append",
            "-1",
            "keep-open=always,loop-file=no,loop-playlist=no",
        ]) {
            self.mpv.clear_motion();
            return Err(error);
        }
        self.queue_snapshot = QueueSnapshot::read(&self.mpv);
        let Some(&clip_id) = self.queue_snapshot.ids.get(index) else {
            self.mpv.clear_motion();
            return Err("Could not queue the Live Photo clip".into());
        };
        self.live = Some(LivePreview { photo_id, clip_id });
        let result = self.animate_photo_change(index, clip_id, Transition::Fade);
        if result.is_err() {
            self.finish_live(false);
        }
        result
    }

    fn embedded_motion(&self) -> Option<&motion_photo::Clip> {
        self.motion_clip
            .as_ref()
            .filter(|clip| clip.photo() == Path::new(&self.media.path))
    }

    fn finish_live(&mut self, resume_photo: bool) {
        let Some(preview) = self.live.take() else {
            return;
        };
        let queue = QueueSnapshot::read(&self.mpv);
        if resume_photo
            && let Some(index) = queue.ids.iter().position(|id| *id == preview.photo_id)
            && self
                .animate_photo_change(index, preview.photo_id, Transition::Fade)
                .is_ok()
        {
            self.photo_switch = Some((preview.photo_id, index));
            self.live_restoring = Some(preview.photo_id);
        }
        if let Some(index) = queue.ids.iter().position(|id| *id == preview.clip_id) {
            let _ = self.mpv.command(&["playlist-remove", &index.to_string()]);
        }
        self.mpv.clear_motion();
        self.queue_snapshot = QueueSnapshot::read(&self.mpv);
    }

    fn restore_live_framing(&self) {
        let _ = self.mpv.photo_zoom(self.zoom, true);
        let _ = self.mpv.set(
            "file-local-options/video-zoom",
            &(f64::from(self.photo_zoom_steps) / 5.0).to_string(),
        );
        for (key, position) in ["video-pan-x", "video-pan-y"]
            .into_iter()
            .zip(self.photo_pan)
        {
            let _ = self
                .mpv
                .set(&format!("file-local-options/{key}"), &position.to_string());
        }
    }

    fn play_index(&mut self, index: usize) -> Result<(), String> {
        let entry = self.mpv.get(&format!("playlist/{index}/filename"));
        let path = entry.as_str();
        let photo = path.is_some_and(image_path);
        let id = self.mpv.get(&format!("playlist/{index}/id")).as_i64();
        self.restore = None;
        self.failure = None;
        let pending = if photo && self.media.kind == Kind::Image {
            id.map(|id| (id, index))
        } else {
            None
        };
        if !photo {
            self.stop_slideshow();
        }
        // Across gallery switches, only the native renderer presents the
        // incoming photo. Read-ahead feeds it file bytes, not an OSD bitmap.
        if self.slideshow.is_some()
            && let Some((id, _)) = pending
            && self.slideshow_settings.transition != Transition::None
        {
            self.animate_photo_change(index, id, self.slideshow_settings.transition)?;
        } else {
            self.clear_photo_transition();
            self.mpv
                .command(&["playlist-play-index", &index.to_string()])?;
            if self.timing.paused {
                self.mpv.set("pause", "no")?;
            }
            if !photo {
                self.opening = id.map(|id| Opening {
                    id,
                    since: Instant::now(),
                });
            }
        }
        self.photo_switch = pending;
        if let Some(slideshow) = &mut self.slideshow
            && pending.is_some()
        {
            slideshow.next = None;
        }
        Ok(())
    }

    fn animate_photo_change(
        &mut self,
        index: usize,
        id: i64,
        style: Transition,
    ) -> Result<(), String> {
        let display = self.timing.dimensions;
        self.photo_transition =
            PhotoTransition::begin(&self.mpv, id, display, style, self.photo_transition.take());
        if self.photo_transition.is_none() {
            PhotoTransition::clear(&self.mpv);
        }
        if let Err(error) = self
            .mpv
            .command(&["playlist-play-index", &index.to_string()])
        {
            self.clear_photo_transition();
            return Err(error);
        }
        self.mpv.set("pause", "no")
    }

    fn clear_photo_transition(&mut self) {
        if self.photo_transition.take().is_some() {
            PhotoTransition::clear(&self.mpv);
        }
    }

    fn capture_photo(&self) -> Result<engine::Snapshot, String> {
        if self.media.kind != Kind::Image
            || self.photo_switch.is_some()
            || self.opening.is_some()
            || self.live.is_some()
        {
            return Err("Wait for the photo to finish loading.".into());
        }
        // Brightness and contrast are viewing settings, not photo edits.
        let neutral = picture::Settings::default();
        let snapshot = neutral
            .apply(self.picture, &self.mpv)
            .map(|()| self.mpv.photo_snapshot());
        self.picture.apply(neutral, &self.mpv)?;
        snapshot?.ok_or_else(|| "Couldn’t capture the photo. It may be too large.".into())
    }

    fn open_photo_editor(&mut self) -> Result<(), String> {
        self.menu = None;
        let editor = Editor::new(self.capture_photo()?)?;
        self.stop_slideshow();
        self.clear_photo_transition();
        self.photo_drag = None;
        self.pending_click = None;
        self.focus = None;
        self.toast.0.clear();
        self.editor = Some(editor);
        Ok(())
    }

    fn copy_photo(&mut self) -> Result<(), String> {
        self.menu = None;
        if self.copying_photo {
            return Ok(());
        }
        let source = match &self.editor {
            Some(editor) => Ok(editor.pixels()),
            None => self
                .capture_photo()
                .and_then(photo_edit::raster)
                .map(std::sync::Arc::new),
        }?;
        self.copying_photo = true;
        // Keep the X11/Wayland selection owner alive between copies, then
        // let it hand off to the clipboard manager when the photo window exits.
        let mut clipboard = self.photo_clipboard.take();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = photo_edit::copy(&mut clipboard, &source);
            let _ = tx.send(Input::PhotoCopied(clipboard, result));
        });
        Ok(())
    }

    fn open_video_editor(&mut self) -> Result<(), String> {
        self.menu = None;
        if self.video_inspection.is_some() || self.picker {
            return Ok(());
        }
        if !self.media.video_crop || self.live.is_some() || self.opening.is_some() {
            return Err(
                "Video cropping needs a local H.264 or H.265 video in MP4, MOV, or MKV.".into(),
            );
        }
        if self.prepared_track.is_some() {
            return Err("Switch to the original video before cropping.".into());
        }
        let id = self.active_file.ok_or("No video is loaded.")?;
        let path = PathBuf::from(&self.media.path);
        if let Some(plan) = self
            .video_crop_plan
            .as_ref()
            .filter(|plan| plan.reusable_for(&path))
            .cloned()
        {
            return self.begin_video_editor(plan);
        }
        let tx = self.tx.clone();
        self.video_inspection = Some(id);
        self.note("Checking video crop headers");
        thread::spawn(move || {
            let _ = tx.send(Input::VideoCropReady(id, video_crop::Plan::inspect(path)));
        });
        Ok(())
    }

    fn begin_video_editor(&mut self, plan: std::sync::Arc<video_crop::Plan>) -> Result<(), String> {
        let was_paused = self.mpv.get("pause").as_bool().unwrap_or(true);
        let rotation = self
            .mpv
            .get("video-params/rotate")
            .as_i64()
            .unwrap_or(0)
            .rem_euclid(360);
        if rotation != i64::from(plan.rotation()) {
            return Err(
                "The displayed video orientation doesn’t match the file’s crop coordinates.".into(),
            );
        }
        self.mpv.set("pause", "yes")?;
        let result = (|| {
            let snapshot = self
                .mpv
                .photo_snapshot()
                .ok_or("Couldn’t capture a frame for the crop preview.")?;
            let size = (snapshot.width as u32, snapshot.height as u32);
            if size != plan.display_size() {
                return Err(
                    "The displayed frame size doesn’t match the video’s crop coordinates.".into(),
                );
            }
            Editor::video(snapshot, plan.grid())
        })();
        match result {
            Ok(editor) => {
                self.menu = None;
                self.focus = None;
                self.pending_click = None;
                self.toast.0.clear();
                self.editor = Some(editor);
                self.video_crop_plan = Some(std::sync::Arc::clone(&plan));
                self.video_edit = Some(VideoEdit { plan, was_paused });
                Ok(())
            }
            Err(error) => {
                if !was_paused {
                    let _ = self.mpv.set("pause", "no");
                }
                Err(error)
            }
        }
    }

    fn close_editor(&mut self, resume: bool) {
        if let Some(video) = self.video_edit.take()
            && resume
            && !video.was_paused
        {
            let _ = self.mpv.set("pause", "no");
        }
        self.editor = None;
        self.focus = None;
        self.pressed = None;
        self.pending_click = None;
        Editor::clear_overlay(&self.mpv);
    }

    fn edit_photo(&mut self, edit: Edit) -> Result<(), String> {
        let Some(editor) = &mut self.editor else {
            return Ok(());
        };
        if self.picker || editor.saving {
            return Ok(());
        }
        if editor.confirm_close && !matches!(edit, Edit::Close | Edit::KeepEditing) {
            return Ok(());
        }
        if self.video_edit.is_some() {
            match edit {
                Edit::Close => self.close_editor(true),
                Edit::Save => {
                    editor.finish_drag();
                    if editor.crop_bounds().is_some() {
                        self.choose(Picker::SaveVideo);
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        match edit {
            Edit::Close if !editor.changed() || editor.confirm_close => self.close_editor(true),
            Edit::Close => {
                editor.finish_drag();
                editor.confirm_close = true;
                self.focus = None;
            }
            Edit::KeepEditing => editor.confirm_close = false,
            Edit::Save if editor.crop_size().is_none() => {
                editor.finish_drag();
                editor.saving = true;
                let pixels = editor.pixels();
                let path = PathBuf::from(&self.media.path);
                let id = self.active_file;
                let tx = self.tx.clone();
                thread::spawn(move || {
                    let _ = tx.send(Input::PhotoSaved(id, photo_edit::save_copy(&path, &pixels)));
                });
            }
            Edit::Copy if editor.crop_size().is_none() => return self.copy_photo(),
            Edit::Save | Edit::Copy => {}
            _ => editor.apply(edit)?,
        }
        Ok(())
    }

    fn choose(&mut self, picker: Picker) {
        if self.picker {
            return;
        }
        self.picker = true;
        let tx = self.tx.clone();
        let media = matches!(picker, Picker::SaveVideo | Picker::Gallery)
            .then(|| Path::new(&self.media.path));
        let name = match picker {
            Picker::SaveVideo => self
                .video_edit
                .as_ref()
                .map(|video| video.plan.suggested_name()),
            _ => None,
        };
        let recent = self
            .relink
            .as_ref()
            .filter(|_| picker == Picker::Locate)
            .and_then(|request| Path::new(&request.source).parent())
            .or_else(|| media.and_then(Path::parent))
            .filter(|path| path.is_dir())
            .map(Path::to_owned)
            .unwrap_or_else(|| self.recent.clone());
        thread::spawn(move || {
            let response = platform::pick(picker, &recent, name.as_deref());
            let _ = tx.send(Input::Picked(picker, response));
        });
    }

    fn receive(&mut self, input: Input) {
        match input {
            Input::PhotoAppOpened(result) => {
                self.picker = false;
                self.hovered = Instant::now();
                if let Err(error) = result {
                    self.note(error);
                }
            }
            Input::KateReady(id, explicit, result) => {
                if self.kate_job.as_ref().is_some_and(|job| job.id == id) {
                    self.kate_job = None;
                    if let Err(error) = result
                        .and_then(|file| self.attach_subtitle("Ogg Kate", Some(file), explicit))
                    {
                        self.note(format!("Couldn’t add Kate captions: {error}"));
                    }
                }
            }
            Input::NetworkReady(id, result) => {
                let browser = &mut self.network_browser;
                if browser.request == id {
                    browser.busy = false;
                    match result {
                        Ok(items) => {
                            browser.items = items;
                            if browser.items.is_empty() {
                                browser.status = if browser.parents.is_empty() {
                                    "No UPnP media servers found."
                                } else {
                                    "No playable items in this folder."
                                }
                                .to_owned();
                            }
                        }
                        Err(error) => browser.status = error,
                    }
                }
            }
            Input::VideoCropReady(id, result) => {
                if self.video_inspection != Some(id) {
                    return;
                }
                self.video_inspection = None;
                if self.active_file == Some(id)
                    && !self.picker
                    && self.stream.is_none()
                    && self.editor.is_none()
                    && self.opening.is_none()
                    && self.prepared_track.is_none()
                    && let Err(error) =
                        result.and_then(|plan| self.begin_video_editor(std::sync::Arc::new(plan)))
                {
                    self.note(error);
                }
            }
            Input::VideoCropSaved(id, result) => {
                if self.active_file == Some(id)
                    && self.video_edit.is_some()
                    && let Some(editor) = &mut self.editor
                {
                    editor.saving = false;
                }
                match result {
                    Ok(path) => {
                        self.note(format!("Saved {}", display_name(&path.to_string_lossy())))
                    }
                    Err(error) => self.note(error),
                }
            }
            Input::PhotoCopied(clipboard, result) => {
                self.copying_photo = false;
                self.photo_clipboard = clipboard;
                self.note(
                    result.map_or_else(|error| error, |()| "Image copied to clipboard.".into()),
                );
            }
            Input::PhotoSaved(id, result) => {
                if self.active_file == id
                    && let Some(editor) = &mut self.editor
                    && editor.saving
                    && !editor.video_crop()
                {
                    editor.saving = false;
                    if result.is_ok() {
                        editor.mark_saved();
                    }
                }
                match result {
                    Ok(copy) => self.note(format!(
                        "Saved {}{}",
                        display_name(&copy.path.to_string_lossy()),
                        if copy.png_fallback {
                            " (PNG fallback)"
                        } else {
                            ""
                        },
                    )),
                    Err(error) => self.note(error),
                }
            }
            Input::FontsLoaded(catalog) => self.fonts = catalog,
            Input::UpdateChecked(Ok(update)) => {
                if self.update_progress.is_none() {
                    if self.update.is_none() && update.is_some() {
                        self.hovered = Instant::now();
                    }
                    self.update = update;
                }
            }
            Input::UpdateChecked(Err(_)) => {
                self.next_update_check = Some(Instant::now() + updates::RETRY_INTERVAL);
            }
            Input::UpdateProgress(percent) => {
                if self.update_progress.is_some() {
                    self.update_progress = Some(percent);
                }
            }
            Input::UpdatePrepared(result) => {
                self.update_progress = None;
                match result.and_then(updates::Prepared::hand_off) {
                    Ok(()) => self.action(Action::Quit),
                    Err(error) => self.note(error),
                }
            }
            #[cfg(target_os = "macos")]
            Input::MacKey(key, repeat) => {
                if !self.picker
                    && (!repeat
                        || matches!(key.as_str(), "LEFT" | "RIGHT" | "UP" | "DOWN")
                        || ((self.stream.is_some() || self.font_input)
                            && (matches!(key.as_str(), "BS" | "DEL" | "SPACE")
                                || key.chars().count() == 1)))
                {
                    let _ = self.mpv.command(&["keypress", &key]);
                }
            }
            #[cfg(target_os = "macos")]
            Input::Launch(files) => self.receive_launch(OpenRequest {
                files,
                mode: OpenMode::Play,
            }),
            #[cfg(target_os = "macos")]
            Input::Quit => self.action(Action::Quit),
            Input::Picked(picker, value) => {
                self.picker = false;
                self.hovered = Instant::now();
                let relink = if picker == Picker::Locate {
                    self.relink.take()
                } else {
                    None
                };
                let values = match value {
                    Ok(values) => values,
                    Err(error) => {
                        self.note(error);
                        return;
                    }
                };
                let Some(value) = values.first() else { return };
                if let Some(parent) = Path::new(value).parent() {
                    self.recent = parent.to_path_buf();
                }
                match picker {
                    Picker::Gallery => {
                        self.recent = PathBuf::from(value);
                        if let Err(error) = launch::open_gallery(Path::new(value)) {
                            self.note(format!("Couldn’t open the gallery: {error}"));
                        }
                    }
                    Picker::Files | Picker::Add => {
                        self.open_files(
                            values,
                            if matches!(picker, Picker::Add) {
                                OpenMode::Add
                            } else {
                                OpenMode::Play
                            },
                        );
                    }
                    Picker::Locate => {
                        if let Some(request) = relink
                            && let Err(error) = self.finish_relink(request, value.clone())
                        {
                            self.note(error);
                        }
                    }
                    Picker::Subtitles => {
                        if let Err(error) = self.add_subtitle(value) {
                            self.note(error);
                        }
                    }
                    Picker::SlideshowMusic => {
                        if let Some(path) =
                            library::normalize(value).filter(|path| Path::new(path).is_file())
                        {
                            self.slideshow_music = Some(path);
                        }
                    }
                    Picker::Save => {
                        let playlist = library::Playlist {
                            files: self.media.playlist.clone(),
                            current: self.media.index.unwrap_or(0),
                        };
                        match library::save(Path::new(value), &playlist) {
                            Ok(path) => self
                                .note(format!("Saved {}", display_name(&path.to_string_lossy()))),
                            Err(e) => self.note(e),
                        }
                    }
                    Picker::SaveVideo => {
                        if let (Some(editor), Some(video), Some(id)) =
                            (&mut self.editor, &self.video_edit, self.active_file)
                            && let Some(bounds) = editor.crop_bounds()
                        {
                            editor.saving = true;
                            let plan = std::sync::Arc::clone(&video.plan);
                            let path = PathBuf::from(value);
                            let tx = self.tx.clone();
                            thread::spawn(move || {
                                let result = plan.export(&path, bounds);
                                let _ = tx.send(Input::VideoCropSaved(id, result));
                            });
                        }
                    }
                    Picker::Load => match library::load(Path::new(value)) {
                        Ok(playlist) => {
                            self.open_files(playlist.files, OpenMode::Replace(playlist.current))
                        }
                        Err(e) => self.note(e),
                    },
                }
            }
        }
    }

    fn add_subtitle(&mut self, path: &str) -> Result<(), String> {
        let absolute = std::path::absolute(path).map_err(|error| error.to_string())?;
        if kate::has_captions(&absolute) {
            return self.start_kate(absolute, true);
        }
        let prepared = caption_source::prepare(Path::new(path))?;
        self.attach_subtitle(path, prepared, true)
    }

    fn attach_subtitle(
        &mut self,
        path: &str,
        prepared: Option<tempfile::NamedTempFile>,
        explicit: bool,
    ) -> Result<(), String> {
        if prepared.is_some() && self.caption_files.len() >= 32 {
            return Err("Reopen the media before adding more converted subtitle tracks.".into());
        }
        let source = prepared.as_ref().map_or_else(
            || std::borrow::Cow::Borrowed(path),
            |file| file.path().to_string_lossy(),
        );
        let select = explicit
            || self.mpv.get("track-list").as_array().is_some_and(|tracks| {
                !tracks
                    .iter()
                    .any(|track| track["type"].as_str() == Some("sub"))
            });
        let flag = if select { "select" } else { "auto" };
        if prepared.is_some() {
            let title = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path);
            self.mpv.command(&["sub-add", &source, flag, title])?;
        } else {
            self.mpv.command(&["sub-add", &source, flag])?;
        }
        if let Some(file) = prepared {
            // libmpv may seek or reopen an external track after loading it.
            self.caption_files.push(file);
        }
        if explicit && let Some(id) = self.mpv.get("current-tracks/sub/id").as_i64() {
            self.subtitles.select(&self.mpv, id)?;
        }
        Ok(())
    }

    fn start_kate(&mut self, path: PathBuf, explicit: bool) -> Result<(), String> {
        self.kate_job = None;
        self.kate_serial = self.kate_serial.wrapping_add(1);
        let id = self.kate_serial;
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let tx = self.tx.clone();
        let worker = thread::Builder::new()
            .name("coffee-kate-captions".into())
            .spawn(move || {
                let result = kate::prepare(&path, &stop);
                let _ = tx.send(Input::KateReady(id, explicit, result));
            })
            .map_err(|error| error.to_string())?;
        self.kate_job = Some(KateJob {
            id,
            cancelled,
            worker: Some(worker),
        });
        Ok(())
    }

    fn browse_network(&mut self, target: Option<upnp::Target>) -> Result<(), String> {
        if let Some(upnp::Target::Media(url)) = target {
            self.menu = None;
            self.open_files([url.to_string()], OpenMode::Play);
            return Ok(());
        }
        self.menu = Some(Menu::Network);
        self.focus = None;
        self.focus_after_scroll = None;
        let browser = &mut self.network_browser;
        browser.request = browser.request.wrapping_add(1);
        let id = browser.request;
        let tx = self.tx.clone();
        thread::Builder::new()
            .name("coffee-upnp".into())
            .spawn({
                let target = target.clone();
                move || {
                    let result = target.map_or_else(upnp::discover, upnp::open);
                    let _ = tx.send(Input::NetworkReady(id, result));
                }
            })
            .map_err(|error| error.to_string())?;
        if target.is_none() {
            browser.parents.clear();
            browser.items.clear();
        } else {
            browser.parents.push(std::mem::take(&mut browser.items));
        }
        browser.status.clear();
        browser.busy = true;
        self.scroll = 0;
        Ok(())
    }

    fn network_back(&mut self) {
        let browser = &mut self.network_browser;
        browser.request = browser.request.wrapping_add(1);
        browser.busy = false;
        browser.status.clear();
        if let Some(parent) = browser.parents.pop() {
            browser.items = parent;
            self.scroll = 0;
            self.focus = None;
        } else {
            self.panel(Menu::Open);
        }
    }

    fn action(&mut self, action: Action) {
        self.hovered = Instant::now();
        if self.editor.is_some()
            && !matches!(action, Action::PhotoEdit(_) | Action::Escape | Action::Quit)
        {
            return;
        }
        let result = match action {
            Action::EditPhoto => self.open_photo_editor(),
            Action::EditVideo => self.open_video_editor(),
            Action::CopyPhoto => self.copy_photo(),
            Action::PhotoEdit(edit) => self.edit_photo(edit),
            Action::Update => {
                self.start_update();
                return;
            }
            Action::Menu(menu) => {
                self.panel(menu);
                return;
            }
            Action::OpenDevice(url) => {
                self.menu = None;
                self.open_files([url.to_owned()], OpenMode::Play);
                return;
            }
            Action::ScanNetwork => self.browse_network(None),
            Action::BrowseNetwork(index) => {
                if let Some(item) = self.network_browser.items.get(index) {
                    self.browse_network(Some(item.target.clone()))
                } else {
                    Ok(())
                }
            }
            Action::BackNetwork => {
                self.network_back();
                return;
            }
            Action::Escape => {
                self.focus = None;
                self.keyboard_mode = false;
                if self.menu == Some(Menu::Network) {
                    self.network_back();
                    return;
                }
                if let Some(editor) = &mut self.editor {
                    if !self.picker && !editor.saving {
                        if editor.confirm_close {
                            editor.confirm_close = false;
                        } else if !editor.cancel_crop()
                            && let Err(error) = self.edit_photo(Edit::Close)
                        {
                            self.note(error);
                        }
                    }
                    return;
                }
                if self.opening.is_some() && self.menu.is_none() && self.stream.is_none() {
                    if let Err(error) = self.cancel_open() {
                        self.note(error);
                    }
                    return;
                }
                if self.live.is_some() && self.menu.is_none() && self.stream.is_none() {
                    self.finish_live(true);
                    return;
                }
                if self.slideshow.is_some() {
                    self.stop_slideshow();
                    return;
                }
                if matches!(self.menu, Some(Menu::SubtitleEncoding | Menu::SubtitleFont)) {
                    self.menu = Some(Menu::Subtitles);
                    self.scroll = 0;
                    return;
                }
                if matches!(
                    self.menu,
                    Some(Menu::Decoder | Menu::Rendering | Menu::Mapping)
                ) {
                    self.menu = Some(Menu::Playback);
                    self.scroll = 0;
                    return;
                }
                if matches!(
                    self.menu,
                    Some(Menu::SlideshowTransition | Menu::SlideshowTime)
                ) {
                    self.panel(Menu::Slideshow);
                    return;
                }
                if self.menu == Some(Menu::HistoryItem) {
                    self.panel(Menu::Continue);
                    return;
                }
                if self.menu.take().is_some() {
                    return;
                }
                if self.timing.fullscreen {
                    self.mpv.set("fullscreen", "no")
                } else {
                    Ok(())
                }
            }
            Action::ClickStage => {
                if self.menu.take().is_some()
                    || self.media.kind == Kind::Empty
                    || self.media.kind == Kind::Image
                {
                    return;
                }
                if let Some(seconds) = self.resume_offer() {
                    self.resume_playback(seconds)
                } else {
                    self.mpv.command(&["cycle", "pause"])
                }
            }
            Action::DragWindow | Action::ClickBar => {
                self.menu = None;
                Ok(())
            }
            Action::OpenContainingFolder => {
                self.menu = None;
                self.media.containing_folder().map_or(Ok(()), |folder| {
                    platform::open_target(folder.as_os_str())
                        .map_err(|e| format!("Couldn’t open the containing folder: {e}"))
                })
            }
            Action::OpenPhotoWith => {
                let path = if self.menu == Some(Menu::Context) {
                    self.context_gallery_photo
                        .and_then(|index| self.gallery.as_ref()?.file(index))
                        .map(Path::to_path_buf)
                } else {
                    None
                };
                self.menu = None;
                let path = path.unwrap_or_else(|| PathBuf::from(&self.media.path));
                if self.media.kind != Kind::Image || self.picker || !path.is_absolute() {
                    return;
                }
                self.picker = true;
                let tx = self.tx.clone();
                thread::spawn(move || {
                    let _ = tx.send(Input::PhotoAppOpened(platform::open_photo_with(&path)));
                });
                Ok(())
            }
            Action::GallerySelect(index) => {
                if self.menu.take().is_some() {
                    return;
                }
                if let Some(path) = self
                    .gallery
                    .as_ref()
                    .and_then(|gallery| gallery.file(index))
                {
                    let path = path.to_string_lossy().into_owned();
                    if self.live.is_none() && self.photo_switch.is_none() && self.media.path == path
                    {
                        return;
                    }
                    self.select_photo(path)
                } else {
                    Ok(())
                }
            }
            Action::GalleryScroll(by) => {
                if self.menu.is_none()
                    && let Some(gallery) = &mut self.gallery
                {
                    gallery.scroll(by);
                }
                Ok(())
            }
            Action::GalleryResize => Ok(()),
            Action::ShowInPlaylist => {
                self.refresh_media();
                self.menu = Some(Menu::Playlist);
                // Starting at the active item keeps it visible even when
                // the window is only tall enough for a single playlist row.
                self.scroll = self.media.index.unwrap_or(0);
                return;
            }
            Action::OpenFiles
            | Action::OpenGallery
            | Action::AddFiles
            | Action::OpenSubtitles
            | Action::Save
            | Action::Load => {
                let picker = match action {
                    Action::OpenFiles => Picker::Files,
                    Action::OpenGallery => Picker::Gallery,
                    Action::AddFiles => Picker::Add,
                    Action::OpenSubtitles => Picker::Subtitles,
                    Action::Save => Picker::Save,
                    _ => Picker::Load,
                };
                self.menu = None;
                self.choose(picker);
                return;
            }
            Action::OpenStream => {
                self.menu = None;
                self.stream_dialog(false)
            }
            Action::SubmitStream => self.submit_stream(),
            Action::CancelStream => self.stream_dialog(true),
            Action::RecallStream(index) => {
                self.recall_stream(index);
                Ok(())
            }
            Action::CancelOpen => self.cancel_open(),
            Action::DismissFailure => {
                self.failure = None;
                Ok(())
            }
            Action::RetryFailure => self.retry_failed(),
            Action::SkipFailure => self.skip_failed(),
            Action::LocateFailure => {
                if let Some(failed) = &self.failure {
                    self.begin_locate(failed.source.clone(), Some(failed.id), true);
                }
                Ok(())
            }
            Action::ResumeSaved(source) => self.open_bookmark(source, true),
            Action::RestartSaved(source) => self.open_bookmark(source, false),
            Action::HistoryDetails(source) => {
                self.history_detail = Some(source);
                self.panel(Menu::HistoryItem);
                Ok(())
            }
            Action::RemoveSaved(source) => {
                // Do not recreate the bookmark while this same item is still open.
                if self.media.path == source
                    || fs::canonicalize(&self.media.path)
                        .is_ok_and(|path| path == Path::new(&source))
                {
                    self.watch = None;
                }
                self.history.remove(&source);
                self.save_history(None);
                self.panel(Menu::Continue);
                Ok(())
            }
            Action::LocateSaved(source) => {
                self.begin_locate(source, None, true);
                Ok(())
            }
            Action::ScrollStream(offset) => {
                if let Some(input) = &mut self.stream {
                    input.history_offset = offset;
                }
                Ok(())
            }
            Action::Resume(seconds) => self.resume_playback(seconds),
            Action::StartOver => self.start_over(),
            Action::Chapter(seconds) => {
                self.menu = None;
                self.focus = None;
                self.playback_health.interrupt();
                let choosing_resume = self.resume_offer().is_some();
                self.seek_exact(seconds).and_then(|()| {
                    if let Some(watch) = &mut self.watch {
                        watch.choose(Some(seconds));
                    }
                    if self.timing.paused && choosing_resume {
                        let _ = self.mpv.set("pause", "no");
                    }
                    Ok(())
                })
            }
            Action::Play if self.media.kind == Kind::Video || self.media.kind == Kind::Music => {
                if self.menu == Some(Menu::Context) {
                    self.menu = None;
                }
                if let Some(seconds) = self.resume_offer() {
                    self.resume_playback(seconds)
                } else {
                    self.mpv.command(&["cycle", "pause"])
                }
            }
            Action::Play => Ok(()),
            Action::Previous => {
                self.next(-1);
                return;
            }
            Action::LivePhoto => self.live_photo(),
            Action::StartPreparation => self.start_preparation(),
            Action::PrepareInCache => self.prepare_in_cache(),
            Action::CancelPreparation => {
                if let Some(job) = &self.prepare_job {
                    job.cancel();
                }
                Ok(())
            }
            Action::PlayPrepared => self.play_prepared(),
            Action::PlayOriginal => self.play_original(),
            Action::PhotoZoom(zoom) => {
                if self.zoom != zoom || self.photo_zoom_steps != 0 {
                    self.photo_drag = None;
                    self.set_photo_pan([0.0; 2]);
                    if self.photo_zoom_steps != 0 {
                        let _ = self.mpv.set("file-local-options/video-zoom", "0");
                        self.photo_zoom_steps = 0;
                    }
                }
                self.zoom = zoom;
                self.mpv.photo_zoom(zoom, self.media.kind == Kind::Image)
            }
            Action::SlideshowMusic => {
                self.choose(Picker::SlideshowMusic);
                return;
            }
            Action::ClearSlideshowMusic => {
                self.slideshow_music = None;
                Ok(())
            }
            Action::SlideshowTransition(transition) => {
                self.update_slideshow_settings(slideshow::Settings {
                    transition,
                    ..self.slideshow_settings
                })
            }
            Action::SlideshowTime(seconds) => self.update_slideshow_settings(slideshow::Settings {
                seconds,
                ..self.slideshow_settings
            }),
            Action::StartSlideshow => self.start_slideshow(),
            Action::StopSlideshow => {
                self.stop_slideshow();
                Ok(())
            }
            Action::Next => {
                self.next(1);
                return;
            }
            Action::Skip(seconds) => {
                if self.media.kind == Kind::Image {
                    self.next(seconds.signum());
                    return;
                }
                if self.media.kind == Kind::Empty
                    || !self.timing.seekable
                    || self.resume_offer().is_some()
                {
                    return;
                }
                self.playback_health.interrupt();
                self.mpv.command(&[
                    "seek",
                    &seconds.to_string(),
                    if self.timing.reverse {
                        "relative+exact"
                    } else {
                        "relative"
                    },
                ])
            }
            Action::Seek(part) => {
                if self.resume_offer().is_some() {
                    return;
                }
                if let Some(watch) = &mut self.watch {
                    watch.choose(None);
                }
                self.playback_health.interrupt();
                self.mpv
                    .command(&["seek", &(part * 100.0).to_string(), "absolute-percent"])
            }
            Action::Repeat => {
                if matches!(self.media.kind, Kind::Video | Kind::Music) && self.live.is_none() {
                    let mode = RepeatMode::read(&self.mpv).next();
                    mode.apply(&self.mpv).map(|()| {
                        self.timing.repeat = mode;
                        self.note(mode.label());
                    })
                } else {
                    Ok(())
                }
            }
            Action::Mute => {
                let audio = self.audio_controls();
                if audio.get("volume").as_f64() == Some(0.0) {
                    audio
                        .set("volume", &self.last_volume.to_string())
                        .and_then(|()| audio.set("mute", "no"))
                } else {
                    audio.command(&["cycle", "mute"])
                }
            }
            Action::Volume(delta) => {
                if self.menu.is_some() {
                    self.scroll = self
                        .scroll
                        .saturating_add_signed(-(delta.signum() as isize));
                    return;
                }
                self.audio_controls()
                    .command(&["add", "volume", &delta.to_string()])
            }
            Action::SetVolume(percent) => self
                .audio_controls()
                .set("volume", &percent.to_string())
                .and_then(|()| self.audio_controls().set("mute", "no"))
                .map(|()| {
                    if percent > 0 {
                        self.last_volume = f64::from(percent);
                    }
                }),
            Action::ToggleSubtitles => {
                self.subtitles.toggle();
                Ok(())
            }
            Action::SubtitleDirection(direction) => {
                self.subtitles.set_direction(direction);
                Ok(())
            }
            Action::SubtitleEncoding(encoding) => {
                self.menu = Some(Menu::Subtitles);
                self.scroll = 0;
                self.subtitles.set_encoding(&self.mpv, encoding)
            }
            Action::SubtitleFont(index) => {
                let font = match index {
                    None => None,
                    Some(i) => match &self.fonts {
                        fonts::Catalog::Ready(names) => {
                            let Some(family) = names.get(i) else { return };
                            Some(family.as_str())
                        }
                        _ => return,
                    },
                };
                self.menu = Some(Menu::Subtitles);
                self.scroll = 0;
                self.subtitles.set_font(&self.mpv, font)
            }
            Action::Audio(id) => self.mpv.set("aid", &id.to_string()),
            Action::Subtitles(id) => self.subtitles.select(&self.mpv, id),
            Action::Speed(step) => self.step_playback_speed(step),
            Action::Delay(track, step) => self.adjust_delay(track, step),
            Action::PictureStep(control, step) => {
                if let Some(settings) = self.picture.step(control, step) {
                    self.adjust_picture(settings)
                } else {
                    Ok(())
                }
            }
            Action::ResetPicture => self.adjust_picture(picture::Settings::default()),
            Action::Quality(bitrate) => {
                if self.quality == bitrate || !self.media.hls {
                    return;
                }
                let position = self
                    .resume_offer()
                    .or_else(|| self.timing.resume_supported.then_some(self.timing.position));
                let paused = self.timing.paused;
                let result = self.mpv.set("hls-bitrate", bitrate);
                result.and_then(|()| {
                    self.quality = bitrate;
                    self.menu = None;
                    self.focus = None;
                    if let Some(index) = self.media.index {
                        self.reload_index(index, position, paused)
                    } else {
                        Ok(())
                    }
                })
            }
            Action::Hdr(mode) => self
                .tone_renderer
                .update(&self.mpv, None, self.mapping)
                .and_then(|()| mode.apply(&self.mpv))
                .map(|()| {
                    self.hdr = mode;
                    // The renderer will report its new target after a redraw.
                    self.media.tone_signal = None;
                }),
            Action::CustomMapping(enabled) => {
                self.mapping.custom = enabled;
                self.update_tone_mapping()
            }
            Action::MappingStep(setting, step) => {
                if let Some(next) = self.mapping.step(setting, step) {
                    self.mapping = next;
                }
                self.update_tone_mapping()
            }
            Action::ResetMapping => {
                self.mapping = tone_mapping::Controls::default();
                self.update_tone_mapping()
            }
            Action::Decode(choice) => {
                if self.timing.reverse {
                    self.note("Switch to forward playback to change the video decoder.");
                    return;
                }
                if self.decoder == choice && env::var_os("KAHVE_HWDEC").is_none() {
                    return;
                }
                self.devices.apply(&self.mpv, choice).map(|()| {
                    self.decoder = choice;
                    if let Err(error) = self.devices.save(choice) {
                        self.note(format!("Couldn’t save decoder preference: {error}"));
                    }
                })
            }
            Action::Render(mode) => {
                self.render_mode = mode;
                self.update_render_profile()
            }
            Action::Fullscreen => {
                self.menu = None;
                if self.slideshow.is_some() {
                    self.stop_slideshow();
                    Ok(())
                } else {
                    self.mpv.command(&["cycle", "fullscreen"])
                }
            }
            Action::Minimize => self.mpv.set("window-minimized", "yes"),
            Action::Maximize => self.mpv.command(&["cycle", "window-maximized"]),
            Action::Quit => {
                if self.editor.as_ref().is_some_and(|editor| editor.saving) {
                    self.note("Wait for the copy to finish saving.");
                    return;
                }
                if self.watch.is_some() {
                    self.save_history(self.mpv.playback_position());
                }
                self.mpv.command(&["quit"])
            }
            Action::Clear => {
                self.stop_slideshow();
                self.photo_switch = None;
                self.opening = None;
                self.failure = None;
                self.restore = None;
                let _ = self.mpv.command(&["playlist-clear"]);
                self.mpv.command(&["stop"])
            }
            Action::Jump(index) => self.play_index(index),
            Action::Remove(index) => {
                let id = self.mpv.get(&format!("playlist/{index}/id")).as_i64();
                self.mpv
                    .command(&["playlist-remove", &index.to_string()])
                    .map(|()| {
                        if self
                            .opening
                            .as_ref()
                            .is_some_and(|opening| Some(opening.id) == id)
                        {
                            self.opening = None;
                        }
                    })
            }
            Action::Scroll(delta) => {
                self.scroll = self.scroll.saturating_add_signed(delta as isize);
                self.focus = None;
                return;
            }
            Action::Link(url) => {
                let _ = platform::open_target(std::ffi::OsStr::new(url));
                return;
            }
        };
        if let Err(error) = result {
            self.note(error);
        }
    }

    fn finish_single_click(&mut self) {
        if self
            .pending_click
            .take()
            .is_some_and(|click| click.area == ClickArea::Video)
            && self.menu.is_none()
        {
            self.action(Action::ClickStage);
        }
    }

    fn click(&mut self, action: Action, point: (i32, i32)) {
        self.keyboard_mode = false;
        self.focus = None;
        self.focus_after_scroll = None;
        if action == Action::ClickStage && self.disc_navigation_active() {
            self.pending_click = None;
            let _ = self.mpv.command(&["discnav", "mouse-click"]);
            return;
        }
        let area = match action {
            Action::ClickStage if matches!(self.media.kind, Kind::Video | Kind::Image) => {
                Some(ClickArea::Video)
            }
            Action::DragWindow if !self.timing.fullscreen => Some(ClickArea::TopBar),
            Action::ClickBar if !self.timing.fullscreen => Some(ClickArea::BottomBar),
            _ => None,
        };
        if let Some(area) = area.filter(|_| self.menu.is_none()) {
            let now = Instant::now();
            if self
                .pending_click
                .as_ref()
                .is_some_and(|click| click.matches(area, point, now))
            {
                self.pending_click = None;
                self.action(if area == ClickArea::Video {
                    Action::Fullscreen
                } else {
                    Action::Maximize
                });
            } else {
                self.finish_single_click();
                self.pending_click = Some(PendingClick {
                    area,
                    point,
                    at: now,
                });
            }
        } else {
            self.pending_click = None;
            self.action(action);
        }
    }

    fn disc_navigation_active(&self) -> bool {
        self.menu.is_none()
            && self.stream.is_none()
            && !self.picker
            && self.mpv.get("disc-menu-active").as_bool() == Some(true)
    }

    fn maybe_drag_window(&mut self, mouse: Option<(i32, i32)>) {
        let (Some(origin), Some(point)) = (self.drag_origin, mouse) else {
            return;
        };
        if origin.0.abs_diff(point.0).max(origin.1.abs_diff(point.1)) < 5 {
            return;
        }
        // The compositor needs the pressed button's serial. Wait for motion
        // rather than grabbing it on press (which consumes a stationary click).
        self.drag_origin = None;
        self.pressed = None;
        self.pending_click = None;
        self.menu = None;
        let _ = self.mpv.command(&["begin-vo-dragging"]);
    }

    fn dragging_volume(&self) -> bool {
        matches!(self.pressed, Some(Action::SetVolume(_)))
    }

    fn drag_volume_to(&mut self, mouse: Option<(i32, i32)>) {
        let Some(Action::SetVolume(last)) = self.pressed else {
            return;
        };
        if let Some(percent) = mouse.and_then(|point| self.frame.as_ref()?.volume_at(point, true))
            && percent != last
        {
            self.pressed = Some(Action::SetVolume(percent));
            self.action(Action::SetVolume(percent));
        }
    }

    fn set_photo_pan(&mut self, position: [f64; 2]) {
        for (i, key) in ["video-pan-x", "video-pan-y"].into_iter().enumerate() {
            if position[i] != self.photo_pan[i]
                && self
                    .mpv
                    .set(
                        &format!("file-local-options/{key}"),
                        &position[i].to_string(),
                    )
                    .is_ok()
            {
                self.photo_pan[i] = position[i];
            }
        }
    }

    fn drag_photo_to(&mut self, mouse: Option<(i32, i32)>) {
        let (Some(drag), Some(point)) = (&mut self.photo_drag, mouse) else {
            return;
        };
        let delta = [
            f64::from(point.0) - f64::from(drag.origin.0),
            f64::from(point.1) - f64::from(drag.origin.1),
        ];
        if !drag.moved && delta[0].abs().max(delta[1].abs()) < 5.0 {
            return;
        }
        drag.moved = true;
        self.pending_click = None;
        let position = drag.bounds.drag(drag.position, delta);
        self.set_photo_pan(position);
    }

    fn wheel_photo(&mut self, direction: i32) -> bool {
        if self.media.kind != Kind::Image || self.menu.is_some() || self.stream.is_some() {
            return false;
        }
        let Some(point) = mouse_position(&self.mpv) else {
            return true;
        };
        if let Some(editor) = &mut self.editor {
            if !self.picker
                && let Some(view) = self.frame.as_ref().and_then(|frame| frame.edit_bounds)
            {
                editor.zoom_at(point, view, direction);
            }
            return true;
        }
        if self.picker
            || self.photo_switch.is_some()
            || self.photo_drag.is_some()
            || self.photo_transition.is_some()
            || self
                .frame
                .as_ref()
                .is_none_or(|frame| frame.at(point) != Action::ClickStage)
        {
            return true;
        }
        let lower = if self.zoom == PhotoZoom::Fit { 0 } else { -15 };
        let steps = (self.photo_zoom_steps + direction).clamp(lower, 20);
        if steps != self.photo_zoom_steps {
            let factor = (f64::from(steps - self.photo_zoom_steps) / 5.0).exp2();
            let cursor = [f64::from(point.0), f64::from(point.1)];
            let pan = self
                .timing
                .pan_bounds
                .zoom_at(self.photo_pan, cursor, factor);
            match self.mpv.set(
                "file-local-options/video-zoom",
                &(f64::from(steps) / 5.0).to_string(),
            ) {
                Ok(()) => {
                    self.photo_zoom_steps = steps;
                    self.set_photo_pan(pan);
                }
                Err(error) => self.note(error),
            }
        }
        true
    }

    fn draw_pan_cursor(&mut self, frame: &mut ui::Frame) {
        let grabbing =
            self.photo_drag.is_some() || self.editor.as_ref().is_some_and(Editor::panning);
        let point = self.timing.mouse.filter(|&point| {
            if let Some(editor) = &self.editor {
                return !self.picker
                    && (editor.panning()
                        || frame
                            .edit_bounds
                            .is_some_and(|view| editor.can_pan(point, view)));
            }
            self.media.kind == Kind::Image
                && self.photo_switch.is_none()
                && self.menu.is_none()
                && self.stream.is_none()
                && !self.picker
                && (self.photo_drag.is_some()
                    || (self.timing.pan_bounds.can_pan() && frame.at(point) == Action::ClickStage))
        });
        if point.is_some() != self.hand_cursor {
            let value = if point.is_some() { "always" } else { "3000" };
            if self.mpv.set("cursor-autohide", value).is_ok() {
                self.hand_cursor = point.is_some();
            }
        }
        if self.hand_cursor
            && let Some(point) = point
        {
            frame.hand_cursor(point, grabbing);
        }
    }

    fn pointer(&mut self, event: PointerEvent) {
        self.hovered = Instant::now();
        let mouse = mouse_position(&self.mpv);
        let target = mouse.map(|point| {
            self.frame
                .as_ref()
                .map_or(Action::ClickStage, |f| f.at(point))
        });
        if let Some(editor) = &mut self.editor {
            let point = mouse.zip(self.frame.as_ref().and_then(|frame| frame.edit_bounds));
            match event {
                PointerEvent::Down => {
                    self.pending_click = None;
                    if target == Some(Action::ClickStage)
                        && !self.picker
                        && point.is_some_and(|(point, bounds)| editor.begin(point, bounds))
                    {
                        self.focus = None;
                        self.pressed = None;
                    } else {
                        self.pressed = target;
                    }
                }
                PointerEvent::Up if editor.dragging() => {
                    if let Some((point, bounds)) = point {
                        editor.drag(point, bounds);
                    }
                    editor.finish_drag();
                    self.pressed = None;
                }
                PointerEvent::Up => {
                    if let Some(down @ Action::PhotoEdit(_)) = self.pressed.take()
                        && target == Some(down.clone())
                        && let Some(point) = mouse
                    {
                        self.click(down, point);
                    }
                }
                PointerEvent::Click => {
                    if let (Some(action @ Action::PhotoEdit(_)), Some(point)) = (target, mouse) {
                        self.click(action, point);
                    }
                }
                PointerEvent::Cancel => {
                    self.pressed = None;
                    editor.finish_drag();
                }
            }
            return;
        }
        match event {
            PointerEvent::Down => {
                self.photo_drag = None;
                match target {
                    Some(Action::GalleryResize) if self.menu.is_none() => {
                        if let (Some(frame), Some(gallery), Some(point)) =
                            (&self.frame, &mut self.gallery, mouse)
                        {
                            let height = ui::filmstrip_height(frame.resolution(), gallery.height);
                            gallery.begin_resize(frame.logical_y(point), height);
                        }
                        self.pending_click = None;
                        self.pressed = None;
                    }
                    Some(action @ Action::SetVolume(_)) => {
                        self.pending_click = None;
                        self.pressed = Some(action.clone());
                        self.action(action);
                    }
                    Some(Action::ClickStage)
                        if self.media.kind == Kind::Image
                            && self.timing.pan_bounds.can_pan()
                            && self.photo_switch.is_none()
                            && self.menu.is_none()
                            && self.stream.is_none() =>
                    {
                        self.drag_origin = None;
                        self.photo_drag = mouse.map(|origin| PhotoDrag {
                            origin,
                            bounds: self.timing.pan_bounds,
                            position: self.photo_pan,
                            moved: false,
                        });
                        self.pressed = Some(Action::ClickStage);
                    }
                    _ => {
                        self.drag_origin =
                            if target == Some(Action::DragWindow) && !self.timing.fullscreen {
                                mouse
                            } else {
                                None
                            };
                        self.pressed = target;
                    }
                }
            }
            PointerEvent::Up => {
                self.drag_origin = None;
                if self
                    .gallery
                    .as_mut()
                    .is_some_and(gallery::Gallery::end_resize)
                {
                    self.pressed = None;
                    return;
                }
                self.drag_photo_to(mouse);
                if self.photo_drag.take().is_some_and(|drag| drag.moved) {
                    self.pressed = None;
                    if let Some(slideshow) = &mut self.slideshow
                        && slideshow.next.is_some()
                    {
                        slideshow.next = Some(Instant::now() + self.slideshow_settings.interval());
                    }
                    return;
                }
                if self.dragging_volume() {
                    self.drag_volume_to(mouse);
                    self.pressed = None;
                } else if let (Some(down), Some(up), Some(point)) =
                    (self.pressed.take(), target, mouse)
                    && (down == up || matches!((&down, &up), (Action::Seek(_), Action::Seek(_))))
                {
                    self.click(up, point);
                }
            }
            PointerEvent::Click => {
                if let (Some(action), Some(point)) = (target, mouse) {
                    self.click(action, point);
                }
            }
            PointerEvent::Cancel => {
                if let Some(gallery) = &mut self.gallery {
                    gallery.end_resize();
                }
                self.pressed = None;
                self.drag_origin = None;
                self.photo_drag = None;
            }
        }
    }

    fn handle_event(&mut self, event: Event, metadata: &mut Instant) -> bool {
        match event {
            Event::Shutdown => return false,
            Event::Start(id) => {
                self.kate_job = None;
                self.caption_files.clear();
                if self.live.as_ref().is_some_and(|live| live.clip_id == id) {
                    self.active_file = Some(id);
                    self.photo_drag = None;
                    self.pending_click = None;
                    return true;
                }
                self.video_inspection = None;
                if self.editor.is_some() {
                    self.close_editor(false);
                }
                self.tone_ready = false;
                if let Err(error) = self.update_tone_mapping() {
                    self.note(error);
                }
                self.active_file = Some(id);
                self.stream_progress = None;
                self.reported_stream_end = None;
                let known_index = self.queue_snapshot.index(id).filter(|index| {
                    self.mpv.get(&format!("playlist/{index}/id")).as_i64() == Some(id)
                });
                self.active_source = known_index
                    .or_else(|| QueueSnapshot::read(&self.mpv).index(id))
                    .and_then(|index| {
                        self.mpv
                            .get(&format!("playlist/{index}/filename"))
                            .as_str()
                            .map(str::to_owned)
                    })
                    .or_else(|| self.mpv.get("path").as_str().map(str::to_owned))
                    .map(|source| (id, source));
                self.chapters.clear();
                if self.opening.is_none()
                    && self.playback.is_some()
                    && self.cancelled_open != Some(id)
                {
                    self.opening = Some(Opening {
                        id,
                        since: Instant::now(),
                    });
                }
                self.watch = None;
                self.reverse_hwdec = None;
                self.seek_preview.source(&self.mpv, None);
                self.prepare_target = None;
                self.playback_health = prepare::PlaybackHealth::default();
                self.prepare_job = None;
                self.prepared_track = None;
                if self.menu == Some(Menu::Prepare) {
                    self.menu = None;
                }
                self.photo_drag = None;
                if self.live_restoring != Some(id) {
                    self.live_restoring = None;
                    self.photo_pan = [0.0; 2];
                    self.photo_zoom_steps = 0;
                }
                if self
                    .photo_transition
                    .as_ref()
                    .is_some_and(|animation| animation.target != id)
                    && QueueSnapshot::read(&self.mpv).current == Some(id)
                {
                    self.clear_photo_transition();
                }
                if self.live.as_ref().is_some_and(|live| live.clip_id != id) {
                    self.finish_live(false);
                }
                self.pending_click = None;
                self.refresh_media();
                *metadata = Instant::now();
                self.hovered = Instant::now();
            }
            Event::Loaded => {
                if self
                    .live
                    .as_ref()
                    .is_some_and(|live| Some(live.clip_id) == self.active_file)
                {
                    self.restore_live_framing();
                    return true;
                }
                if let Some((target, _)) = self.photo_switch {
                    if self.active_file != Some(target) {
                        return true;
                    }
                    self.photo_switch = None;
                }
                if self
                    .live_restoring
                    .take()
                    .is_some_and(|id| self.active_file == Some(id))
                {
                    self.restore_live_framing();
                }
                self.pending_click = None;
                self.tone_ready = true;
                self.refresh_media();
                if self.timing.resume_supported
                    || matches!(self.media.kind, Kind::Video | Kind::Music)
                {
                    self.chapters = Chapter::read(&self.mpv);
                }
                let source = Path::new(&self.media.path);
                if self.media.kind == Kind::Video
                    && kate::has_captions(source)
                    && let Err(error) = self.start_kate(source.to_path_buf(), false)
                {
                    self.note(format!("Couldn’t add Kate captions: {error}"));
                }
                if self
                    .failure
                    .as_ref()
                    .is_some_and(|failure| Some(failure.id) == self.active_file)
                {
                    self.failure = None;
                }
                if self.playback.is_some()
                    && self.live.is_none()
                    && matches!(self.media.kind, Kind::Video | Kind::Music)
                {
                    self.watch = self.history.watch(&self.media.path);
                    if let Some(watch) = &mut self.watch {
                        watch.title(&self.media.track);
                    }
                    let duration = self.mpv.get("duration").as_f64().unwrap_or_default();
                    let seekable = self.mpv.fully_seekable() && duration > 0.0;
                    let restoration = self
                        .restore
                        .take()
                        .filter(|restore| Some(restore.id) == self.active_file);
                    if let Some(restore) = restoration {
                        let position = restore
                            .position
                            .filter(|&position| seekable && position < duration);
                        let result = position.map_or(Ok(()), |position| self.seek_exact(position));
                        match result {
                            Ok(()) => {
                                if let Some(watch) = &mut self.watch {
                                    if restore.start_over
                                        || (seekable
                                            && restore.position.is_some()
                                            && position.is_none())
                                    {
                                        self.history.start_over(watch);
                                    } else if position.is_some() {
                                        watch.choose(position);
                                    }
                                }
                                let choose = self.watch.as_ref().is_some_and(|watch| {
                                    seekable && watch.offer(duration).is_some()
                                });
                                let _ = self.mpv.set(
                                    "pause",
                                    if choose || restore.paused {
                                        "yes"
                                    } else {
                                        "no"
                                    },
                                );
                            }
                            Err(error) => self
                                .note(format!("Couldn’t restore the previous position: {error}")),
                        }
                    } else if let Some(watch) = &mut self.watch
                        && seekable
                    {
                        if watch.offer(duration).is_some() {
                            let _ = self.mpv.set("pause", "yes");
                        } else if watch.awaiting_choice() {
                            // The file at this path is now shorter than the bookmark.
                            self.history.start_over(watch);
                        }
                    }
                    self.save_history(None);
                }
                self.preview_original();
                if self.media.kind == Kind::Video && self.live.is_none() {
                    let av1 = self.mpv.get("current-tracks/video/codec").as_str() == Some("av1");
                    self.prepare_target = library::normalize(&self.media.path).and_then(|path| {
                        prepare::Target::local(
                            &path,
                            self.media.source_range.starts_with("HDR"),
                            av1,
                        )
                    });
                }
                if self.playback.is_none() && self.live.is_none() {
                    self.prepare_photos();
                    if self.photos.is_none() {
                        self.stop_slideshow();
                        if self.menu.is_some_and(Menu::is_slideshow) {
                            self.menu = None;
                        }
                    }
                }
                *metadata = Instant::now();
                self.hovered = Instant::now();
            }
            Event::Unloading(sample) => {
                if let Some(sample) = &sample
                    && let Some((id, source)) = &self.active_source
                    && is_stream(source)
                    && sample.seconds > 0.0
                    && sample.duration > 0.0
                {
                    self.stream_progress = Some(StreamProgress {
                        id: *id,
                        position: sample.seconds,
                        duration: sample.duration,
                    });
                }
                self.save_history(sample);
            }
            Event::End { id, eof, error } => {
                if let Some(gallery) = &mut self.gallery {
                    gallery.start_rendering();
                }
                if self
                    .opening
                    .as_ref()
                    .is_some_and(|opening| opening.id == id)
                {
                    self.opening = None;
                }
                let source = self
                    .active_source
                    .as_ref()
                    .filter(|(active, _)| *active == id)
                    .map(|(_, source)| source.clone())
                    .unwrap_or_default();
                let progress = self
                    .stream_progress
                    .as_ref()
                    .filter(|progress| progress.id == id);
                let interrupted = eof
                    && progress.is_some_and(|progress| progress.position + 2.0 < progress.duration);
                let stream_position = progress.map(|progress| progress.position);
                if self.active_file == Some(id) {
                    if let Some(watch) = self.watch.take()
                        && eof
                        && !interrupted
                        && !watch.awaiting_choice()
                    {
                        self.history.finish(&watch);
                        self.save_history(None);
                    }
                }
                if self.cancelled_open == Some(id) {
                    self.cancelled_open = None;
                    return true;
                }
                if (eof || error.is_some())
                    && self.live.as_ref().is_some_and(|live| live.clip_id == id)
                {
                    self.finish_live(true);
                    if let Some(error) = error {
                        self.note(format!("Couldn’t play the Live clip: {error}"));
                    }
                    return true;
                }
                if let Some(error) = error.or_else(|| {
                    interrupted.then(|| "Connection ended before the end of the video.".into())
                }) {
                    if self.photo_switch.is_some_and(|(target, _)| target == id) {
                        self.photo_switch = None;
                        self.stop_slideshow();
                    }
                    if self
                        .photo_transition
                        .as_ref()
                        .is_some_and(|animation| animation.target == id)
                    {
                        self.clear_photo_transition();
                    }
                    let pending = self.restore.filter(|restore| restore.id == id);
                    if pending.is_some() {
                        self.restore = None;
                    }
                    let restore = pending
                        .and_then(|restore| restore.position)
                        .or(stream_position);
                    if !interrupted || self.reported_stream_end != Some(id) {
                        self.report_failure(id, source, error, interrupted, restore);
                    }
                }
                // A normal end usually precedes another Start. Polling on
                // the next frame is enough if playback actually went idle.
            }
            Event::FrameReady => {
                if let Some(gallery) = &mut self.gallery {
                    gallery.start_rendering();
                }
                if self
                    .opening
                    .as_ref()
                    .is_some_and(|opening| Some(opening.id) == self.active_file)
                {
                    self.opening = None;
                }
                if let (Some(animation), Some(id)) = (&mut self.photo_transition, self.active_file)
                {
                    animation.ready(&self.mpv, id);
                } else {
                    self.slide_visible(Instant::now());
                }
            }
            Event::Pointer(event) => self.pointer(event),
            Event::PlaylistChanged => self.playlist_changed = Some(Instant::now()),
            Event::TextInput(text) => {
                if self.menu == Some(Menu::SubtitleFont) && self.stream.is_none() {
                    self.type_font_query(&text);
                } else if let Some(input) = &mut self.stream {
                    input.insert(&text);
                }
            }
            Event::Action(name) => {
                self.pending_click = None;
                if name.starts_with("stream-") {
                    self.stream_key(&name);
                    return true;
                }
                if name.starts_with("font-") {
                    self.font_key(&name);
                    return true;
                }
                let disc_action = match name.as_str() {
                    "disc-menu" => Some("menu"),
                    "disc-popup" => Some("popup"),
                    "disc-back" | "escape" if self.disc_navigation_active() => Some("prev"),
                    "volume-up" if self.disc_navigation_active() => Some("up"),
                    "volume-down" if self.disc_navigation_active() => Some("down"),
                    "left" if self.disc_navigation_active() => Some("left"),
                    "right" if self.disc_navigation_active() => Some("right"),
                    "enter" | "space" if self.disc_navigation_active() => Some("select"),
                    _ => None,
                };
                if let Some(action) = disc_action {
                    if self.mpv.disc_menu_available() {
                        if let Err(error) = self.mpv.command(&["discnav", action]) {
                            self.note(error);
                        }
                    } else {
                        self.note("Disc menus require libmpv 0.42 or newer.".to_owned());
                    }
                    return true;
                }
                match name.as_str() {
                    "focus-next" | "focus-previous" => {
                        self.focus_step(name == "focus-previous", true);
                        return true;
                    }
                    "volume-up" | "volume-down" if self.menu.is_some() => {
                        self.focus_step(name == "volume-up", false);
                        return true;
                    }
                    "enter" | "space" if self.activate_focus() => return true,
                    "wheel-up" | "wheel-down" | "wheel-left" | "wheel-right"
                        if self.menu.is_none()
                            && self.stream.is_none()
                            && mouse_position(&self.mpv).is_some_and(|p| {
                                self.frame
                                    .as_ref()
                                    .is_some_and(|frame| frame.is_over_gallery(p))
                            }) =>
                    {
                        self.action(Action::GalleryScroll(
                            if matches!(name.as_str(), "wheel-up" | "wheel-left") {
                                -1
                            } else {
                                1
                            },
                        ));
                        return true;
                    }
                    "wheel-up" | "wheel-down"
                        if self.wheel_photo(if name == "wheel-up" { 1 } else { -1 }) =>
                    {
                        self.hovered = Instant::now();
                        return true;
                    }
                    _ => {}
                }
                let action = match name.as_str() {
                    "context" => {
                        if self.editor.is_some() || self.picker {
                            return true;
                        }
                        if let Some(point) = mouse_position(&self.mpv) {
                            self.hovered = Instant::now();
                            self.context_anchor = Some(point);
                            self.context_gallery_photo =
                                self.frame.as_ref().and_then(|frame| match frame.at(point) {
                                    Action::GallerySelect(index) => Some(index),
                                    _ => None,
                                });
                            self.menu = Some(Menu::Context);
                            self.scroll = 0;
                        }
                        return true;
                    }
                    "play" | "space" => Action::Play,
                    "left" => Action::Skip(-10),
                    "right" => Action::Skip(10),
                    "fullscreen" | "enter" => Action::Fullscreen,
                    "previous" => Action::Previous,
                    "next" => Action::Next,
                    "volume-up" | "wheel-up" => Action::Volume(5),
                    "volume-down" | "wheel-down" => Action::Volume(-5),
                    "mute" => Action::Mute,
                    "captions" => Action::ToggleSubtitles,
                    "undo-photo" if self.editor.is_some() => Action::PhotoEdit(Edit::Undo),
                    "copy-photo"
                        if self.media.kind == Kind::Image
                            && self.stream.is_none()
                            && self.menu != Some(Menu::SubtitleFont)
                            && !self.picker =>
                    {
                        if self.editor.is_some() {
                            Action::PhotoEdit(Edit::Copy)
                        } else {
                            Action::CopyPhoto
                        }
                    }
                    "open-files" => Action::OpenFiles,
                    "playlist" => Action::Menu(Menu::Playlist),
                    "chapters" => Action::Menu(Menu::Chapters),
                    "playback-settings" => Action::Menu(Menu::Playback),
                    "media-info" => Action::Menu(Menu::Info),
                    "shortcuts" => Action::Menu(Menu::Shortcuts),
                    "escape" => Action::Escape,
                    "quit" => Action::Quit,
                    _ => return true,
                };
                self.action(action);
                self.refresh_media();
                *metadata = Instant::now();
            }
            Event::Changed => {}
        }
        true
    }

    fn run(mut self) {
        let wayland = env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
        let mut last_metadata = Instant::now();
        let mut last_frame = Instant::now() - Duration::from_secs(1);
        let mut last_launch_poll = last_frame;
        let mut last_checkpoint = last_frame;
        let mut logo = branding::Overlay::default();
        #[cfg(any(windows, target_os = "linux"))]
        let mut window_id = None;
        loop {
            let interval = if self.photo_transition.is_some()
                || self.controls.active(Instant::now())
                || self.dragging_volume()
                || self.photo_drag.is_some()
                || self.editor.as_ref().is_some_and(Editor::dragging)
                || self.seek_preview.hovering()
            {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(30)
            };
            let wait = interval.saturating_sub(last_frame.elapsed());
            if let Some(event) = self.mpv.event(wait.as_secs_f64())
                && !self.handle_event(event, &mut last_metadata)
            {
                break;
            }
            while let Ok(input) = self.rx.try_recv() {
                self.receive(input);
            }
            self.play_dropped_files();
            if last_launch_poll.elapsed() >= Duration::from_millis(60) {
                last_launch_poll = Instant::now();
                if let Some(playback) = &self.playback {
                    match playback.pending() {
                        Ok(requests) => {
                            for request in requests {
                                self.receive_launch(request);
                            }
                        }
                        Err(error) => {
                            self.note(format!("Could not receive open requests: {error}"))
                        }
                    }
                }
            }
            self.sync_font_input();
            if self
                .pending_click
                .as_ref()
                .is_some_and(|click| click.at.elapsed() >= DOUBLE_CLICK)
            {
                self.finish_single_click();
            }
            if last_frame.elapsed() < interval {
                continue;
            }
            last_frame = Instant::now();
            self.check_update();
            self.tick_slideshow();
            if last_metadata.elapsed() > Duration::from_millis(250) {
                self.read_media(false);
                last_metadata = Instant::now();
            }
            if let Err(error) = self.update_tone_mapping() {
                self.note(error);
            }
            let timing = Timings::read(&self.mpv);
            if let Some(watch) = &mut self.watch
                && watch.arriving()
                && self.mpv.get("seeking").as_bool() != Some(true)
            {
                watch.settled(timing.position);
            }
            if self.opening.is_none()
                && timing.resume_supported
                && timing.position > 0.0
                && let Some((id, source)) = &self.active_source
                && is_stream(source)
            {
                self.stream_progress = Some(StreamProgress {
                    id: *id,
                    position: timing.position,
                    duration: timing.duration,
                });
            }
            // With keep-open enabled a truncated download can hit EOF
            // without raising an End event until the next file is opened.
            if timing.eof
                && self.opening.is_none()
                && let Some(progress) = &self.stream_progress
                && self.active_file == Some(progress.id)
                && self.reported_stream_end != Some(progress.id)
                && progress.position + 2.0 < progress.duration
                && let Some((_, source)) = &self.active_source
            {
                let (id, position) = (progress.id, progress.position);
                self.reported_stream_end = Some(id);
                self.report_failure(
                    id,
                    source.clone(),
                    "Connection ended before the end of the video.".into(),
                    true,
                    Some(position),
                );
            }
            if self.watch.is_some() && last_checkpoint.elapsed() >= Duration::from_secs(5) {
                last_checkpoint = Instant::now();
                self.save_history(self.mpv.playback_position());
            }
            if self.live.as_ref().is_some_and(|preview| {
                timing.eof
                    && self
                        .mpv
                        .get("playlist-current-pos")
                        .as_u64()
                        .and_then(|index| self.mpv.get(&format!("playlist/{index}/id")).as_i64())
                        == Some(preview.clip_id)
            }) {
                self.finish_live(true);
            }
            if timing.volume > 0.0 {
                self.last_volume = timing.volume;
            }
            let (w, h) = timing.dimensions;
            let resize = timing.dimensions != self.timing.dimensions;
            let backing_scale = timing.backing_scale;
            let rescale = backing_scale != self.timing.backing_scale;
            if let (Some(gallery), Some(frame), Some(point)) =
                (&mut self.gallery, &self.frame, timing.mouse)
            {
                gallery.resize_to(frame.logical_y(point));
            }
            self.update_gallery_margin((w, h), backing_scale);
            if let Some(editor) = &mut self.editor {
                if resize || rescale {
                    editor.finish_drag();
                } else if let Some((point, bounds)) = timing
                    .mouse
                    .zip(self.frame.as_ref().and_then(|frame| frame.edit_bounds))
                {
                    editor.drag(point, bounds);
                }
            }
            if timing.mouse.is_some() && timing.mouse != self.timing.mouse {
                let now = Instant::now();
                self.hovered = now;
                if let Some(slideshow) = &mut self.slideshow
                    && !resize
                    && now >= slideshow.reveal_after
                {
                    slideshow.controls_until = Some(now + SLIDE_CONTROLS_TIMEOUT);
                }
            }
            self.drag_volume_to(timing.mouse);
            if resize {
                self.photo_drag = None;
                if self.media.kind == Kind::Image && self.photo_switch.is_none() {
                    self.set_photo_pan(timing.pan_bounds.clamp(self.photo_pan));
                }
            } else {
                self.drag_photo_to(timing.mouse);
            }
            self.maybe_drag_window(timing.mouse);
            self.timing = timing;
            if w <= 0 || h <= 0 {
                continue;
            }
            if let Some(animation) = &mut self.photo_transition
                && !animation.draw(&self.mpv, (w, h), Instant::now())
            {
                let ready = animation.started();
                self.clear_photo_transition();
                if ready {
                    self.slide_visible(Instant::now());
                }
            }
            #[cfg(any(windows, target_os = "linux"))]
            if (cfg!(windows) || !wayland)
                && (resize || window_id.is_none())
                && let Some(id) = self.mpv.get("window-id").as_i64().filter(|id| *id != 0)
            {
                #[cfg(windows)]
                platform::dark_windows_frame(id);
                if window_id != Some(id) {
                    #[cfg(windows)]
                    platform::set_windows_icon(id);
                    #[cfg(target_os = "linux")]
                    let _ = branding::set_x11_icon(id as u32);
                    window_id = Some(id);
                }
            }
            let now = Instant::now();
            self.sample_playback(now);
            let show_controls = self.menu.is_some()
                || self.stream.is_some()
                || self.opening.is_some()
                || self.failure.is_some()
                || self.focus.is_some()
                || self.update_progress.is_some()
                || if let Some(slideshow) = &self.slideshow {
                    self.photo_drag.is_some()
                        || slideshow.controls_until.is_some_and(|until| now < until)
                } else {
                    self.media.kind != Kind::Video
                        || self.timing.paused
                        || self.dragging_volume()
                        || self.hovered.elapsed() < Duration::from_secs(3)
                };
            let controls_opacity = self.controls.update(show_controls, Instant::now());
            let subtitle_position = ui::subtitle_position(
                (w, h),
                backing_scale,
                self.media.kind == Kind::Video && controls_opacity > 0,
            );
            let caption = self.subtitles.sync(&self.mpv, subtitle_position);
            let prepare_status = self.prepare_job.as_ref().map(prepare::Job::status);
            let hover = (show_controls
                && controls_opacity > 0
                && self.menu.is_none()
                && self.stream.is_none()
                && self.opening.is_none()
                && self.media.kind == Kind::Video
                && self.timing.seekable
                && self.timing.duration > 0.0)
                .then(|| {
                    self.timing
                        .mouse
                        .and_then(|mouse| ui::seek_hover((w, h), backing_scale, mouse))
                })
                .flatten();
            let preview_allowed = !matches!(prepare_status, Some(prepare::Status::Running(..)))
                && self.timing.seekable;
            let request = hover.map(|hover| {
                (
                    (hover.fraction * self.timing.duration)
                        .min((self.timing.duration - 0.1).max(0.0)),
                    hover.image_bounds,
                )
            });
            let has_image =
                self.seek_preview
                    .update(&self.mpv, request, self.timing.duration, preview_allowed);
            let update_version = self.update.as_ref().map(updates::Update::version);
            let mut frame = ui::draw(View {
                w,
                h,
                backing_scale,
                mouse: self.timing.mouse.unwrap_or((-100, -100)),
                media: &self.media,
                update: update_version.as_deref().map(|version| ui::UpdateView {
                    version,
                    progress: self.update_progress,
                }),
                opening: self.opening.as_ref().map(|opening| opening.since.elapsed()),
                failure: self.failure.as_ref().map(|failure| ui::FailureView {
                    source: &failure.source,
                    message: &failure.message,
                    missing: failure.missing,
                    can_skip: self.queue_snapshot.ids.len() > 1
                        && self.queue_snapshot.index(failure.id).is_some(),
                }),
                bookmarks: self.history.bookmarks(),
                history_detail: self.history_detail.as_deref(),
                chapters: &self.chapters,
                focus: self.focus.as_ref(),
                tooltips: self.hovered.elapsed() >= Duration::from_millis(400),
                photo_position: self
                    .photos
                    .as_ref()
                    .filter(|_| self.media.kind == Kind::Image)
                    .map(|folder| (folder.index, folder.files().len())),
                gallery: (self.gallery_visible() && self.stream.is_none())
                    .then(|| self.gallery.as_ref().unwrap().view()),
                live_available: self.media.kind == Kind::Image
                    && self.photo_switch.is_none()
                    && (self.embedded_motion().is_some()
                        || self
                            .photos
                            .as_ref()
                            .is_some_and(|folder| folder.live_clip().is_some())),
                live_playing: self.live.is_some(),
                photo_origin: self.timing.photo_origin,
                timeline: hover.map(|hover| ui::TimelineView {
                    hover,
                    seconds: hover.fraction * self.timing.duration,
                    has_image,
                    needs_ffmpeg: !is_stream(&self.media.path) && self.seek_preview.needs_ffmpeg(),
                }),
                prepare: self.prepare_target.as_ref().map(|target| ui::PrepareView {
                    cached: target.cached,
                    legacy: target.legacy.is_some(),
                    playing: self.prepared_track.is_some(),
                    in_cache: target.in_cache,
                    suggested: self.playback_health.detected()
                        || self.prepare_job.is_some()
                        || target.cached
                        || self.prepared_track.is_some(),
                    file_name: target
                        .output
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("the prepared MP4"),
                    status: prepare_status.as_ref(),
                }),
                caption: caption.as_deref(),
                caption_style: self.subtitles.style,
                subtitle_direction: self.subtitles.direction,
                subtitle_encoding: self.subtitles.encoding,
                subtitle_font: self.subtitles.font.as_deref(),
                font_catalog: &self.fonts,
                font_query: &self.font_query,
                photo_zoom: (self.photo_zoom_steps == 0).then_some(self.zoom),
                slideshow_playing: self.slideshow.is_some(),
                slideshow_settings: self.slideshow_settings,
                slideshow_music: self.slideshow_music.as_deref(),
                picking_file: self.picker,
                stream: self.stream.as_ref().map(|input| ui::StreamView {
                    before: &input.text[..input.cursor],
                    after: &input.text[input.cursor..],
                    all: input.all,
                    invalid: input.invalid,
                    recent: &input.recent,
                    history_offset: input.history_offset,
                }),
                network_browser: Some(&self.network_browser),
                resume: self.resume_offer(),
                paused: self.timing.paused,
                muted: self.timing.muted,
                repeat: self.timing.repeat,
                editor: self.editor.as_ref(),
                fullscreen: self.timing.fullscreen,
                native_titlebar: (wayland || cfg!(any(windows, target_os = "macos")))
                    && self.timing.border,
                resize_grips: wayland
                    && !self.timing.border
                    && !self.timing.fullscreen
                    && !self.timing.maximized,
                controls_interactive: show_controls,
                controls_opacity,
                buffering: self.timing.buffering
                    && self.photo_switch.is_none()
                    && self.slideshow.is_none(),
                volume: self.timing.volume,
                position: self.timing.position,
                duration: self.timing.duration,
                buffered: self.timing.buffered,
                menu: self.menu,
                context_anchor: self.context_anchor,
                context_gallery_photo: self.context_gallery_photo,
                scroll: self.scroll,
                hdr: self.hdr,
                mapping: self.mapping,
                devices: &self.devices.decoders,
                decoder: self.decoder,
                render_mode: self.render_mode,
                picture: self.picture,
                fast_render: self.fast_render,
                speed: if self.timing.reverse {
                    -self.timing.speed
                } else {
                    self.timing.speed
                },
                sync_delay: match self.menu {
                    Some(Menu::Audio) => DelayTrack::Audio.current(&self.mpv),
                    Some(Menu::Subtitles) => DelayTrack::Subtitle.current(&self.mpv),
                    _ => SyncDelay::default(),
                },
                seekable: self.timing.seekable,
                quality: self.quality,
                toast: if self.toast.1.elapsed() < Duration::from_secs(4) {
                    &self.toast.0
                } else {
                    ""
                },
            });
            if let Some(editor) = &mut self.editor {
                editor.render(&self.mpv, frame.edit_bounds);
            }
            self.draw_pan_cursor(&mut frame);
            logo.show(&self.mpv, frame.logo_bounds());
            if let Some(gallery) = &mut self.gallery {
                gallery.draw(&self.mpv, frame.gallery_strip.as_ref());
            }
            if let Some(end) = self.focus_after_scroll.take() {
                let targets = frame.focus_targets(false);
                self.focus = if end { targets.last() } else { targets.first() }.cloned();
            } else if self.keyboard_mode
                && self.menu.is_some()
                && self
                    .focus
                    .as_ref()
                    .is_none_or(|focus| !frame.focus_targets(true).contains(focus))
            {
                self.focus = frame.focus_targets(false).into_iter().next();
            }
            if resize
                || rescale
                || self
                    .frame
                    .as_ref()
                    .is_none_or(|old| old.osd() != frame.osd())
            {
                let (w, h) = frame.resolution();
                let _ = self.mpv.command(&[
                    "osd-overlay",
                    "2",
                    "ass-events",
                    frame.osd(),
                    &w.to_string(),
                    &h.to_string(),
                ]);
            }
            self.frame = Some(frame);
        }
        self.save_history(None);
    }
}

fn smoke(path: &str, cached: bool) -> Result<(), String> {
    let mpv = Engine::create(None, true, None, "auto-safe", None)?;
    let path = library::normalize(path).ok_or("Not a playable path")?;
    let raw = crate::raw_source::local(Path::new(&path));
    if cached {
        let source = Path::new(&path);
        if raw {
            return Err("Camera RAW is developed on demand; omit --preload.".into());
        }
        if !source.is_file() {
            return Err("--preload needs a local file".into());
        }
        mpv.preload(vec![source.to_path_buf()]);
        let deadline = Instant::now() + Duration::from_secs(7);
        while !mpv.is_preloaded(source) {
            if Instant::now() >= deadline {
                return Err("Timed out waiting for the RAM preload".into());
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    mpv.command(&["loadfile", &path])?;
    let start = Instant::now();
    let mut loaded = false;
    let mut output_ready = false;
    let seconds = if raw { 30 } else { 7 };
    while start.elapsed() < Duration::from_secs(seconds) {
        match mpv.event(0.2) {
            Some(Event::Loaded) => loaded = true,
            Some(Event::FrameReady) => output_ready = true,
            Some(Event::End {
                error: Some(error), ..
            }) => return Err(error),
            _ => {}
        }
        // FILE_LOADED can precede the decoded frame and report only the
        // demuxer's dimensions, without the frame's PNG cICP or HDR metadata.
        if loaded
            && output_ready
            && (mpv.get("video-out-params").is_object() || mpv.get("audio-params").is_object())
        {
            if cached
                && !mpv
                    .get("stream-open-filename")
                    .as_str()
                    .is_some_and(|p| p.starts_with("coffee-ram://"))
            {
                return Err("libmpv did not open the preloaded RAM stream".into());
            }
            let media = Media::read(&mpv);
            println!(
                "Loaded: {}\nlibmpv: {}",
                media.title,
                mpv.get("mpv-version")
            );
            for (label, value) in &media.infos {
                println!("{label}: {value}");
            }
            // Test that the installed renderer options can be changed at runtime.
            Hdr::Prefer.apply(&mpv)?;
            Hdr::Off.apply(&mpv)?;
            Hdr::Auto.apply(&mpv)?;
            RenderMode::apply(true, &mpv)?;
            RenderMode::apply(false, &mpv)?;
            return Ok(());
        }
    }
    Err("Timed out waiting for a decoded video frame or audio output".into())
}

fn entry(
    tx: Sender<Input>,
    rx: Receiver<Input>,
    platform_files: Vec<String>,
) -> Result<(), String> {
    let mut arguments = env::args_os().skip(1);
    let first = arguments.next();
    if first.as_deref().is_some_and(|x| x == "--smoke-test") {
        let second = arguments.next().ok_or("Provide a file for --smoke-test")?;
        let cached = second == "--preload";
        let path = if cached {
            arguments
                .next()
                .ok_or("Provide a file for --smoke-test --preload")?
        } else {
            second
        };
        return smoke(&path.to_string_lossy(), cached);
    }
    if first.as_deref().is_some_and(|x| x == "--version") {
        println!("Coffee {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let gallery_folder = if first.as_deref().is_some_and(|x| x == "--gallery") {
        let folder = arguments.next().ok_or("Provide a folder for --gallery")?;
        Some(PhotoFolder::open_directory(Path::new(&folder))?)
    } else {
        None
    };
    let (mode, first) = match first.as_deref().and_then(|arg| arg.to_str()) {
        Some("--add-to-queue") => (OpenMode::Add, None),
        Some("--gallery") => (OpenMode::Play, None),
        Some("--replace-queue") => (
            OpenMode::Replace(
                arguments
                    .next()
                    .and_then(|n| n.to_str()?.parse().ok())
                    .unwrap_or(0),
            ),
            None,
        ),
        _ => (OpenMode::Play, first),
    };
    let (request, mut photos) = OpenRequest::split(
        first
            .into_iter()
            .chain(arguments)
            .filter(|path| {
                !cfg!(target_os = "macos") || !path.to_string_lossy().starts_with("-psn_")
            })
            .map(|path| path.to_string_lossy().into_owned())
            .chain(platform_files),
        mode,
    );
    let photo = gallery_folder
        .as_ref()
        .map(|folder| folder.files()[0].to_string_lossy().into_owned())
        .or_else(|| (request.files.is_empty() && !photos.is_empty()).then(|| photos.remove(0)));
    // Let the disk start reading while the graphics backend initializes.
    // Don't wait for this read: mpv can still open the original normally.
    let photo_cache = photo.as_deref().and_then(preload::Cache::for_startup);
    let root = launch::runtime_dir().map_err(|error| error.to_string())?;
    let playback = if photo.is_none() {
        launch::Playback::open(&root, &request).map_err(|error| error.to_string())?
    } else {
        None
    };
    for path in photos {
        launch::open_photo(&path)
            .map_err(|error| format!("Could not open {}: {error}", display_name(&path)))?;
    }
    if playback.is_none() && photo.is_none() {
        return Ok(());
    }
    let runtime = tempfile::Builder::new()
        .prefix("window-")
        .tempdir_in(root)
        .map_err(|error| error.to_string())?;
    let input = runtime.path().join("input.conf");
    let bindings = include_str!("../assets/input.conf");
    #[cfg(target_os = "macos")]
    let bindings = [
        bindings,
        "Meta+o script-message kahve open-files\nMeta+q script-message kahve quit\n",
    ]
    .concat();
    fs::write(&input, bindings).map_err(|e| e.to_string())?;
    platform::ensure_dark_frame();
    let devices = Devices::discover();
    let mpv = Engine::create(
        Some(&input),
        false,
        devices.renderer.as_deref(),
        devices.automatic_hwdec(),
        photo_cache,
    )?;
    mpv.watch_playlist()?;
    mpv.watch_hud();
    let history = if playback.is_some() {
        mpv.watch_unload()?;
        History::open()
    } else {
        History::default()
    };
    mpv.command(&[
        "define-section",
        "coffee-subtitle-font",
        include_str!("../assets/subtitle-font-input.conf"),
        "force",
    ])?;
    let subtitles = subtitles::Subtitles::new(&mpv)?;
    let decoder = if env::var_os("KAHVE_HWDEC").is_some() {
        DecodeChoice::Auto
    } else {
        devices.saved()
    };
    if decoder != DecodeChoice::Auto {
        devices.apply(&mpv, decoder)?;
    }
    let recent = env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(env::temp_dir);
    let next_update_check =
        (playback.is_some() && env::var_os("COFFEE_NO_UPDATE_CHECK").is_none()).then(Instant::now);
    let picture = picture::Settings::load();
    picture.apply(picture::Settings::default(), &mpv)?;
    let mut app = App {
        mpv,
        playback,
        tx,
        rx,
        media: Media::default(),
        timing: Timings::default(),
        frame: None,
        menu: None,
        context_anchor: None,
        context_gallery_photo: None,
        scroll: 0,
        hdr: Hdr::Auto,
        mapping: tone_mapping::Controls::default(),
        tone_renderer: tone_mapping::Renderer::default(),
        tone_ready: false,
        devices,
        decoder,
        render_mode: RenderMode::Auto,
        picture,
        fast_render: false,
        quality: "max",
        toast: (String::new(), Instant::now()),
        hovered: Instant::now(),
        controls: ControlsFade::new(Instant::now()),
        pressed: None,
        drag_origin: None,
        photo_drag: None,
        photo_pan: [0.0; 2],
        photo_zoom_steps: 0,
        hand_cursor: false,
        editor: None,
        video_edit: None,
        video_inspection: None,
        video_crop_plan: None,
        copying_photo: false,
        photo_clipboard: None,
        pending_click: None,
        last_volume: 100.0,
        picker: false,
        recent,
        photo_transition: None,
        active_file: None,
        opening: None,
        cancelled_open: None,
        restore: None,
        failure: None,
        relink: None,
        active_source: None,
        stream_progress: None,
        reported_stream_end: None,
        chapters: Vec::new(),
        history_detail: None,
        focus: None,
        keyboard_mode: false,
        focus_after_scroll: None,
        photo_switch: None,
        zoom: PhotoZoom::Fit,
        slideshow: None,
        slideshow_settings: slideshow::Settings::load(),
        slideshow_music: None,
        photos: gallery_folder,
        gallery: None,
        gallery_margin: (0, 0),
        photo_direction: 1,
        live: None,
        live_restoring: None,
        motion_clip: None,
        stream: None,
        history,
        watch: None,
        subtitles,
        caption_files: Vec::new(),
        kate_job: None,
        kate_serial: 0,
        network_browser: upnp::Browser::default(),
        fonts: fonts::Catalog::default(),
        font_query: String::new(),
        font_input: false,
        prepare_target: None,
        prepare_job: None,
        prepared_track: None,
        playback_health: prepare::PlaybackHealth::default(),
        reverse_hwdec: None,
        seek_preview: seek_preview::Preview::default(),
        queue_snapshot: QueueSnapshot::default(),
        playlist_changed: None,
        next_update_check,
        update: None,
        update_progress: None,
    };
    if let Some(photo) = photo {
        app.mpv.command(&["loadfile", &photo, "replace"])?;
        if let Some(folder) = &app.photos {
            app.mpv
                .append_files(folder.files().iter().skip(1).map(PathBuf::as_path))?;
            app.gallery = Some(gallery::Gallery::new(folder.files()));
        }
        app.queue_snapshot = QueueSnapshot::read(&app.mpv);
    } else {
        app.queue_playback(request)?;
    }
    app.run();
    Ok(())
}

#[cfg(target_os = "linux")]
fn dialog() -> Command {
    let mut command = Command::new("kdialog");
    let scale = env::var("QT_SCALE_FACTOR")
        .ok()
        .and_then(|n| n.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(1.0);
    command.env(
        "QT_SCALE_FACTOR",
        (scale * f64::from(crate::scale::PERCENT) / 100.0).to_string(),
    );
    command.env(
        "KDE_COLOR_SCHEME_PATH",
        "/usr/share/color-schemes/BreezeDark.colors",
    );
    command.args(["--title", "Coffee"]);
    command
}

fn run_entry(tx: Sender<Input>, rx: Receiver<Input>, platform_files: Vec<String>) {
    if let Err(error) = entry(tx, rx, platform_files) {
        eprintln!("Coffee: {error}");
        if !env::args_os().any(|arg| arg == "--smoke-test" || arg == "--version") {
            platform::error_dialog(&error);
        }
        std::process::exit(1);
    }
}

fn main() {
    match env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|arg| arg.to_str())
    {
        Some("--apply-coffee-update") => {
            if let Err(error) = updates::run_helper() {
                eprintln!("Coffee update: {error}");
                platform::error_dialog(&error);
                std::process::exit(1);
            }
            return;
        }
        Some("--check-update") => {
            match updates::check() {
                Ok(Some(update)) => println!("Coffee {} is available.", update.version()),
                Ok(None) => println!("Coffee is up to date."),
                Err(error) => {
                    eprintln!("Coffee update: {error}");
                    std::process::exit(1);
                }
            }
            return;
        }
        _ => {}
    }
    let (tx, rx) = mpsc::channel();
    #[cfg(target_os = "macos")]
    if !env::args_os().any(|arg| arg == "--smoke-test" || arg == "--version") {
        let keys = tx.clone();
        platform::cocoa_loop(move |files| run_entry(tx, rx, files), keys);
        return;
    }
    run_entry(tx, rx, Vec::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_images_in_natural_order() {
        use photos::natural_order;
        assert!(natural_order("Photo 2.jpg", "Photo 10.jpg").is_lt());
        assert!(natural_order("001.png", "100.png").is_lt());
    }

    #[test]
    fn controls_fade_in_and_out_over_200_ms() {
        let start = Instant::now();
        let mut fade = ControlsFade::new(start);
        assert_eq!(fade.update(false, start), 255);
        assert_eq!(fade.update(false, start + Duration::from_millis(100)), 128);
        assert_eq!(fade.update(false, start + CONTROLS_FADE), 0);
        let show = start + Duration::from_secs(1);
        assert_eq!(fade.update(true, show), 0);
        assert_eq!(fade.update(true, show + Duration::from_millis(100)), 128);
        assert_eq!(fade.update(true, show + CONTROLS_FADE), 255);
    }

    #[test]
    fn controls_fade_can_reverse_without_jumping() {
        let start = Instant::now();
        let mut fade = ControlsFade::new(start);
        fade.update(false, start);
        let reverse = start + Duration::from_millis(60);
        assert_eq!(fade.update(true, reverse), 179);
        assert_eq!(fade.update(true, reverse + CONTROLS_FADE), 255);
    }

    #[test]
    fn double_click_requires_the_same_surface_time_and_position() {
        let at = Instant::now();
        let first = PendingClick {
            area: ClickArea::Video,
            point: (400, 200),
            at,
        };
        let quick = at + Duration::from_millis(140);
        assert!(first.matches(ClickArea::Video, (407, 205), quick));
        assert!(!first.matches(ClickArea::Video, (410, 205), quick));
        assert!(!first.matches(ClickArea::TopBar, (400, 200), quick));
        assert!(!first.matches(ClickArea::Video, (400, 200), at + DOUBLE_CLICK));
    }

    #[test]
    fn a_native_drop_selects_the_first_new_id_without_replacing_the_queue() {
        let before = QueueSnapshot {
            ids: vec![1, 2],
            current: Some(1),
        };
        let batch = QueueSnapshot {
            ids: vec![1, 2, 3, 4],
            current: Some(1),
        };
        assert_eq!(before.appended_start(&batch), Some(2));
        assert_eq!(batch.appended_start(&batch), None);
        assert_eq!(QueueSnapshot::default().appended_start(&batch), Some(0));
        assert_eq!(
            before.appended_start(&QueueSnapshot {
                ids: vec![3, 4],
                current: Some(3)
            }),
            None
        );
        assert_eq!(
            before.appended_start(&QueueSnapshot {
                ids: vec![1, 3, 4],
                current: Some(1)
            }),
            None
        );
        assert_eq!(
            before.appended_start(&QueueSnapshot {
                ids: vec![1, 2, 3],
                current: Some(2)
            }),
            Some(2)
        );
    }
}
