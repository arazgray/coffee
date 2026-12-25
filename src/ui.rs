use crate::{
    fonts::Catalog,
    gallery,
    gpu::{DecodeChoice, DecoderGpu},
    history::Bookmark,
    photo_edit::{self, Edit, EditViewport, Editor, Tool},
    picture::{self, Control as PictureControl},
    prepare::{Method, Status},
    scale::{PERCENT, pixels},
    slideshow::{self, Transition},
    state::{
        Chapter, DelayTrack, Hdr, Kind, Media, PhotoZoom, RenderMode, RepeatMode, Step, SyncDelay,
        display_name, is_stream, time,
    },
    subtitles::{CaptionStyle, Direction, ENCODINGS, Encoding},
    tone_mapping::{Controls as MappingControls, Setting as MappingSetting},
};
use std::{fmt::Write, time::Duration};

include!(concat!(env!("OUT_DIR"), "/osd_paths.rs"));

const BAR: &str = "171412";
const PANEL: &str = "1D1814";
const LINE: &str = "44352C";
const TEXT: &str = "F6EEE7";
const MUTED: &str = "BDB0A6";
const ACCENT: &str = "EDAA7B";
const OPEN_LEFT: i32 = 10;
const OPEN_WIDTH: i32 = 85;
const TOP_HEIGHT: i32 = 44;
const TOP_GAP: i32 = 4;
const PLAYBACK_WIDTH: i32 = 312;
const CONTROL_INSET: i32 = pixels(13);
const SEEK_PREVIEW_WIDTH: i32 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    Open,
    Devices,
    Network,
    More,
    Continue,
    HistoryItem,
    Chapters,
    Slideshow,
    SlideshowTransition,
    SlideshowTime,
    Prepare,
    Context,
    Playlist,
    Audio,
    Subtitles,
    SubtitleEncoding,
    SubtitleFont,
    Playback,
    Mapping,
    Decoder,
    Rendering,
    Info,
    About,
    Shortcuts,
}

impl Menu {
    pub fn is_slideshow(self) -> bool {
        matches!(
            self,
            Self::Slideshow | Self::SlideshowTransition | Self::SlideshowTime
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Update,
    Menu(Menu),
    ClickStage,
    ClickBar,
    DragWindow,
    OpenFiles,
    OpenGallery,
    GallerySelect(usize),
    GalleryScroll(i32),
    GalleryResize,
    AddFiles,
    OpenStream,
    OpenDevice(&'static str),
    ScanNetwork,
    BrowseNetwork(usize),
    BackNetwork,
    SubmitStream,
    CancelStream,
    CancelOpen,
    RetryFailure,
    LocateFailure,
    SkipFailure,
    DismissFailure,
    ResumeSaved(String),
    RestartSaved(String),
    HistoryDetails(String),
    RemoveSaved(String),
    LocateSaved(String),
    RecallStream(usize),
    ScrollStream(usize),
    OpenSubtitles,
    OpenContainingFolder,
    OpenPhotoWith,
    ShowInPlaylist,
    Save,
    Load,
    Clear,
    Jump(usize),
    Remove(usize),
    Scroll(i32),
    Play,
    Resume(f64),
    StartOver,
    Chapter(f64),
    Previous,
    Next,
    LivePhoto,
    StartPreparation,
    PrepareInCache,
    CancelPreparation,
    PlayPrepared,
    PlayOriginal,
    PhotoZoom(PhotoZoom),
    EditPhoto,
    EditVideo,
    CopyPhoto,
    PhotoEdit(Edit),
    SlideshowMusic,
    ClearSlideshowMusic,
    SlideshowTransition(Transition),
    SlideshowTime(u16),
    StartSlideshow,
    StopSlideshow,
    Skip(i32),
    Seek(f64),
    Repeat,
    Volume(i32),
    SetVolume(u8),
    Mute,
    ToggleSubtitles,
    Audio(i64),
    Subtitles(i64),
    SubtitleDirection(Direction),
    SubtitleEncoding(Encoding),
    SubtitleFont(Option<usize>),
    Speed(Step),
    Delay(DelayTrack, Option<Step>),
    PictureStep(PictureControl, Step),
    ResetPicture,
    Quality(&'static str),
    Hdr(Hdr),
    CustomMapping(bool),
    MappingStep(MappingSetting, Step),
    ResetMapping,
    Decode(DecodeChoice),
    Render(RenderMode),
    Fullscreen,
    Minimize,
    Maximize,
    Quit,
    Escape,
    Link(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    fn contains(self, (x, y): (i32, i32)) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

// Rendering and hit testing share the same viewport transform.
struct Layout {
    physical: (i32, i32),
    logical: (i32, i32),
    backing_scale: f64,
}

impl Layout {
    fn new(w: i32, h: i32, backing_scale: f64) -> Self {
        let logical = |n: i32| {
            (f64::from(n) * 100.0 / (f64::from(PERCENT) * backing_scale))
                .round()
                .max(1.0) as i32
        };
        Self {
            physical: (w, h),
            logical: (logical(w), logical(h)),
            backing_scale,
        }
    }
    fn logical_point(&self, (x, y): (i32, i32)) -> (f64, f64) {
        (
            x as f64 * self.logical.0 as f64 / self.physical.0 as f64,
            y as f64 * self.logical.1 as f64 / self.physical.1 as f64,
        )
    }
    fn physical_rect(&self, r: Rect) -> (i32, i32, i32, i32) {
        let x = |x: i32| {
            (f64::from(x) * f64::from(self.physical.0) / f64::from(self.logical.0)).round() as i32
        };
        let y = |y: i32| {
            (f64::from(y) * f64::from(self.physical.1) / f64::from(self.logical.1)).round() as i32
        };
        (x(r.x), y(r.y), x(r.x + r.w) - x(r.x), y(r.y + r.h) - y(r.y))
    }
    fn pixel_aligned_icon(&self, (x, y): (i32, i32), size: i32) -> ((f64, f64), (f64, f64)) {
        let physical_size = (f64::from(pixels(size)) * self.backing_scale).round();
        let axis = |center: i32, logical: i32, physical: i32| {
            let scale = f64::from(physical) / f64::from(logical);
            let origin = (f64::from(center) * scale - physical_size / 2.0).round();
            (
                origin / scale,
                100.0 * physical_size / (f64::from(size) * scale),
            )
        };
        let (x, sx) = axis(x, self.logical.0, self.physical.0);
        let (y, sy) = axis(y, self.logical.1, self.physical.1);
        ((x, y), (sx, sy))
    }
    #[cfg(test)]
    fn physical_point(&self, (x, y): (i32, i32)) -> (i32, i32) {
        (
            (x as f64 * self.physical.0 as f64 / self.logical.0 as f64).round() as i32,
            (y as f64 * self.physical.1 as f64 / self.logical.1 as f64).round() as i32,
        )
    }
}

fn floor((x, y): (f64, f64)) -> (i32, i32) {
    (x.floor() as i32, y.floor() as i32)
}

struct VolumeSlider {
    hit: Rect,
    left: i32,
    width: i32,
}

impl VolumeSlider {
    fn percent(&self, x: f64) -> u8 {
        ((x - self.left as f64) / self.width as f64 * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8
    }
}

pub struct Frame {
    ass: String,
    layout: Layout,
    hits: Vec<(Rect, Action)>,
    seek: Option<Rect>,
    volume: Option<VolumeSlider>,
    opacity: u8,
    interactive: bool,
    panel_style: bool,
    panel_start: Option<usize>,
    row_hits: Option<(usize, usize)>,
    logo: Option<Rect>,
    pub menu_scroll: Option<(usize, usize)>,
    pub edit_bounds: Option<EditViewport>,
    pub gallery_strip: Option<gallery::Strip>,
}

impl Frame {
    fn new(layout: Layout) -> Self {
        Self {
            ass: String::new(),
            layout,
            hits: vec![],
            seek: None,
            volume: None,
            opacity: 255,
            interactive: true,
            panel_style: false,
            panel_start: None,
            row_hits: None,
            logo: None,
            menu_scroll: None,
            edit_bounds: None,
            gallery_strip: None,
        }
    }
    pub fn osd(&self) -> &str {
        &self.ass
    }
    pub fn resolution(&self) -> (i32, i32) {
        self.layout.logical
    }

    pub fn logical_y(&self, point: (i32, i32)) -> i32 {
        floor(self.layout.logical_point(point)).1
    }

    pub fn is_over_gallery(&self, (x, y): (i32, i32)) -> bool {
        self.gallery_strip.as_ref().is_some_and(|strip| {
            let (left, top, w, h) = strip.bounds;
            x >= left && x < left + w && y >= top && y < top + h
        })
    }

    pub fn hand_cursor(&mut self, point: (i32, i32), grabbing: bool) {
        let (x, y) = floor(self.layout.logical_point(point));
        let ((x, y), (sx, sy)) = self.layout.pixel_aligned_icon((x, y), 20);
        let icon = if grabbing { "HandGrab" } else { "Hand" };
        let _ = writeln!(
            self.ass,
            "{{\\an7\\pos({x:.3},{y:.3})\\fscx{sx:.3}\\fscy{sy:.3}\\bord1.3\\shad0\\1c&HFFFFFF&\\3c&H191919&\\p6}}{}{{\\p0}}",
            icon_path(icon, 20)
        );
    }

    pub fn logo_bounds(&self) -> Option<crate::crop::Bounds> {
        self.logo.map(|rect| {
            let (x, y, w, h) = self.layout.physical_rect(rect);
            let size = w.min(h);
            (x + (w - size) / 2, y + (h - size) / 2, size, size)
        })
    }

    pub fn focus_targets(&self, tab: bool) -> Vec<Action> {
        let (start, end) = self
            .row_hits
            .filter(|_| !tab)
            .unwrap_or((self.panel_start.unwrap_or(0), self.hits.len()));
        let mut hits: Vec<_> = self.hits[start..end]
            .iter()
            .filter(|(_, action)| match action {
                Action::ClickStage | Action::ClickBar | Action::DragWindow | Action::Scroll(0) => {
                    false
                }
                Action::GalleryResize => false,
                Action::Scroll(_) | Action::Escape => tab,
                _ => true,
            })
            .collect();
        hits.sort_by_key(|(rect, _)| (rect.y / 4, rect.x));
        let mut ordered = Vec::new();
        for (_, action) in hits {
            if !ordered.contains(action) {
                ordered.push(action.clone());
            }
        }
        ordered
    }

    fn focus_ring(&mut self, focus: Option<&Action>) {
        let Some(action) = focus else { return };
        let Some(&(rect, _)) = self.hits[self.panel_start.unwrap_or(0)..]
            .iter()
            .find(|(_, target)| target == action)
        else {
            return;
        };
        // Keep the content visible inside the outline.
        for line in [
            Rect::new(rect.x, rect.y, rect.w, 2),
            Rect::new(rect.x, rect.y + rect.h - 2, rect.w, 2),
            Rect::new(rect.x, rect.y, 2, rect.h),
            Rect::new(rect.x + rect.w - 2, rect.y, 2, rect.h),
        ] {
            self.rect(line, 0, ACCENT, 0);
        }
    }

    fn tooltip(&mut self, v: View<'_>) {
        let Some(&(rect, ref action)) = self
            .hits
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(v.mouse))
        else {
            return;
        };
        let dynamic_tip;
        let label: &str = match action {
            Action::Update => {
                dynamic_tip = update_label(v.update);
                &dynamic_tip
            }
            Action::Play if v.paused => "Play · Space / K",
            Action::Play => "Pause · Space / K",
            Action::Previous if v.media.kind == Kind::Image => "Previous photo · ← / [",
            Action::Next if v.media.kind == Kind::Image => "Next photo · → / ]",
            Action::Previous => "Previous item · [",
            Action::Next => "Next item · ]",
            Action::Skip(-10) => "Back 10 seconds · ←",
            Action::Skip(10) => "Forward 10 seconds · →",
            Action::Repeat => {
                dynamic_tip = format!(
                    "{} · Click for {}",
                    v.repeat.label(),
                    v.repeat.next().label().to_lowercase()
                );
                &dynamic_tip
            }
            Action::EditPhoto => "Edit Photo",
            Action::LivePhoto if v.live_playing => "Stop Live Photo",
            Action::LivePhoto => "Play Live Photo",
            Action::GalleryResize => "Drag to resize the filmstrip",
            Action::GallerySelect(i) => {
                let Some(path) = v.gallery.and_then(|gallery| gallery.files.get(*i)) else {
                    return;
                };
                dynamic_tip = display_name(&path.to_string_lossy());
                &dynamic_tip
            }
            Action::Menu(Menu::Slideshow) => "Slideshow",
            Action::StopSlideshow => "Stop slideshow",
            Action::Menu(Menu::Prepare) => "Smooth Playback",
            Action::Resume(seconds) => {
                dynamic_tip = format!("Resume from {}", time(*seconds));
                &dynamic_tip
            }
            Action::StartOver => "Start over",
            Action::Menu(Menu::Open) => "Open",
            Action::PhotoEdit(Edit::Tool(Tool::Crop)) => "Crop",
            Action::PhotoEdit(Edit::Undo) if cfg!(target_os = "macos") => "Undo · Cmd+Z",
            Action::PhotoEdit(Edit::Undo) => "Undo · Ctrl+Z",
            Action::PhotoEdit(Edit::Tool(Tool::Pencil)) => "Pencil",
            Action::PhotoEdit(Edit::RotateLeft) => "Rotate left",
            Action::PhotoEdit(Edit::RotateRight) => "Rotate right",
            Action::PhotoEdit(Edit::FlipHorizontal) => "Flip horizontally",
            Action::PhotoEdit(Edit::FlipVertical) => "Flip vertically",
            Action::PhotoEdit(Edit::Close) => "Discard and close editor",
            Action::PhotoEdit(Edit::Copy) if cfg!(target_os = "macos") => "Copy image · Cmd+C",
            Action::PhotoEdit(Edit::Copy) => "Copy image · Ctrl+C",
            Action::PhotoEdit(Edit::Save) if v.editor.is_some_and(Editor::video_crop) => {
                "Save crop without re-encoding"
            }
            Action::PhotoEdit(Edit::Save) => "Save a copy beside this photo",
            Action::PhotoEdit(Edit::Color(index)) => photo_edit::COLORS[*index].0,
            Action::Mute if v.muted => "Unmute · M",
            Action::Mute => "Mute · M",
            Action::Fullscreen if v.fullscreen => "Exit fullscreen · Esc",
            Action::Fullscreen => "Fullscreen · F",
            Action::Menu(Menu::More) => "More playback controls",
            Action::Menu(Menu::Playlist) => "Playlist · L",
            Action::Menu(Menu::Subtitles) => "Subtitles · C to toggle",
            Action::Menu(Menu::Audio) => "Audio tracks",
            Action::Menu(Menu::Playback) => "Playback settings · P",
            Action::PictureStep(control, step) => {
                let verb = match step {
                    Step::Decrease => "Decrease",
                    Step::Increase => "Increase",
                };
                dynamic_tip = format!("{verb} {}", control.label().to_ascii_lowercase());
                &dynamic_tip
            }
            Action::Menu(Menu::Info) => "Media details · I",
            Action::Menu(Menu::Shortcuts) => "Keyboard shortcuts · ?",
            Action::HistoryDetails(_) => "History options",
            _ => return,
        };
        let width = (label.chars().count() as i32 * 7 + 16).min(v.w - 12);
        let x = (rect.x + (rect.w - width) / 2).clamp(6, v.w - width - 6);
        let y = if rect.y > v.h / 2 || (v.editor.is_some() && rect.y >= 28) {
            rect.y - 27
        } else {
            rect.y + rect.h + 4
        };
        self.rect(Rect::new(x, y, width, 23), 5, LINE, 0);
        self.rect(Rect::new(x + 1, y + 1, width - 2, 21), 4, PANEL, 0);
        self.text(
            x + width / 2,
            y + 11,
            11,
            5,
            TEXT,
            false,
            &shorten(label, ((width - 12) / 7).max(5) as usize),
        );
    }
    pub fn volume_at(&self, point: (i32, i32), dragging: bool) -> Option<u8> {
        let logical = self.layout.logical_point(point);
        self.volume
            .as_ref()
            .filter(|slider| dragging || slider.hit.contains(floor(logical)))
            .map(|slider| slider.percent(logical.0))
    }
    pub fn at(&self, point: (i32, i32)) -> Action {
        if let Some(value) = self.volume_at(point, false) {
            return Action::SetVolume(value);
        }
        let logical = self.layout.logical_point(point);
        let point = floor(logical);
        if let Some(r) = self.seek.filter(|r| r.contains(point)) {
            return Action::Seek(((logical.0 - r.x as f64) / r.w as f64).clamp(0.0, 1.0));
        }
        self.hits
            .iter()
            .rev()
            .find_map(|(r, action)| r.contains(point).then_some(action))
            .cloned()
            .unwrap_or(Action::ClickStage)
    }
    fn transparency(&self, transparency: u8) -> u8 {
        255 - (((255 - u16::from(transparency)) * u16::from(self.opacity) + 127) / 255) as u8
    }
    fn path(&mut self, path: &str, color: &str, transparency: u8) {
        self.drawing((0., 0.), 1, (100., 100.), path, color, transparency);
    }
    fn drawing(
        &mut self,
        (x, y): (f64, f64),
        scale: i32,
        (sx, sy): (f64, f64),
        path: &str,
        color: &str,
        transparency: u8,
    ) {
        let transparency = self.transparency(transparency);
        let _ = writeln!(
            self.ass,
            "{{\\an7\\pos({x:.3},{y:.3})\\fscx{sx:.3}\\fscy{sy:.3}\\bord0\\shad0\\1c&H{}&\\1a&H{:02X}&\\p{scale}}}{path}{{\\p0}}",
            bgr(color),
            transparency
        );
    }
    fn rect(&mut self, r: Rect, radius: i32, color: &str, transparency: u8) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let (x, y, u, v) = (r.x, r.y, r.x + r.w, r.y + r.h);
        let d = radius.clamp(0, (r.w.min(r.h)) / 2);
        self.path(&format!(
            "m {} {y} l {} {y} b {u} {y} {u} {y} {u} {} l {u} {} b {u} {v} {u} {v} {} {v} l {} {v} b {x} {v} {x} {v} {x} {} l {x} {} b {x} {y} {x} {y} {} {y}",
            x+d,u-d,y+d,v-d,u-d,x+d,v-d,y+d,x+d), color, transparency);
    }
    fn text(
        &mut self,
        x: i32,
        y: i32,
        size: i32,
        align: i32,
        color: &str,
        bold: bool,
        value: &str,
    ) {
        let safe = value
            .replace('\\', "＼")
            .replace('{', "｛")
            .replace('}', "｝")
            .replace(['\n', '\r'], " ");
        let transparency = self.transparency(0);
        let _ = writeln!(
            self.ass,
            "{{\\an{align}\\pos({x},{y})\\fnDejaVu Sans\\fs{size}\\b{}\\bord0\\shad0\\1c&H{}&\\1a&H{transparency:02X}&}}{safe}",
            i32::from(bold),
            bgr(color)
        );
    }
    fn hit(&mut self, r: Rect, action: Action) {
        if self.interactive {
            self.hits.push((r, action));
        }
    }

    fn button(
        &mut self,
        r: Rect,
        label: &str,
        state: View<'_>,
        opts: (bool, bool),
        action: Action,
    ) {
        self.labeled_button(r, label, (None, None), state, opts, action);
    }

    fn labeled_button(
        &mut self,
        r: Rect,
        label: &str,
        icons: (Option<&'static str>, Option<&'static str>),
        state: View<'_>,
        opts: (bool, bool),
        action: Action,
    ) {
        let (primary, enabled) = opts;
        let hover = r.contains(state.mouse) && enabled;
        let (bg, fg) = match (primary, enabled, hover) {
            (true, _, true) => ("F3BA94", "211610"),
            (true, _, false) => (ACCENT, "211610"),
            (_, false, _) => ("211D1A", "918780"),
            (_, true, true) => ("402D22", TEXT),
            _ => ("2A211B", TEXT),
        };
        self.rect(r, 6, LINE, 0);
        self.rect(Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), 5, bg, 0);
        let cy = r.y + r.h / 2;
        let mut cx = r.x + r.w / 2;
        let icon_size = if self.panel_style { pixels(14) } else { 14 };
        if let Some(name) = icons.0 {
            self.icon(r.x + 14, cy, icon_size, name, fg);
            cx += 9;
        }
        if let Some(name) = icons.1 {
            self.icon(r.x + r.w - 13, cy, icon_size, name, fg);
            cx -= 9;
        }
        self.text(
            cx,
            cy,
            if self.panel_style { pixels(12) } else { 12 },
            5,
            fg,
            true,
            label,
        );
        if enabled {
            self.hit(r, action);
        }
    }

    fn icon_button(
        &mut self,
        r: Rect,
        icon: &'static str,
        state: View<'_>,
        active: bool,
        enabled: bool,
        action: Action,
    ) {
        if enabled && (active || r.contains(state.mouse)) {
            self.rect(r, 6, "3C2B21", 0);
        }
        let col = if !enabled {
            "766960"
        } else if active {
            ACCENT
        } else {
            TEXT
        };
        let size = if matches!(icon, "Play" | "Pause") {
            20
        } else if self.panel_style {
            pixels(14)
        } else {
            19
        };
        self.icon(r.x + r.w / 2, r.y + r.h / 2, size, icon, col);
        if enabled {
            self.hit(r, action);
        }
    }

    fn icon(&mut self, x: i32, y: i32, size: i32, name: &'static str, color: &str) {
        let (origin, zoom) = self.layout.pixel_aligned_icon((x, y), size);
        self.drawing(origin, 6, zoom, icon_path(name, size), color, 0);
    }
}

fn bgr(hex: &str) -> String {
    format!("{}{}{}", &hex[4..6], &hex[2..4], &hex[0..2])
}

fn shorten(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}

#[derive(Clone, Copy)]
pub struct StreamView<'a> {
    pub before: &'a str,
    pub after: &'a str,
    pub all: bool,
    pub invalid: bool,
    pub recent: &'a [String],
    pub history_offset: usize,
}

#[derive(Clone, Copy)]
pub struct PrepareView<'a> {
    pub cached: bool,
    pub legacy: bool,
    pub playing: bool,
    pub in_cache: bool,
    pub suggested: bool,
    pub file_name: &'a str,
    pub status: Option<&'a Status>,
}

impl PrepareView<'_> {
    fn ready(self) -> bool {
        self.cached || matches!(self.status, Some(Status::Ready))
    }
}

#[derive(Clone, Copy)]
pub struct SeekHover {
    pub fraction: f64,
    box_rect: Rect,
    image: Rect,
    pub image_bounds: (i32, i32, i32, i32),
}

#[derive(Clone, Copy)]
pub struct TimelineView {
    pub hover: SeekHover,
    pub seconds: f64,
    pub has_image: bool,
    pub needs_ffmpeg: bool,
}

#[derive(Clone, Copy)]
pub struct FailureView<'a> {
    pub source: &'a str,
    pub message: &'a str,
    pub missing: bool,
    pub can_skip: bool,
}

#[derive(Clone, Copy)]
pub struct UpdateView<'a> {
    pub version: &'a str,
    pub progress: Option<u8>,
}

fn update_label(update: Option<UpdateView<'_>>) -> String {
    update.map_or_else(
        || "Update Coffee".to_owned(),
        |update| format!("Update to Coffee {}", update.version),
    )
}

#[derive(Clone, Copy)]
pub struct View<'a> {
    pub w: i32,
    pub h: i32,
    pub backing_scale: f64,
    pub mouse: (i32, i32),
    pub media: &'a Media,
    pub update: Option<UpdateView<'a>>,
    pub opening: Option<Duration>,
    pub failure: Option<FailureView<'a>>,
    pub bookmarks: &'a [Bookmark],
    pub history_detail: Option<&'a str>,
    pub chapters: &'a [Chapter],
    pub focus: Option<&'a Action>,
    pub tooltips: bool,
    pub photo_position: Option<(usize, usize)>,
    pub gallery: Option<gallery::View<'a>>,
    pub live_available: bool,
    pub live_playing: bool,
    pub photo_origin: (i32, i32),
    pub prepare: Option<PrepareView<'a>>,
    pub timeline: Option<TimelineView>,
    pub caption: Option<&'a str>,
    pub caption_style: CaptionStyle,
    pub subtitle_direction: Option<Direction>,
    pub subtitle_encoding: Encoding,
    pub subtitle_font: Option<&'a str>,
    pub font_catalog: &'a Catalog,
    pub font_query: &'a str,
    pub photo_zoom: Option<PhotoZoom>,
    pub slideshow_playing: bool,
    pub slideshow_settings: slideshow::Settings,
    pub slideshow_music: Option<&'a str>,
    pub picking_file: bool,
    pub stream: Option<StreamView<'a>>,
    pub network_browser: Option<&'a crate::upnp::Browser>,
    pub resume: Option<f64>,
    pub paused: bool,
    pub muted: bool,
    pub repeat: RepeatMode,
    pub editor: Option<&'a Editor>,
    pub fullscreen: bool,
    pub native_titlebar: bool,
    pub resize_grips: bool,
    pub controls_interactive: bool,
    pub controls_opacity: u8,
    pub buffering: bool,
    pub volume: f64,
    pub position: f64,
    pub duration: f64,
    pub buffered: f64,
    pub menu: Option<Menu>,
    pub context_anchor: Option<(i32, i32)>,
    pub context_gallery_photo: Option<usize>,
    pub scroll: usize,
    pub hdr: Hdr,
    pub mapping: MappingControls,
    pub devices: &'a [DecoderGpu],
    pub decoder: DecodeChoice,
    pub render_mode: RenderMode,
    pub picture: picture::Settings,
    pub fast_render: bool,
    pub speed: f64,
    pub sync_delay: SyncDelay,
    pub seekable: bool,
    pub quality: &'a str,
    pub toast: &'a str,
}

const COMPACT_PHOTO_WIDTH: i32 = 320;

fn bottom_height(view: View<'_>) -> i32 {
    if view.media.kind == Kind::Image {
        photo_bar_height(view.w)
    } else {
        video_bar_height(view.w)
    }
}

fn photo_bar_height(w: i32) -> i32 {
    if w < COMPACT_PHOTO_WIDTH { 77 } else { 44 }
}

pub fn filmstrip_height((w, h): (i32, i32), height: i32) -> i32 {
    let available = h - photo_bar_height(w);
    if w < 170 || available < 150 {
        0
    } else {
        height.min(available / 3)
    }
}

pub fn gallery_margin((w, h): (i32, i32), backing_scale: f64, height: i32) -> i32 {
    let layout = Layout::new(w, h, backing_scale);
    let (w, h) = layout.logical;
    let height = filmstrip_height((w, h), height);
    let height = if height > 0 {
        height + photo_bar_height(w)
    } else {
        0
    };
    layout.physical_rect(Rect::new(0, h - height, w, height)).3
}

fn filmstrip(f: &mut Frame, v: View<'_>, gallery: gallery::View<'_>, height: i32) {
    let y = v.h - height;
    let area = Rect::new(0, y, v.w, height);
    f.rect(area, 0, "000000", 56);
    f.hit(area, Action::ClickBar);
    let grip = Rect::new(0, y, v.w, 13);
    f.hit(grip, Action::GalleryResize);
    f.rect(Rect::new(0, y, v.w, 1), 0, "65564E", 50);
    f.rect(Rect::new(v.w / 2 - 19, y + 5, 38, 3), 1, "C6B7AF", 40);

    let button = 30;
    let gap = 6;
    let foot = 17;
    let usable = v.w - 2 * (button + gap);
    let tile_h = height - grip.h - foot - 3;
    let tile_w = (tile_h * 3 / 2).min(usable);
    let total = gallery.files.len();
    let count = ((usable + gap) / (tile_w + gap)).max(1) as usize;
    let first = gallery.first.min(total.saturating_sub(count));
    let last = (first + count).min(total);
    let mut tiles = Vec::with_capacity(last - first);
    for (i, path) in gallery.files.iter().enumerate().take(last).skip(first) {
        let x = button + gap + (i - first) as i32 * (tile_w + gap);
        let tile = Rect::new(x, y + grip.h, tile_w, tile_h);
        let color = if i == gallery.selected {
            ACCENT
        } else {
            "4D443F"
        };
        f.rect(tile, 5, color, 0);
        let inner = Rect::new(tile.x + 2, tile.y + 2, tile.w - 4, tile.h - 4);
        f.rect(inner, 3, "13100F", 0);
        let name = display_name(&path.to_string_lossy());
        let label = shorten(&name, ((inner.w - 3) / 6).max(3) as usize);
        f.text(
            tile.x + tile.w / 2,
            tile.y + tile.h - 8,
            10,
            5,
            TEXT,
            i == gallery.selected,
            &label,
        );
        let image = Rect::new(inner.x + 1, inner.y + 1, inner.w - 2, inner.h - 13);
        tiles.push((i, f.layout.physical_rect(image)));
        f.hit(tile, Action::GallerySelect(i));
    }
    let center = y + grip.h + (tile_h - button) / 2;
    for (x, icon, enabled, step) in [
        (3, "ChevronLeft", first > 0, -1),
        (v.w - button - 3, "ChevronRight", last < total, 1),
    ] {
        f.icon_button(
            Rect::new(x, center, button, button),
            icon,
            v,
            false,
            enabled,
            Action::GalleryScroll(step * count as i32),
        );
    }
    let status = if gallery.failed {
        "Photo previews unavailable".to_owned()
    } else if gallery.rendered < total {
        format!("Preparing previews: {} / {total}", gallery.rendered)
    } else {
        format!("Gallery · {} / {total}", gallery.selected + 1)
    };
    f.text(v.w / 2, v.h - 9, 10, 5, MUTED, false, &status);
    f.gallery_strip = Some(gallery::Strip {
        bounds: f.layout.physical_rect(area),
        tiles,
    });
}

fn video_bar_height(w: i32) -> i32 {
    if w < 280 { 91 } else { 62 }
}

fn seek_track(w: i32, bar_y: i32) -> Rect {
    Rect::new(13, bar_y + 2, w - 26, 17)
}

pub fn seek_hover((w, h): (i32, i32), backing_scale: f64, point: (i32, i32)) -> Option<SeekHover> {
    let layout = Layout::new(w, h, backing_scale);
    let (w, h) = layout.logical;
    if w < 120 || h < 120 {
        return None;
    }
    let bar_y = h - video_bar_height(w);
    let track = seek_track(w, bar_y);
    let logical = layout.logical_point(point);
    if !track.contains(floor(logical)) || bar_y < 62 {
        return None;
    }
    let label_y = bar_y - 30;
    let width = (w - 16)
        .min(SEEK_PREVIEW_WIDTH)
        .min(((label_y - 8) * 16 / 9) + 8);
    let left = (logical.0.round() as i32 - width / 2).clamp(8, w - width - 8);
    let image_height = (width - 8) * 9 / 16;
    let image = Rect::new(left + 4, label_y - image_height, width - 8, image_height);
    Some(SeekHover {
        fraction: ((logical.0 - f64::from(track.x)) / f64::from(track.w)).clamp(0.0, 1.0),
        box_rect: Rect::new(left, image.y - 4, width, image_height + 26),
        image,
        image_bounds: layout.physical_rect(image),
    })
}

fn timeline_preview(f: &mut Frame, t: TimelineView, chapters: &[Chapter]) {
    let title = chapters
        .iter()
        .rev()
        .find(|chapter| chapter.seconds <= t.seconds);
    let mut label = title.map_or_else(
        || time(t.seconds),
        |chapter| format!("{} · {}", time(t.seconds), chapter.title),
    );
    if t.needs_ffmpeg {
        label.push_str(" · Install FFmpeg for thumbnails");
    }
    let outer = t.hover.box_rect;
    let rect = if t.has_image {
        outer
    } else {
        let wide = outer.w.min((label.chars().count() as i32 * 8 + 24).max(74));
        Rect::new(
            outer.x + (outer.w - wide) / 2,
            outer.y + outer.h - 24,
            wide,
            24,
        )
    };
    f.rect(rect, 6, LINE, 0);
    f.rect(
        Rect::new(rect.x + 1, rect.y + 1, rect.w - 2, rect.h - 2),
        5,
        PANEL,
        0,
    );
    let label_y = if t.has_image {
        t.hover.image.y + t.hover.image.h + 11
    } else {
        rect.y + 12
    };
    f.text(
        rect.x + rect.w / 2,
        label_y,
        12,
        5,
        TEXT,
        true,
        &shorten(&label, ((rect.w - 12) / 7).max(5) as usize),
    );
}

fn subtitle_lift(w: i32, controls: bool) -> i32 {
    if controls { video_bar_height(w) + 6 } else { 0 }
}

pub fn subtitle_position((w, h): (i32, i32), backing_scale: f64, controls: bool) -> u8 {
    let (w, h) = Layout::new(w, h, backing_scale).logical;
    ((h - subtitle_lift(w, controls)).max(0) * 100 / h) as u8
}

pub fn draw(mut v: View<'_>) -> Frame {
    let mut f = Frame::new(Layout::new(v.w, v.h, v.backing_scale));
    (v.w, v.h) = f.resolution();
    v.mouse = floor(f.layout.logical_point(v.mouse));
    v.photo_origin = floor(f.layout.logical_point(v.photo_origin));
    v.context_anchor = v
        .context_anchor
        .map(|point| floor(f.layout.logical_point(point)));
    let (w, h) = (v.w, v.h);
    if let Some(editor) = v.editor {
        photo_editor(&mut f, v, editor);
        f.focus_ring(v.focus);
        return f;
    }
    if w < 120 || h < 120 {
        return f;
    }
    let gallery_height = v
        .gallery
        .map_or(0, |gallery| filmstrip_height((w, h), gallery.height));
    let stage = View {
        h: h - gallery_height,
        ..v
    };
    if v.opening.is_none()
        && v.media.kind == Kind::Video
        && let Some(text) = v.caption
    {
        let x = w / 2;
        let scale = f64::from(h) / 720.0;
        let style = v.caption_style;
        let y =
            (h - subtitle_lift(w, v.controls_opacity > 0) - (style.margin * scale).round() as i32)
                .max(h / 4);
        let size = style.size * scale;
        let outline = style.outline * scale;
        let _ = writeln!(
            f.ass,
            "{{\\an2\\pos({x},{y})\\fe-1\\fs{size:.2}\\bord{outline:.2}\\shad0\\1c&HFFFFFF&\\3c&H000000&}}{text}",
        );
    }
    let empty = v.media.kind == Kind::Empty;
    if empty {
        f.rect(Rect::new(0, 0, w, h), 0, "0C0B0A", 0);
    }
    if let Some(elapsed) = v.opening {
        loading_bar(&mut f, v, elapsed);
    } else if empty {
        let inline_history = !v.bookmarks.is_empty() && v.failure.is_none() && w >= 310 && h >= 350;
        let center = if inline_history {
            (h / 3).max(85)
        } else {
            (h / 2 - pixels(24)).max(72)
        };
        let logo_bottom = center - pixels(24);
        let logo_size = (logo_bottom - 48).min(pixels(98));
        if v.menu.is_none() && v.stream.is_none() && v.failure.is_none() && logo_size >= pixels(48)
        {
            f.logo = Some(Rect::new(
                (w - logo_size) / 2,
                logo_bottom - logo_size,
                logo_size,
                logo_size,
            ));
        }
        f.text(
            w / 2,
            center - pixels(21),
            pixels(19),
            8,
            TEXT,
            true,
            "Coffee",
        );
        f.text(
            w / 2,
            center + pixels(6),
            pixels(13),
            8,
            MUTED,
            false,
            "Drop videos, music, or images here to get started.",
        );
        let gap = pixels(7);
        let width = ((w - 2 * gap) / 2).min(pixels(126));
        let left = (w - width * 2 - gap) / 2;
        f.panel_style = true;
        for (i, label, icon, opts, action) in [
            (
                0,
                "Open Files",
                "FolderOpen",
                (true, true),
                Action::OpenFiles,
            ),
            (
                1,
                "Open Streams",
                "Link2",
                (false, true),
                Action::OpenStream,
            ),
        ] {
            f.labeled_button(
                Rect::new(
                    left + i * (width + gap),
                    center + pixels(35),
                    width,
                    pixels(37),
                ),
                label,
                ((width >= 105).then_some(icon), None),
                v,
                opts,
                action,
            );
        }
        if inline_history {
            home_history(&mut f, v, center + pixels(84));
        } else if !v.bookmarks.is_empty() && v.failure.is_none() {
            let width = (w - 16).min(pixels(184));
            f.button(
                Rect::new((w - width) / 2, center + pixels(78), width, pixels(30)),
                "Continue Watching",
                v,
                (false, true),
                Action::Menu(Menu::Continue),
            );
        }
        f.panel_style = false;
    } else if v.media.kind == Kind::Music {
        let y = if v.media.cover {
            (h - bottom_height(v) - pixels(100)).max(63)
        } else {
            h / 2 - pixels(53)
        };
        let music_w = (w - pixels(36)).clamp(100, pixels(430));
        let box_rect = Rect::new(w / 2 - music_w / 2, y, music_w, pixels(92));
        f.rect(box_rect, pixels(12), LINE, 0);
        f.rect(
            Rect::new(box_rect.x + 1, y + 1, music_w - 2, box_rect.h - 2),
            pixels(11),
            PANEL,
            if v.media.cover { 26 } else { 0 },
        );
        f.icon(
            w / 2 - pixels(39),
            y + pixels(15),
            pixels(14),
            "Music2",
            ACCENT,
        );
        f.text(
            w / 2 + pixels(8),
            y + pixels(10),
            pixels(10),
            8,
            ACCENT,
            true,
            "NOW PLAYING",
        );
        f.text(
            w / 2,
            y + pixels(28),
            pixels(20),
            8,
            TEXT,
            true,
            &shorten(&v.media.track, (music_w / pixels(11)) as usize),
        );
        let tags = format!("{}   ·   {}", v.media.artist, v.media.album);
        f.text(
            w / 2,
            y + pixels(62),
            pixels(12),
            8,
            MUTED,
            false,
            &shorten(&tags, (music_w / pixels(7)) as usize),
        );
    }
    let bar = TopBar::new(v);
    if v.controls_opacity > 0 || bar.pinned {
        f.opacity = if bar.pinned { 255 } else { v.controls_opacity };
        f.interactive = bar.pinned || v.controls_interactive;
        top(&mut f, v, &bar);
    }
    if v.controls_opacity > 0 {
        f.opacity = v.controls_opacity;
        f.interactive = v.controls_interactive;
        if v.opening.is_none() && v.failure.is_none() && (v.live_available || v.live_playing) {
            live_badge(&mut f, v, bar.height);
        }
        if gallery_height == 0 {
            bottom(&mut f, v);
        }
        if let Some(timeline) = v.timeline {
            timeline_preview(&mut f, timeline, v.chapters);
        }
        if v.resize_grips {
            resize_grips(&mut f, w, h);
        }
    }
    f.opacity = 255;
    f.interactive = true;
    if let Some(gallery) = v.gallery
        && gallery_height > 0
    {
        filmstrip(
            &mut f,
            View {
                h: h - bottom_height(v),
                ..v
            },
            gallery,
            gallery_height,
        );
        // The gallery and navigation bar stay in place even when the
        // controls over the actual photo fade away.
        bottom(&mut f, v);
    }
    if v.buffering && v.opening.is_none() && !empty && v.menu.is_none() {
        let status = if is_stream(&v.media.path) {
            "Buffering stream"
        } else {
            "Waiting for the file or decoder"
        };
        let width = pixels(238).min(w - 12);
        f.rect(
            Rect::new((w - width) / 2, h / 2 - pixels(21), width, pixels(42)),
            pixels(9),
            PANEL,
            16,
        );
        f.text(
            w / 2,
            h / 2,
            pixels(13),
            5,
            TEXT,
            false,
            &shorten(status, (width / 7) as usize),
        );
    }
    if v.menu.is_none() && v.stream.is_none() && v.opening.is_none() {
        if let Some(failure) = v.failure {
            failure_panel(&mut f, v, failure, bar.height + 10);
        }
        if v.tooltips && v.timeline.is_none() {
            f.tooltip(v);
        }
    }
    if let Some(menu) = v.menu {
        f.panel_start = Some(f.hits.len());
        f.panel_style = true;
        if menu == Menu::Prepare {
            if let Some(prepare) = v.prepare {
                prepare_panel(&mut f, v, prepare, &bar);
            }
        } else {
            menu_panel(&mut f, stage, menu, &bar);
        }
        f.panel_style = false;
    }
    if !v.toast.is_empty() {
        let wide = pixels(v.toast.chars().count().min(300) as i32 * 7 + 24)
            .clamp(100, (w - pixels(24)).max(100));
        let r = Rect::new(
            w - wide - pixels(12),
            stage.h - bottom_height(stage) - pixels(47),
            wide,
            pixels(35),
        );
        f.rect(r, pixels(7), "32231B", 9);
        f.text(
            r.x + pixels(11),
            r.y + pixels(8),
            pixels(13),
            7,
            TEXT,
            false,
            &shorten(v.toast, (wide / pixels(7)).saturating_sub(3) as usize),
        );
    }
    if let Some(stream) = v.stream {
        stream_panel(&mut f, v, stream);
    }
    f.focus_ring(v.focus);
    f
}

fn live_badge(f: &mut Frame, v: View<'_>, top_height: i32) {
    let (left, top) = v.photo_origin;
    let (width, height) = (pixels(78), pixels(30));
    let x = (left.max(0) + pixels(8)).min(v.w - width - pixels(8));
    let y = (top.max(top_height) + pixels(8))
        .min((v.h - bottom_height(v) - height - pixels(4)).max(top_height));
    let rect = Rect::new(x, y, width, height);
    f.panel_style = true;
    f.labeled_button(
        rect,
        if v.live_playing { "Stop" } else { "LIVE" },
        (
            Some(if v.live_playing {
                "Square"
            } else {
                "LivePhoto"
            }),
            None,
        ),
        v,
        (v.live_playing, true),
        Action::LivePhoto,
    );
    f.panel_style = false;
}

fn home_history(f: &mut Frame, v: View<'_>, y: i32) {
    let width = (v.w - 24).min(pixels(430));
    let x = (v.w - width) / 2;
    let end = v.h - bottom_height(v) - 10;
    let count = ((end - y - 34) / 29).clamp(1, 3) as usize;
    f.button(
        Rect::new(x, y, width, 26),
        "Continue Watching",
        v,
        (false, true),
        Action::Menu(Menu::Continue),
    );
    for (index, mark) in v.bookmarks.iter().take(count).enumerate() {
        let top = y + 30 + index as i32 * 29;
        let row = Rect::new(x, top, width - 32, 26);
        if row.contains(v.mouse) {
            f.rect(row, 5, PANEL, 0);
        }
        let progress = bookmark_progress(mark);
        f.text(x + 7, top + 6, 12, 7, ACCENT, false, &progress);
        let inset = (progress.chars().count() as i32 * 7 + 20).max(56);
        f.text(
            x + inset,
            top + 6,
            12,
            7,
            TEXT,
            false,
            &shorten(&mark.label(), ((row.w - inset - 5) / 7).max(4) as usize),
        );
        f.hit(row, Action::ResumeSaved(mark.source.clone()));
        f.icon_button(
            Rect::new(x + width - 29, top, 27, 26),
            "Info",
            v,
            false,
            true,
            Action::HistoryDetails(mark.source.clone()),
        );
    }
}

fn bookmark_progress(mark: &Bookmark) -> String {
    let position = time(mark.seconds);
    mark.duration
        .filter(|duration| duration.is_finite() && *duration > mark.seconds)
        .map_or_else(
            || position.clone(),
            |duration| format!("{position} / {}", time(duration)),
        )
}

fn failure_panel(f: &mut Frame, v: View<'_>, failure: FailureView<'_>, y: i32) {
    let width = (v.w - 20).min(pixels(471));
    let x = (v.w - width) / 2;
    let limit = ((width - 38) / 7).max(7) as usize;
    let height = 96;
    f.rect(Rect::new(x, y, width, height), 9, LINE, 0);
    f.rect(Rect::new(x + 1, y + 1, width - 2, height - 2), 8, PANEL, 0);
    f.hit(Rect::new(x, y, width, height), Action::Scroll(0));
    let title = if failure.source.is_empty() {
        "Couldn’t play this item".into()
    } else {
        format!("Couldn’t play this item · {}", display_name(failure.source))
    };
    f.text(x + 11, y + 11, 12, 7, ACCENT, true, &shorten(&title, limit));
    f.text(
        x + 11,
        y + 33,
        12,
        7,
        MUTED,
        false,
        &shorten(failure.message, limit),
    );
    f.icon_button(
        Rect::new(x + width - 25, y + 2, 23, 23),
        "X",
        v,
        false,
        true,
        Action::DismissFailure,
    );
    let button_w = (width - 28).min(122);
    f.button(
        Rect::new(x + 10, y + 57, button_w, 29),
        if failure.missing {
            "Locate File"
        } else {
            "Retry"
        },
        v,
        (true, true),
        if failure.missing {
            Action::LocateFailure
        } else {
            Action::RetryFailure
        },
    );
    if failure.can_skip && width >= 180 {
        f.button(
            Rect::new(
                x + button_w + 16,
                y + 57,
                (width - button_w - 26).min(90),
                29,
            ),
            "Skip",
            v,
            (false, true),
            Action::SkipFailure,
        );
    }
}

fn loading_bar(f: &mut Frame, v: View<'_>, elapsed: Duration) {
    let (w, h) = (v.w, v.h);
    let width = pixels(220).min(w - 16);
    let center = w / 2;
    let y = h / 2 - 12;
    f.rect(
        Rect::new(center - width / 2, y - pixels(30), width, pixels(94)),
        pixels(9),
        PANEL,
        9,
    );
    f.text(
        center,
        y - pixels(10),
        pixels(13),
        5,
        TEXT,
        true,
        "Loading media",
    );
    let track = Rect::new(
        center - (width - 32) / 2,
        y + pixels(11),
        width - 32,
        pixels(5),
    );
    f.rect(track, 2, LINE, 0);
    let segment = track.w / 3;
    let phase = (elapsed.as_millis() % 1_600) as i32;
    let slide = phase.min(1_600 - phase);
    let offset = (track.w - segment) * slide / 800;
    f.rect(
        Rect::new(track.x + offset, track.y, segment, track.h),
        2,
        ACCENT,
        0,
    );
    let button = Rect::new(center - 40, y + 30, 80, 29);
    f.button(button, "Cancel", v, (false, true), Action::CancelOpen);
}

fn photo_editor(f: &mut Frame, v: View<'_>, editor: &Editor) {
    let enabled = !editor.saving && !v.picking_file && !editor.confirm_close;
    let video = editor.video_crop();
    let can_export = enabled && (editor.crop_size().is_some() == video);
    let photo_controls = [
        ("Crop", Edit::Tool(Tool::Crop)),
        ("Pencil", Edit::Tool(Tool::Pencil)),
        ("RotateCcw", Edit::RotateLeft),
        ("RotateCw", Edit::RotateRight),
        ("FlipHorizontal2", Edit::FlipHorizontal),
        ("FlipVertical2", Edit::FlipVertical),
        ("Copy", Edit::Copy),
        ("Undo2", Edit::Undo),
    ];
    let controls: &[_] = if video { &[] } else { &photo_controls };
    let save_width = if v.w >= 200 { 86 } else { 34 };
    let paired_width = save_width + 6 + 70;
    let tools_top = if !video && v.w < paired_width + 51 {
        43
    } else {
        8
    };
    let reserved = if tools_top == 8 { paired_width + 6 } else { 0 };
    let columns = ((v.w - 16 - reserved) / 35).clamp(1, controls.len().max(1) as i32);
    let tools_end = (tools_top + (controls.len() as i32 + columns - 1) / columns * 35).max(43);
    let pencil = editor.tool == Some(Tool::Pencil);
    let split = v.w < 312;
    let color_cols = ((v.w - 16) / 26).clamp(1, 6);
    let color_rows = (6 + color_cols - 1) / color_cols;
    let width_cols = ((v.w - 16) / 35).clamp(1, 4);
    let width_rows = (4 + width_cols - 1) / width_cols;
    let header = (tools_end
        + if pencil {
            if split {
                color_rows * 28 + width_rows * 28
            } else {
                28
            }
        } else {
            0
        })
    .max(if editor.confirm_close && v.w < 198 {
        77
    } else {
        43
    });
    let footer = (v.h - 43).max(0);
    let (iw, ih) = editor.size();
    let mut image = Rect::new(0, 0, 0, 0);
    if v.w > 24 && footer > header + 14 {
        let room = (v.w - 20, footer - header - 12);
        let scale = (f64::from(room.0) / f64::from(iw)).min(f64::from(room.1) / f64::from(ih));
        let iw = (f64::from(iw) * scale).round().max(1.0) as i32;
        let ih = (f64::from(ih) * scale).round().max(1.0) as i32;
        let base = ((v.w - iw) / 2, header + 6 + (room.1 - ih) / 2, iw, ih);
        let canvas = (10, header + 6, room.0, room.1);
        let view = editor.viewport(base, canvas);
        let (x, y, w, h) = view.visible;
        image = Rect::new(x, y, w, h);
        f.edit_bounds =
            Some(view.map(|(x, y, w, h)| f.layout.physical_rect(Rect::new(x, y, w, h))));
    }
    for rect in [
        Rect::new(0, 0, v.w, image.y),
        Rect::new(0, image.y, image.x, image.h),
        Rect::new(image.x + image.w, image.y, v.w - image.x - image.w, image.h),
        Rect::new(0, image.y + image.h, v.w, v.h - image.y - image.h),
    ] {
        f.rect(rect, 0, "0C0B0A", 0);
    }
    f.rect(Rect::new(0, 0, v.w, header), 0, BAR, 0);
    f.rect(Rect::new(0, footer, v.w, 43), 0, BAR, 0);
    if editor.confirm_close {
        let stacked = v.w < 198;
        let button_x = (v.w - if stacked { 114 } else { 182 }).max(8);
        if button_x >= 175 {
            f.text(12, 17, 12, 7, TEXT, true, "Discard unsaved edits?");
        }
        f.button(
            Rect::new(button_x, 8, 106, 30),
            "Keep editing",
            v,
            (true, true),
            Action::PhotoEdit(Edit::KeepEditing),
        );
        f.button(
            Rect::new(v.w - 8 - 70, if stacked { 42 } else { 8 }, 70, 30),
            "Discard",
            v,
            (false, true),
            Action::PhotoEdit(Edit::Close),
        );
        return;
    }
    for (i, (icon, edit)) in controls.iter().copied().enumerate() {
        let i = i as i32;
        let active = matches!(edit, Edit::Tool(tool) if Some(tool) == editor.tool);
        f.icon_button(
            Rect::new(
                8 + (i % columns) * 35,
                tools_top + (i / columns) * 35,
                32,
                30,
            ),
            icon,
            v,
            active,
            enabled
                && (edit != Edit::Copy || can_export)
                && (edit != Edit::Undo || editor.can_undo()),
            Action::PhotoEdit(edit),
        );
    }
    if video && v.w >= 340 {
        f.text(48, 16, 12, 7, TEXT, true, "Crop video without re-encoding");
    }
    let save = Rect::new(v.w - 8 - save_width, 8, save_width, 30);
    f.button(
        Rect::new(save.x - 6 - 70, save.y, 70, save.h),
        "Discard",
        v,
        (false, enabled),
        Action::PhotoEdit(Edit::Close),
    );
    if save_width > 34 {
        f.labeled_button(
            save,
            if video { "Save crop" } else { "Save copy" },
            (Some("Save"), None),
            v,
            (can_export, can_export),
            Action::PhotoEdit(Edit::Save),
        );
    } else {
        f.icon_button(
            save,
            "Save",
            v,
            can_export,
            can_export,
            Action::PhotoEdit(Edit::Save),
        );
    }
    if pencil {
        for (index, (_, color, _)) in photo_edit::COLORS.iter().enumerate() {
            let i = index as i32;
            let r = Rect::new(
                8 + i % color_cols * 26,
                tools_end + i / color_cols * 28,
                24,
                24,
            );
            let highlight = index == editor.color || (r.contains(v.mouse) && enabled);
            f.rect(r, 6, if highlight { ACCENT } else { LINE }, 0);
            f.rect(Rect::new(r.x + 3, r.y + 3, 18, 18), 4, color, 0);
            if enabled {
                f.hit(r, Action::PhotoEdit(Edit::Color(index)));
            }
        }
        let (left, y) = if split {
            (8, tools_end + color_rows * 28)
        } else {
            (168, tools_end)
        };
        for (i, width) in photo_edit::WIDTHS.into_iter().enumerate() {
            let i = i as i32;
            f.button(
                Rect::new(left + i % width_cols * 35, y + i / width_cols * 28, 33, 24),
                &format!("{width}px"),
                v,
                (width == editor.width, enabled),
                Action::PhotoEdit(Edit::Width(width)),
            );
        }
    }
    {
        let crop = editor.crop_bounds();
        let mut space = v.w - 20;
        if crop.is_some() && !video {
            let width = 102.min(space);
            f.button(
                Rect::new(v.w - width - 8, footer + 6, width, 30),
                "Apply crop",
                v,
                (enabled, enabled),
                Action::PhotoEdit(Edit::ApplyCrop),
            );
            space -= width + 6;
        }
        if space >= 35 {
            let status = if editor.saving {
                if video {
                    "Checking headers and copying video streams"
                } else {
                    "Saving photo"
                }
                .into()
            } else if v.picking_file {
                "Choose where to save the video copy".into()
            } else if !v.toast.is_empty() {
                v.toast.to_owned()
            } else if let Some((x, y, w, h)) = crop {
                format!("{w} × {h} · Offset {x}, {y} · Drag the box or its handles")
            } else if video {
                "Drag to select the area to keep · Hidden edges remain in the file".into()
            } else if editor.tool == Some(Tool::Crop) {
                "Drag to select the area to keep".into()
            } else if pencil {
                format!(
                    "Pencil · {} · {} px · Drag to draw",
                    photo_edit::COLORS[editor.color].0,
                    editor.width
                )
            } else {
                format!(
                    "{iw} × {ih}{}",
                    if editor.changed() {
                        " · Unsaved edits"
                    } else {
                        ""
                    }
                )
            };
            f.text(
                10,
                footer + 13,
                12,
                7,
                MUTED,
                false,
                &shorten(&status, (space / 7) as usize),
            );
        }
    }
    if v.tooltips {
        f.tooltip(v);
    }
}

fn prepare_panel(f: &mut Frame, v: View<'_>, prepare: PrepareView<'_>, bar: &TopBar) {
    let width = (v.w - 20).min(pixels(380));
    let (x, y) = bar.panel_origin(v.w, width, TopAction::Prepare);
    let running = match prepare.status {
        Some(Status::Running(method, progress)) => Some((*method, *progress)),
        _ => None,
    };
    let base = pixels(if running.is_some() { 103 } else { 77 });
    let panel_room = (v.h - bottom_height(v) - y - 4).max(base);
    let line_width = ((width - pixels(24)) / pixels(7)).max(8) as usize;
    let filename = &format!("MP4: {}", prepare.file_name);
    let destination = if prepare.in_cache {
        "Saves to Coffee’s user cache."
    } else {
        "Saves the MP4 next to the original."
    };
    let (messages, action, label, primary): (&[&str], _, _, _) = match prepare.status {
        Some(Status::Running(method, _)) => (
            &[
                if *method == Method::Reuse {
                    "Saving your previous copy as an MP4."
                } else {
                    "Making a reusable 1080p SDR copy."
                },
                destination,
                filename,
            ],
            Action::CancelPreparation,
            "Cancel",
            false,
        ),
        _ if prepare.playing => (
            &[
                "Playing the 1080p SDR copy.",
                "Audio and subtitles are still from the original.",
            ],
            Action::PlayOriginal,
            "Use original",
            false,
        ),
        _ if prepare.ready() => (
            &[
                "The 1080p SDR copy is ready.",
                filename,
                "The original audio and subtitles are kept.",
            ],
            Action::PlayPrepared,
            "Play prepared",
            true,
        ),
        Some(Status::Failed(error)) => (
            &["Couldn’t prepare this video.", error],
            Action::StartPreparation,
            "Retry",
            true,
        ),
        Some(Status::Cancelled) => (
            &["Preparation canceled. No copy was saved."],
            Action::StartPreparation,
            "Start",
            true,
        ),
        _ if prepare.legacy => (
            &[
                "Save your previous copy next to the original, without re-encoding.",
                filename,
            ],
            Action::StartPreparation,
            "Save copy",
            true,
        ),
        _ => (
            &[
                "Makes a reusable 1080p SDR copy for smoother playback.",
                destination,
                filename,
                "Uses the GPU when available and pauses this video while it works.",
                "Your original stays untouched.",
            ],
            Action::StartPreparation,
            "Start",
            true,
        ),
    };
    let line_height = pixels(15);
    let mut lines = Vec::new();
    for message in messages {
        let mut line = String::new();
        for word in message.split_whitespace() {
            if !line.is_empty() && line.chars().count() + word.chars().count() + 1 > line_width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    let rows = ((panel_room - base) / line_height).clamp(0, 7) as usize;
    lines.truncate(rows);
    let height = base + lines.len() as i32 * line_height;
    f.rect(Rect::new(x, y, width, height), pixels(9), LINE, 0);
    f.rect(
        Rect::new(x + 1, y + 1, width - 2, height - 2),
        pixels(8),
        PANEL,
        0,
    );
    f.hit(Rect::new(x, y, width, height), Action::Scroll(0));
    f.text(
        x + pixels(12),
        y + pixels(11),
        pixels(10),
        7,
        ACCENT,
        true,
        &shorten(
            "SMOOTH PLAYBACK",
            ((width - pixels(34)) / pixels(6)).max(7) as usize,
        ),
    );
    f.icon_button(
        Rect::new(x + width - pixels(25), y + 2, pixels(23), pixels(23)),
        "X",
        v,
        false,
        true,
        Action::Escape,
    );
    for (i, line) in lines.iter().enumerate() {
        f.text(
            x + pixels(12),
            y + pixels(31) + i as i32 * line_height,
            pixels(12),
            7,
            MUTED,
            false,
            &shorten(line, line_width),
        );
    }
    if let Some((method, progress)) = running {
        let left = x + pixels(12);
        let status_y = y + height - pixels(67);
        let bar_w = width - pixels(24);
        let fraction = progress.fraction().unwrap_or_default();
        let timing = if fraction >= 0.995 {
            "Finishing".into()
        } else if let Some(eta) = progress.eta() {
            format!("ETA {}", time(eta))
        } else {
            "Estimating ETA".into()
        };
        let status = format!(
            "{} · {}% · {timing}",
            match method {
                Method::Gpu => "GPU-assisted",
                Method::Cpu => "CPU",
                Method::Reuse => "Copying",
            },
            (fraction * 100.0).floor().min(99.0) as u8,
        );
        f.text(
            left,
            status_y,
            pixels(11),
            7,
            TEXT,
            true,
            &shorten(&status, line_width),
        );
        f.rect(
            Rect::new(left, status_y + pixels(16), bar_w, pixels(5)),
            2,
            LINE,
            0,
        );
        f.rect(
            Rect::new(
                left,
                status_y + pixels(16),
                (bar_w as f64 * fraction).round() as i32,
                pixels(5),
            ),
            2,
            ACCENT,
            0,
        );
    }
    let button_w = pixels(115).min(width - pixels(20));
    f.button(
        Rect::new(
            x + width - button_w - pixels(10),
            y + height - pixels(37),
            button_w,
            pixels(29),
        ),
        label,
        v,
        (primary, true),
        action,
    );
    if running.is_none()
        && !prepare.in_cache
        && !prepare.playing
        && !prepare.ready()
        && width >= 181
    {
        let cache_w = (width - button_w - 25).min(pixels(115));
        f.button(
            Rect::new(x + pixels(10), y + height - pixels(37), cache_w, pixels(29)),
            "Use cache",
            v,
            (false, true),
            Action::PrepareInCache,
        );
    }
}

fn stream_panel(f: &mut Frame, v: View<'_>, stream: StreamView<'_>) {
    f.hits.clear();
    f.panel_start = Some(0);
    f.row_hits = None;
    f.seek = None;
    f.volume = None;
    f.panel_style = true;
    f.rect(Rect::new(0, 0, v.w, v.h), 0, "0C0B0A", 105);
    f.hit(Rect::new(0, 0, v.w, v.h), Action::Scroll(0));
    let width = (v.w - 24).min(pixels(405));
    let compact = v.h < pixels(205);
    let base = pixels(if compact { 108 } else { 151 });
    let heading_h = pixels(23);
    let row_h = pixels(26);
    let visible = ((v.h - base - heading_h - pixels(10)) / row_h)
        .clamp(0, 5)
        .min(stream.recent.len() as i32) as usize;
    let offset = stream.history_offset.min(stream.recent.len() - visible);
    let height = base
        + if visible == 0 {
            0
        } else {
            heading_h + visible as i32 * row_h
        };
    let x = (v.w - width) / 2;
    let y = ((v.h - height) / 2).max(0);
    f.rect(Rect::new(x, y, width, height), 10, LINE, 0);
    f.rect(Rect::new(x + 1, y + 1, width - 2, height - 2), 9, PANEL, 0);
    f.text(x + 14, y + 12, pixels(14), 7, TEXT, true, "Open stream");
    if !compact {
        f.text(
            x + 14,
            y + 37,
            pixels(11),
            7,
            if stream.invalid { "FF9D85" } else { MUTED },
            false,
            &shorten(
                if stream.invalid {
                    "Enter a supported stream URL."
                } else {
                    "Enter a media URL or device address."
                },
                ((width - 28) / 7).max(1) as usize,
            ),
        );
    }
    let input = Rect::new(x + 13, y + if compact { 37 } else { 62 }, width - 26, 32);
    f.rect(input, 5, if stream.invalid { "C16851" } else { ACCENT }, 30);
    f.rect(
        Rect::new(input.x + 1, input.y + 1, input.w - 2, input.h - 2),
        4,
        if stream.all { "553628" } else { "14100E" },
        0,
    );
    let limit = ((input.w - 20) / 7).max(3) as usize;
    let mut suffix: Vec<_> = stream
        .before
        .chars()
        .rev()
        .take(limit.saturating_sub(1))
        .collect();
    suffix.reverse();
    let before: String = suffix.into_iter().collect();
    let room = limit.saturating_sub(before.chars().count() + 1);
    let after = if room == 0 {
        String::new()
    } else {
        shorten(stream.after, room)
    };
    let url = format!("{before}{}{after}", if stream.all { "" } else { "│" });
    f.text(input.x + 8, input.y + 8, pixels(12), 7, TEXT, false, &url);
    if visible > 0 {
        let y = input.y + input.h + 7;
        let paged = visible < stream.recent.len();
        f.text(
            input.x + 1,
            y + heading_h / 2,
            pixels(10),
            4,
            ACCENT,
            true,
            if paged && width < 180 {
                "Recent"
            } else {
                "Recently streamed"
            },
        );
        if paged {
            let right = input.x + input.w;
            for (column, icon, target, enabled) in [
                (2, "ChevronUp", offset.saturating_sub(1), offset > 0),
                (
                    1,
                    "ChevronDown",
                    offset + 1,
                    offset + visible < stream.recent.len(),
                ),
            ] {
                f.icon_button(
                    Rect::new(right - column * 23, y, 23, heading_h),
                    icon,
                    v,
                    false,
                    enabled,
                    Action::ScrollStream(target),
                );
            }
        }
        for (i, url) in stream.recent.iter().enumerate().skip(offset).take(visible) {
            let r = Rect::new(
                input.x,
                y + heading_h + (i - offset) as i32 * row_h,
                input.w,
                row_h - 2,
            );
            f.rect(
                r,
                4,
                if r.contains(v.mouse) {
                    "402D22"
                } else {
                    "2A211B"
                },
                0,
            );
            f.text(
                r.x + 8,
                r.y + r.h / 2,
                pixels(11),
                4,
                TEXT,
                false,
                &shorten(
                    &crate::history::stream_label(url),
                    ((r.w - 16) / 7).max(1) as usize,
                ),
            );
            f.hit(r, Action::RecallStream(i));
        }
    }
    let button_w = ((width - 33) / 2).min(100);
    let button_y = y + height - 43;
    f.button(
        Rect::new(x + width - (button_w + 13) * 2 + 5, button_y, button_w, 30),
        "Cancel",
        v,
        (false, true),
        Action::CancelStream,
    );
    f.button(
        Rect::new(x + width - button_w - 13, button_y, button_w, 30),
        "Open stream",
        v,
        (true, true),
        Action::SubmitStream,
    );
}

fn resize_grips(f: &mut Frame, w: i32, h: i32) {
    let color = "6B594C";
    for (x, side) in [(2, 2), (w - 10, w - 3)] {
        for (y, top) in [(2, 2), (h - 10, h - 3)] {
            f.rect(Rect::new(x, top, 8, 1), 0, color, 35);
            f.rect(Rect::new(side, y, 1, 8), 0, color, 35);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TopAction {
    Edit,
    Slideshow,
    Prepare,
    Resume,
    Restart,
}

impl TopAction {
    fn width(self) -> i32 {
        match self {
            Self::Edit => 74,
            Self::Slideshow => 137,
            Self::Prepare => 148,
            Self::Resume => 160,
            Self::Restart => 88,
        }
    }

    fn draw(self, f: &mut Frame, v: View<'_>, rect: Rect) {
        let resume_label;
        let (label, icon, chevron, active, action) = match self {
            Self::Edit => ("Edit", Some("Pencil"), false, false, Action::EditPhoto),
            Self::Slideshow => (
                if v.slideshow_playing {
                    "Stop slideshow"
                } else {
                    "Slideshow"
                },
                Some(if v.slideshow_playing {
                    "Square"
                } else {
                    "Play"
                }),
                !v.slideshow_playing,
                v.slideshow_playing || v.menu.is_some_and(Menu::is_slideshow),
                if v.slideshow_playing {
                    Action::StopSlideshow
                } else {
                    Action::Menu(Menu::Slideshow)
                },
            ),
            Self::Prepare => (
                "Smooth Playback",
                None,
                true,
                v.menu == Some(Menu::Prepare)
                    || v.prepare
                        .is_some_and(|p| matches!(p.status, Some(Status::Running(..)))),
                Action::Menu(Menu::Prepare),
            ),
            Self::Resume => {
                let Some(seconds) = v.resume else { return };
                resume_label = format!("Resume from {}", time(seconds));
                (
                    resume_label.as_str(),
                    None,
                    false,
                    true,
                    Action::Resume(seconds),
                )
            }
            Self::Restart => (
                "Start over",
                Some("RotateCcw"),
                false,
                false,
                Action::StartOver,
            ),
        };
        if rect.w == 30 {
            let icon = icon.unwrap_or(if self == Self::Prepare {
                "SquarePlay"
            } else {
                "Play"
            });
            f.icon_button(rect, icon, v, active, true, action);
        } else {
            let icon = if self == Self::Restart { None } else { icon };
            f.labeled_button(
                rect,
                label,
                (icon, chevron.then_some("ChevronDown")),
                v,
                (active, true),
                action,
            );
        }
    }
}

struct TopBar {
    open: Rect,
    actions: [Option<(TopAction, Rect)>; 3],
    right: i32,
    title_end: i32,
    height: i32,
    window_size: i32,
    update: bool,
    about: bool,
    shortcuts: bool,
    pinned: bool,
}

impl TopBar {
    fn new(v: View<'_>) -> Self {
        let resume =
            v.resume.is_some() && v.opening.is_none() && v.menu.is_none() && v.stream.is_none();
        let prepare = v.prepare.is_some_and(|p| p.suggested);
        let actions = if v.slideshow_playing {
            [Some(TopAction::Slideshow), None, None]
        } else if v.live_playing {
            [None; 3]
        } else if v.media.kind == Kind::Image {
            [
                v.opening.is_none().then_some(TopAction::Edit),
                v.photo_position.is_some().then_some(TopAction::Slideshow),
                None,
            ]
        } else {
            [
                resume.then_some(TopAction::Resume),
                resume.then_some(TopAction::Restart),
                prepare.then_some(TopAction::Prepare),
            ]
        };
        let count = actions.iter().flatten().count() as i32;
        let gaps = (count - 1).max(0) * TOP_GAP;
        let compact_width = count * 30 + gaps;
        let labeled_width = actions
            .iter()
            .flatten()
            .map(|action| action.width())
            .sum::<i32>()
            + gaps;
        let window_size = if v.fullscreen || v.native_titlebar {
            0
        } else if v.w < 150 {
            24
        } else {
            30
        };
        let right = v.w
            - match window_size {
                0 => 8,
                24 => 80,
                _ => 100,
            };
        let open_width = if right - OPEN_LEFT - OPEN_WIDTH - 6 >= compact_width {
            OPEN_WIDTH
        } else {
            30
        };
        let left = OPEN_LEFT + open_width + 6;
        let wrap = count > 0 && right - left < compact_width;
        let spare = right
            - left
            - if wrap || count == 0 {
                0
            } else {
                compact_width + 6
            };
        let shortcuts = spare >= 34;
        let about = spare >= 67;
        let update = v.update.is_some() && spare >= 164;
        let end = right
            - if update {
                166
            } else if about {
                73
            } else if shortcuts {
                40
            } else {
                0
            };
        let labeled = !wrap && end - left >= labeled_width + if v.w > 370 { 118 } else { 0 };
        let mut x = if wrap { v.w - 8 } else { end }
            - if labeled {
                labeled_width
            } else {
                compact_width
            };
        let y = if wrap { TOP_HEIGHT + 1 } else { 7 };
        let title_end = if wrap { end } else { x };
        let actions = actions.map(|action| {
            action.map(|action| {
                let w = if labeled { action.width() } else { 30 };
                let rect = Rect::new(x, y, w, 30);
                x += w + TOP_GAP;
                (action, rect)
            })
        });
        Self {
            open: Rect::new(OPEN_LEFT, 7, open_width, 30),
            actions,
            right,
            title_end,
            height: if wrap { TOP_HEIGHT + 36 } else { TOP_HEIGHT },
            window_size,
            update,
            about,
            shortcuts,
            pinned: resume || (v.live_playing && !v.slideshow_playing),
        }
    }

    fn anchor(&self, action: TopAction) -> Option<Rect> {
        self.actions
            .iter()
            .flatten()
            .find_map(|&(item, rect)| (item == action).then_some(rect))
    }

    fn panel_origin(&self, window_width: i32, width: i32, action: TopAction) -> (i32, i32) {
        let right = self
            .anchor(action)
            .map_or(window_width - 10, |rect| rect.x + rect.w);
        (
            (right - width).clamp(10, window_width - width - 10),
            self.height + 4,
        )
    }
}

fn top(f: &mut Frame, v: View<'_>, bar: &TopBar) {
    f.rect(Rect::new(0, 0, v.w, bar.height), 0, BAR, 9);
    f.rect(Rect::new(0, bar.height - 1, v.w, 1), 0, LINE, 0);
    f.hit(Rect::new(0, 0, v.w, bar.height), Action::DragWindow);
    if bar.open.w == OPEN_WIDTH {
        f.labeled_button(
            bar.open,
            "Open",
            (Some("FolderOpen"), Some("ChevronDown")),
            v,
            (false, true),
            Action::Menu(Menu::Open),
        );
    } else {
        f.icon_button(
            bar.open,
            "FolderOpen",
            v,
            v.menu == Some(Menu::Open),
            true,
            Action::Menu(Menu::Open),
        );
    }
    if v.w > 370 {
        let tag = match v.media.kind {
            Kind::Empty => "NO MEDIA",
            Kind::Music => "AUDIO FILE",
            Kind::Image => "IMAGE",
            Kind::Video if is_stream(&v.media.path) => "STREAM",
            _ => "FILE",
        };
        let badge = Rect::new(
            bar.open.x + bar.open.w + 12,
            12,
            tag.chars().count() as i32 * 7 + 10,
            20,
        );
        if badge.x + badge.w + 6 <= bar.title_end {
            f.rect(badge, 4, "2C241E", 0);
            f.text(badge.x + badge.w / 2, badge.y + 10, 9, 5, MUTED, true, tag);
            let x = badge.x + badge.w + 10;
            let chars = (bar.title_end - x - 6) / 7;
            if chars >= 2 {
                f.text(
                    x,
                    15,
                    12,
                    7,
                    TEXT,
                    false,
                    &shorten(&v.media.title, chars as usize),
                );
            }
        }
    }
    for &(action, rect) in bar.actions.iter().flatten() {
        action.draw(f, v, rect);
    }
    if bar.update
        && let Some(update) = v.update
    {
        let text = update
            .progress
            .map_or_else(|| "Update".to_owned(), |percent| format!("↓ {percent}%"));
        f.button(
            Rect::new(bar.right - 161, 7, 85, 30),
            &text,
            v,
            (true, update.progress.is_none()),
            Action::Update,
        );
    }
    for (show, offset, icon, menu) in [
        (bar.about, 67, "Info", Menu::About),
        (bar.shortcuts, 34, "Keyboard", Menu::Shortcuts),
    ] {
        if !show {
            continue;
        }
        f.icon_button(
            Rect::new(bar.right - offset, 7, 30, 30),
            icon,
            v,
            v.menu == Some(menu),
            true,
            Action::Menu(menu),
        );
    }
    if bar.window_size > 0 {
        for (offset, icon, action) in [
            (3, "Minus", Action::Minimize),
            (2, "Square", Action::Maximize),
            (1, "X", Action::Quit),
        ] {
            f.icon_button(
                Rect::new(v.w - 3 - offset * bar.window_size, 7, bar.window_size, 30),
                icon,
                v,
                false,
                true,
                action,
            );
        }
    }
}

fn bottom(f: &mut Frame, v: View<'_>) {
    let height = bottom_height(v);
    let y = v.h - height;
    let image = v.media.kind == Kind::Image;
    let none = v.media.kind == Kind::Empty;
    f.rect(Rect::new(0, y, v.w, height), 0, BAR, 9);
    f.rect(Rect::new(0, y, v.w, 1), 0, LINE, 0);
    f.hit(Rect::new(0, y, v.w, height), Action::ClickBar);
    let row = y + if image { 4 } else { 20 };
    let right_row = row;
    let photo_settings = v.w >= 225;
    if !image {
        let slider = seek_track(v.w, y);
        let bar_w = slider.w;
        f.rect(Rect::new(13, y + 9, bar_w, 4), 2, "514944", 0);
        if v.duration > 0.0 {
            let portion = (v.position / v.duration).clamp(0.0, 1.0);
            let buffered = ((v.position + v.buffered) / v.duration).clamp(0.0, 1.0);
            f.rect(
                Rect::new(13, y + 9, (bar_w as f64 * buffered) as i32, 4),
                2,
                "856F61",
                0,
            );
            let progress = (bar_w as f64 * portion) as i32;
            f.rect(Rect::new(13, y + 9, progress, 4), 2, ACCENT, 0);
            f.rect(Rect::new(10 + progress, y + 6, 9, 9), 4, "F5B78D", 0);
            for chapter in v
                .chapters
                .iter()
                .filter(|chapter| chapter.seconds > 0.0 && chapter.seconds < v.duration)
            {
                let mark = (bar_w as f64 * chapter.seconds / v.duration).round() as i32;
                f.rect(Rect::new(13 + mark, y + 7, 2, 8), 1, TEXT, 10);
            }
            if f.interactive && v.menu.is_none() && v.seekable {
                f.seek = Some(slider);
            }
        }
        f.icon_button(
            Rect::new(9, row, 34, 32),
            if v.paused || none { "Play" } else { "Pause" },
            v,
            !none,
            !none,
            Action::Play,
        );
    }
    if !image && v.w < 680 {
        compact_video_controls(f, v, row, none);
        return;
    }
    let x = if image { 9 } else { 44 };
    let (index, total) = v
        .photo_position
        .unwrap_or((v.media.index.unwrap_or(0), v.media.playlist.len()));
    let repeat = if image || v.live_playing {
        RepeatMode::Off
    } else {
        v.repeat
    };
    f.icon_button(
        Rect::new(x, row, 32, 32),
        "SkipBack",
        v,
        false,
        !none && repeat.adjacent(index, total, -1).is_some(),
        Action::Previous,
    );
    f.icon_button(
        Rect::new(x + 33, row, 32, 32),
        "SkipForward",
        v,
        false,
        !none && repeat.adjacent(index, total, 1).is_some(),
        Action::Next,
    );
    if image {
        let status = format!("Image {} of {}", index + 1, total.max(1));
        let reserve =
            if v.w < COMPACT_PHOTO_WIDTH { 110 } else { 239 } + if photo_settings { 34 } else { 0 };
        let space = v.w - reserve - x - 72;
        if space >= 42 {
            f.text(
                x + 72,
                row + 10,
                12,
                7,
                MUTED,
                false,
                &shorten(&status, (space / 7) as usize),
            );
        }
    } else {
        let repeat_left = if v.w >= 290 {
            f.icon_button(
                Rect::new(x + 66, row, 33, 32),
                "RotateCcw",
                v,
                false,
                !none,
                Action::Skip(-10),
            );
            f.icon_button(
                Rect::new(x + 100, row, 33, 32),
                "RotateCw",
                v,
                false,
                !none,
                Action::Skip(10),
            );
            x + 134
        } else {
            x + 66
        };
        repeat_button(f, v, repeat_left, row, none);
        let volume_left = repeat_left + 35;
        f.icon_button(
            Rect::new(volume_left, row, 35, 32),
            if v.muted || v.volume == 0.0 {
                "VolumeX"
            } else {
                "Volume2"
            },
            v,
            false,
            true,
            Action::Mute,
        );
        let left = volume_left + 41;
        let width = 58.min(v.w - left - 12);
        if width >= 24 {
            let volume = if v.muted {
                0.0
            } else {
                v.volume.clamp(0.0, 100.0)
            };
            let filled = (width as f64 * volume / 100.0).round() as i32;
            f.rect(Rect::new(left, row + 15, width, 3), 2, "514944", 0);
            f.rect(Rect::new(left, row + 15, filled, 3), 2, ACCENT, 0);
            f.rect(Rect::new(left + filled - 4, row + 12, 8, 8), 4, "F5B78D", 0);
            if f.interactive && v.menu.is_none() {
                f.volume = Some(VolumeSlider {
                    hit: Rect::new(left - 4, row + 3, width + 9, 26),
                    left,
                    width,
                });
            }
            let space = v.w - left - width - 14;
            let status = if space >= 85 {
                format!("{}  /  {}", time(v.position), time(v.duration))
            } else {
                time(v.position)
            };
            if space >= 36 {
                f.text(left + width + 10, row + 10, 11, 7, TEXT, false, &status);
            }
        }
    }
    let mut right = v.w - 7;
    for (icon, menu, action) in [
        (
            if v.fullscreen { "Minimize" } else { "Expand" },
            None,
            Action::Fullscreen,
        ),
        ("SquarePlay", Some(Menu::Info), Action::Menu(Menu::Info)),
        (
            "ListVideo",
            Some(Menu::Playlist),
            Action::Menu(Menu::Playlist),
        ),
        (
            "Settings",
            Some(Menu::Playback),
            Action::Menu(Menu::Playback),
        ),
        (
            "Captions",
            Some(Menu::Subtitles),
            Action::Menu(Menu::Subtitles),
        ),
        ("Headphones", Some(Menu::Audio), Action::Menu(Menu::Audio)),
    ] {
        if image
            && !matches!(icon, "Expand" | "Minimize" | "SquarePlay" | "ListVideo")
            && !(photo_settings && icon == "Settings")
        {
            continue;
        }
        right -= 34;
        let r = Rect::new(right, right_row, 32, 32);
        f.icon_button(r, icon, v, menu.is_some() && v.menu == menu, true, action);
    }
    if image {
        let (x, y) = if v.w < COMPACT_PHOTO_WIDTH {
            (9, row + 34)
        } else {
            (right - 128, row)
        };
        photo_zoom(f, v, x, y);
    }
}

fn compact_video_controls(f: &mut Frame, v: View<'_>, row: i32, none: bool) {
    let right_row = if v.w < 280 { row + 32 } else { row };
    let start = v.w - 110;
    let controls = [
        (
            "Captions",
            Some(Menu::Subtitles),
            Action::Menu(Menu::Subtitles),
        ),
        ("Ellipsis", Some(Menu::More), Action::Menu(Menu::More)),
        (
            if v.fullscreen { "Minimize" } else { "Expand" },
            None,
            Action::Fullscreen,
        ),
    ];
    for (i, (icon, menu, action)) in controls.into_iter().enumerate() {
        f.icon_button(
            Rect::new(start + i as i32 * 34, right_row, 32, 32),
            icon,
            v,
            menu.is_some() && v.menu == menu,
            true,
            action,
        );
    }
    repeat_button(f, v, 44, row, none);
    f.icon_button(
        Rect::new(79, row, 32, 32),
        if v.muted || v.volume == 0.0 {
            "VolumeX"
        } else {
            "Volume2"
        },
        v,
        false,
        true,
        Action::Mute,
    );
    let edge = if right_row == row { start } else { v.w - 6 };
    let left = 116;
    let space = edge - left;
    let slider = if space >= 112 {
        (space - 81).min(60)
    } else {
        0
    };
    if slider > 0 {
        let filled = if v.muted {
            0
        } else {
            (slider as f64 * v.volume.clamp(0.0, 100.0) / 100.0).round() as i32
        };
        f.rect(Rect::new(left, row + 15, slider, 3), 2, "514944", 0);
        f.rect(Rect::new(left, row + 15, filled, 3), 2, ACCENT, 0);
        f.rect(Rect::new(left + filled - 4, row + 12, 8, 8), 4, "F5B78D", 0);
        if f.interactive && v.menu.is_none() {
            f.volume = Some(VolumeSlider {
                hit: Rect::new(left - 4, row + 3, slider + 9, 26),
                left,
                width: slider,
            });
        }
    }
    if !none && space - slider >= 39 {
        let label = if space - slider >= 81 && v.duration > 0.0 {
            format!("{} / {}", time(v.position), time(v.duration))
        } else {
            time(v.position)
        };
        let x = left + if slider == 0 { 0 } else { slider + 8 };
        f.text(
            x,
            row + 10,
            11,
            7,
            TEXT,
            false,
            &shorten(&label, ((edge - x) / 6).max(5) as usize),
        );
    }
}

fn repeat_button(f: &mut Frame, v: View<'_>, x: i32, y: i32, none: bool) {
    f.icon_button(
        Rect::new(x, y, 34, 32),
        if v.repeat == RepeatMode::One {
            "Repeat1"
        } else {
            "Repeat"
        },
        v,
        v.repeat != RepeatMode::Off,
        !none && !v.live_playing,
        Action::Repeat,
    );
}

fn photo_zoom(f: &mut Frame, v: View<'_>, x: i32, y: i32) {
    f.rect(Rect::new(x, y, 120, 32), 6, LINE, 0);
    f.rect(Rect::new(x + 1, y + 1, 118, 30), 5, "211A16", 0);
    for (offset, width, label, zoom) in [
        (1, 36, "Fit", PhotoZoom::Fit),
        (37, 36, "Fill", PhotoZoom::Fill),
        (73, 46, "100%", PhotoZoom::Actual),
    ] {
        let part = Rect::new(x + offset, y + 1, width, 30);
        let active = v.photo_zoom == Some(zoom);
        if active || part.contains(v.mouse) {
            f.rect(part, 4, if active { "3D2A1E" } else { "31251D" }, 0);
        }
        if offset > 1 {
            f.rect(Rect::new(part.x, y + 7, 1, 18), 0, LINE, 0);
        }
        f.text(
            part.x + width / 2,
            y + 16,
            12,
            5,
            if active { ACCENT } else { TEXT },
            active,
            label,
        );
        if v.menu.is_none() {
            f.hit(part, Action::PhotoZoom(zoom));
        }
    }
}

struct Row {
    label: String,
    action: Option<Action>,
    active: bool,
    trailing: Option<(&'static str, Action)>,
    stepper: Option<Stepper>,
}

#[derive(Clone, Copy)]
enum Stepper {
    Speed,
    Delay(DelayTrack),
    Mapping(MappingSetting),
    Picture(PictureControl),
}

fn row(label: impl Into<String>, action: Action) -> Row {
    Row {
        label: label.into(),
        action: Some(action),
        active: false,
        trailing: None,
        stepper: None,
    }
}
fn note(label: impl Into<String>) -> Row {
    Row {
        label: label.into(),
        action: None,
        active: false,
        trailing: None,
        stepper: None,
    }
}
fn selected(label: impl Into<String>, action: Action, active: bool) -> Row {
    Row {
        label: label.into(),
        action: Some(action),
        active,
        trailing: None,
        stepper: None,
    }
}

fn stepper(control: Stepper) -> Row {
    Row {
        stepper: Some(control),
        ..note("")
    }
}

fn speed_label(speed: f64) -> String {
    let magnitude = format!("{:.2}", speed.abs());
    let display = magnitude.strip_suffix('0').unwrap_or(&magnitude);
    format!("{}{display}×", if speed < 0.0 { "−" } else { "" })
}

fn stepper_buttons(f: &mut Frame, v: View<'_>, row: Rect, control: Stepper) {
    let width = row.w.min(pixels(158));
    let r = Rect::new(row.x, row.y, width, row.h);
    f.rect(r, 6, LINE, 0);
    f.rect(
        Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2),
        5,
        "211A16",
        0,
    );
    let side = pixels(38).min(r.w / 4);
    for (step, icon, x, divider) in [
        (Step::Decrease, "Minus", r.x + 1, r.x + 1 + side),
        (
            Step::Increase,
            "Plus",
            r.x + r.w - side - 1,
            r.x + r.w - side - 2,
        ),
    ] {
        let (action, enabled) = match control {
            Stepper::Speed => (
                Action::Speed(step),
                step.next_speed(v.speed, v.seekable).is_some(),
            ),
            Stepper::Delay(track) => (
                Action::Delay(track, Some(step)),
                v.sync_delay.advance(step).is_some(),
            ),
            Stepper::Mapping(setting) => (
                Action::MappingStep(setting, step),
                v.mapping.step(setting, step).is_some(),
            ),
            Stepper::Picture(control) => (
                Action::PictureStep(control, step),
                v.picture.step(control, step).is_some(),
            ),
        };
        f.icon_button(
            Rect::new(x, r.y + 1, side, r.h - 2),
            icon,
            v,
            false,
            enabled,
            action,
        );
        f.rect(Rect::new(divider, r.y + 5, 1, r.h - 10), 0, LINE, 0);
    }
    let value = match control {
        Stepper::Speed => speed_label(v.speed),
        Stepper::Mapping(setting) => v.mapping.label(setting),
        Stepper::Picture(control) => match v.picture.value(control) {
            0 => "0".into(),
            n if n < 0 => format!("−{}", n.unsigned_abs()),
            n => format!("+{n}"),
        },
        Stepper::Delay(track) => {
            if v.sync_delay != SyncDelay::default() {
                let reset = Rect::new(r.x + side + 2, r.y + 1, r.w - 2 * side - 4, r.h - 2);
                if reset.contains(v.mouse) {
                    f.rect(reset, 4, "31251D", 0);
                }
                f.hit(reset, Action::Delay(track, None));
            }
            v.sync_delay.label()
        }
    };
    f.text(
        r.x + r.w / 2,
        r.y + r.h / 2,
        pixels(12),
        5,
        ACCENT,
        true,
        &value,
    );
}

fn seconds_label(seconds: u16) -> String {
    format!("{seconds} second{}", if seconds == 1 { "" } else { "s" })
}

fn menu_panel(f: &mut Frame, v: View<'_>, menu: Menu, bar: &TopBar) {
    let width = match menu {
        Menu::Open => (v.w - OPEN_LEFT - 10).min(pixels(239)),
        menu if menu.is_slideshow() => (v.w - 20).min(pixels(247)),
        Menu::Context => (v.w - 16).min(pixels(200)),
        Menu::Playback => (v.w - pixels(20)).min(pixels(PLAYBACK_WIDTH)),
        _ => (v.w - pixels(20)).min(pixels(390)),
    };
    let row_height = pixels(28);
    let header = pixels(if menu == Menu::SubtitleFont { 70 } else { 34 });
    let footer = pixels(match menu {
        Menu::Playlist | Menu::Slideshow => 42,
        Menu::Subtitles => 111,
        _ => 8,
    });
    let available = match menu {
        Menu::Context => v.h - 16 - header - footer,
        _ => v.h - bottom_height(v) - bar.height - 4 - header - pixels(6) - footer,
    };
    let max_rows = (available / row_height).clamp(1, 12) as usize;
    let mut rows = Vec::new();
    let mut first_row = 0;
    let mut track_heading = None;
    let title = match menu {
        Menu::Prepare => return,
        Menu::Open => {
            rows.extend([
                row("Open Files", Action::OpenFiles),
                row("Open Folder as Gallery", Action::OpenGallery),
                row("Add files to queue", Action::AddFiles),
                row("Open a Stream", Action::OpenStream),
                row("Open a Disc", Action::Menu(Menu::Devices)),
                row("Browse Network Media", Action::ScanNetwork),
            ]);
            if !v.bookmarks.is_empty() {
                rows.push(row("Continue Watching", Action::Menu(Menu::Continue)));
            }
            "OPEN"
        }
        Menu::Devices => {
            rows.extend([
                row("DVD Menu", Action::OpenDevice("dvd://menu")),
                row("DVD Movie", Action::OpenDevice("dvd://")),
                row("Blu-ray Menu", Action::OpenDevice("bd://menu")),
                row("Blu-ray Movie", Action::OpenDevice("bd://")),
                row("Audio CD", Action::OpenDevice("cdda://")),
                row("Video CD or Super Video CD", Action::OpenDevice("vcd://")),
                row("Back", Action::Menu(Menu::Open)),
            ]);
            "OPEN A DISC"
        }
        Menu::Network => {
            rows.push(row("Back", Action::BackNetwork));
            if let Some(browser) = v.network_browser {
                if browser.busy {
                    rows.push(note(if browser.parents.is_empty() {
                        "Looking for UPnP media servers"
                    } else {
                        "Opening network folder"
                    }));
                } else {
                    if browser.parents.is_empty() {
                        rows.push(row("Scan again", Action::ScanNetwork));
                    }
                    if !browser.status.is_empty() {
                        rows.push(note(&browser.status));
                    }
                    for (index, item) in browser.items.iter().enumerate() {
                        let label = match item.target {
                            crate::upnp::Target::Media(_) => item.title.clone(),
                            _ => format!("{} ›", item.title),
                        };
                        rows.push(row(&label, Action::BrowseNetwork(index)));
                    }
                }
            }
            "NETWORK MEDIA"
        }
        Menu::More => {
            let index = v.media.index.unwrap_or_default();
            if v.repeat
                .adjacent(index, v.media.playlist.len(), -1)
                .is_some()
            {
                rows.push(row("Previous item · [", Action::Previous));
            }
            if v.repeat
                .adjacent(index, v.media.playlist.len(), 1)
                .is_some()
            {
                rows.push(row("Next item · ]", Action::Next));
            }
            if v.seekable && v.resume.is_none() {
                rows.push(row("Back 10 seconds · ←", Action::Skip(-10)));
                rows.push(row("Forward 10 seconds · →", Action::Skip(10)));
            }
            if matches!(v.media.kind, Kind::Video | Kind::Music) && !v.live_playing {
                rows.push(selected(
                    v.repeat.label(),
                    Action::Repeat,
                    v.repeat != RepeatMode::Off,
                ));
                rows.push(row("Audio tracks", Action::Menu(Menu::Audio)));
            }
            if !v.chapters.is_empty() {
                rows.push(row("Chapters · J", Action::Menu(Menu::Chapters)));
            }
            rows.extend([
                row("Playlist · L", Action::Menu(Menu::Playlist)),
                row("Playback settings", Action::Menu(Menu::Playback)),
                row("Media details · I", Action::Menu(Menu::Info)),
            ]);
            "MORE CONTROLS"
        }
        Menu::Continue => {
            for mark in v.bookmarks.iter().take(50) {
                let mut item = row(
                    format!("{}  ·  {}", bookmark_progress(mark), mark.label()),
                    Action::ResumeSaved(mark.source.clone()),
                );
                item.trailing = Some(("Info", Action::HistoryDetails(mark.source.clone())));
                rows.push(item);
            }
            if rows.is_empty() {
                rows.push(note("Unfinished videos and music will appear here."));
            }
            "CONTINUE WATCHING"
        }
        Menu::HistoryItem => {
            if let Some(mark) = v
                .bookmarks
                .iter()
                .find(|mark| Some(mark.source.as_str()) == v.history_detail)
            {
                rows.push(note(mark.label()));
                rows.push(row(
                    format!("Resume from {}", time(mark.seconds)),
                    Action::ResumeSaved(mark.source.clone()),
                ));
                rows.push(row(
                    "Play from start",
                    Action::RestartSaved(mark.source.clone()),
                ));
                if !is_stream(&mark.source) {
                    rows.push(row("Locate File", Action::LocateSaved(mark.source.clone())));
                }
                rows.push(row(
                    "Remove from history",
                    Action::RemoveSaved(mark.source.clone()),
                ));
            }
            rows.push(row(
                "Back to Continue Watching",
                Action::Menu(Menu::Continue),
            ));
            "HISTORY OPTIONS"
        }
        Menu::Chapters => {
            let active = v
                .chapters
                .iter()
                .rposition(|chapter| chapter.seconds <= v.position);
            for (index, chapter) in v.chapters.iter().enumerate() {
                rows.push(selected(
                    format!("{}  ·  {}", time(chapter.seconds), chapter.title),
                    Action::Chapter(chapter.seconds),
                    active == Some(index),
                ));
            }
            if rows.is_empty() {
                rows.push(note("This media has no embedded chapters."));
            }
            "CHAPTERS"
        }
        Menu::Slideshow => {
            rows.extend([
                row(
                    format!("Transition: {}", v.slideshow_settings.transition.label()),
                    Action::Menu(Menu::SlideshowTransition),
                ),
                row(
                    format!(
                        "Time per photo: {}",
                        seconds_label(v.slideshow_settings.seconds)
                    ),
                    Action::Menu(Menu::SlideshowTime),
                ),
            ]);
            rows.push(note(v.slideshow_music.map_or_else(
                || "No music selected".to_owned(),
                |path| display_name(path),
            )));
            rows.push(if v.picking_file {
                note("Choosing music")
            } else {
                row("Open Music", Action::SlideshowMusic)
            });
            if v.slideshow_music.is_some() && !v.picking_file {
                rows.push(row("Remove music", Action::ClearSlideshowMusic));
            }
            "SLIDESHOW"
        }
        Menu::SlideshowTransition => {
            rows.extend(Transition::ALL.map(|transition| {
                selected(
                    transition.label(),
                    Action::SlideshowTransition(transition),
                    v.slideshow_settings.transition == transition,
                )
            }));
            "TRANSITION"
        }
        Menu::SlideshowTime => {
            rows.extend(slideshow::TIMES.map(|seconds| {
                selected(
                    seconds_label(seconds),
                    Action::SlideshowTime(seconds),
                    v.slideshow_settings.seconds == seconds,
                )
            }));
            "TIME PER PHOTO"
        }
        Menu::Context => {
            let image = v.media.kind == Kind::Image && v.opening.is_none();
            if let Some(path) = v
                .context_gallery_photo
                .and_then(|i| v.gallery?.files.get(i))
            {
                rows.push(note(display_name(&path.to_string_lossy())));
                rows.push(row("Open With", Action::OpenPhotoWith));
                rows.push(row("Open containing folder", Action::OpenContainingFolder));
                "GALLERY PHOTO"
            } else {
                if image {
                    if !v.live_playing {
                        rows.push(row("Copy image", Action::CopyPhoto));
                        rows.push(row("Edit Photo", Action::EditPhoto));
                    }
                    if std::path::Path::new(&v.media.path).is_absolute() {
                        rows.push(row("Open With", Action::OpenPhotoWith));
                    }
                    rows.push(row("Playback settings", Action::Menu(Menu::Playback)));
                } else {
                    let playback = if v.paused { "Play" } else { "Pause" };
                    rows.push(if matches!(v.media.kind, Kind::Video | Kind::Music) {
                        row(playback, Action::Play)
                    } else {
                        note("Play / Pause")
                    });
                    if v.media.video_crop && !v.live_playing && v.opening.is_none() {
                        rows.push(row("Crop Video", Action::EditVideo));
                    }
                }
                rows.push(if v.media.containing_folder().is_some() {
                    row("Open containing folder", Action::OpenContainingFolder)
                } else {
                    note("Open containing folder")
                });
                rows.push(if v.media.index.is_some() {
                    row("Show in playlist", Action::ShowInPlaylist)
                } else {
                    note("Show in playlist")
                });
                rows.push(row("Quit", Action::Quit));
                if image { "PHOTO" } else { "PLAYBACK" }
            }
        }
        Menu::Playlist => {
            // Only format titles and build controls for rows that can be seen.
            first_row = v
                .scroll
                .min(v.media.playlist.len().saturating_sub(max_rows));
            for (i, item) in v
                .media
                .playlist
                .iter()
                .enumerate()
                .skip(first_row)
                .take(max_rows)
            {
                let mut r = selected(
                    format!("{:02}  {}", i + 1, display_name(item)),
                    Action::Jump(i),
                    v.media.index == Some(i),
                );
                r.trailing = Some(("X", Action::Remove(i)));
                rows.push(r);
            }
            if rows.is_empty() {
                rows.push(note("No items. Drop media or choose Add files."));
            }
            "PLAYLIST"
        }
        Menu::Audio | Menu::Subtitles => {
            let audio = menu == Menu::Audio;
            if matches!(v.media.kind, Kind::Video | Kind::Music) && !v.live_playing {
                let track = if audio {
                    DelayTrack::Audio
                } else {
                    DelayTrack::Subtitle
                };
                rows.extend([note(track.label()), stepper(Stepper::Delay(track))]);
            }
            track_heading = Some(rows.len());
            rows.push(note(if audio {
                "Available audio tracks"
            } else {
                "Available subtitles"
            }));
            let track_start = rows.len();
            if !audio {
                rows.push(row("Off", Action::Subtitles(0)));
            }
            rows.extend(
                v.media
                    .tracks
                    .iter()
                    .filter(|t| t.kind == if audio { "audio" } else { "sub" })
                    .map(|t| {
                        selected(
                            &t.title,
                            if audio {
                                Action::Audio(t.id)
                            } else {
                                Action::Subtitles(t.id)
                            },
                            t.selected,
                        )
                    }),
            );
            if audio && rows.len() == track_start {
                rows.push(note("No selectable audio tracks."));
            }
            if !audio {
                rows.push(row("Add a Subtitle File", Action::OpenSubtitles));
            }
            if audio { "AUDIO TRACKS" } else { "SUBTITLES" }
        }
        Menu::SubtitleEncoding => {
            rows.extend(ENCODINGS.iter().map(|&encoding| {
                selected(
                    encoding.label,
                    Action::SubtitleEncoding(encoding),
                    v.subtitle_encoding == encoding,
                )
            }));
            "SUBTITLE ENCODING"
        }
        Menu::SubtitleFont => {
            let query = v.font_query.trim().to_lowercase();
            if query.is_empty() {
                rows.push(selected(
                    "System default",
                    Action::SubtitleFont(None),
                    v.subtitle_font.is_none(),
                ));
            }
            match v.font_catalog {
                Catalog::Ready(fonts) => {
                    let start = rows.len();
                    rows.extend(fonts.iter().enumerate().filter_map(|(i, font)| {
                        font.to_lowercase().contains(&query).then(|| {
                            selected(
                                font,
                                Action::SubtitleFont(Some(i)),
                                v.subtitle_font == Some(font),
                            )
                        })
                    }));
                    if rows.len() == start {
                        rows.push(note(if query.is_empty() {
                            "No system fonts found."
                        } else {
                            "No matching fonts."
                        }));
                    }
                }
                Catalog::Failed => rows.push(note(if cfg!(target_os = "linux") {
                    "No font list. Check that fontconfig (fc-list) is installed."
                } else {
                    "Couldn’t read the system fonts."
                })),
                _ => rows.push(note("Loading system fonts")),
            }
            "SUBTITLE FONT"
        }
        Menu::Playback => {
            if v.prepare.is_some() {
                rows.push(row("Smooth Playback", Action::Menu(Menu::Prepare)));
            }
            if v.media.video_crop && !v.live_playing && v.opening.is_none() {
                rows.push(row("Crop Video", Action::EditVideo));
            }
            if !v.chapters.is_empty() {
                rows.push(row("Chapters · J", Action::Menu(Menu::Chapters)));
            }
            if matches!(v.media.kind, Kind::Video | Kind::Music) {
                rows.push(note(if v.seekable {
                    "Speed · −64× reverse / +64× forward"
                } else {
                    "Speed · reverse needs a seekable file"
                }));
                rows.push(stepper(Stepper::Speed));
            }
            if v.media.kind != Kind::Music {
                for control in PictureControl::ALL {
                    let mut adjustment = stepper(Stepper::Picture(control));
                    if width >= pixels(200) {
                        adjustment.label = control.label().into();
                    } else {
                        rows.push(note(control.label()));
                    }
                    rows.push(adjustment);
                }
                rows.push(if v.picture == picture::Settings::default() {
                    note("Reset Picture")
                } else {
                    row("Reset Picture", Action::ResetPicture)
                });
                rows.extend([
                    note(format!(
                        "HDR · {} → {}",
                        v.media.source_range, v.media.output_range
                    )),
                    selected("Off (SDR only)", Action::Hdr(Hdr::Off), v.hdr == Hdr::Off),
                    selected("Automatic HDR", Action::Hdr(Hdr::Auto), v.hdr == Hdr::Auto),
                    selected(
                        "Prefer native HDR",
                        Action::Hdr(Hdr::Prefer),
                        v.hdr == Hdr::Prefer,
                    ),
                    row("Custom Mapping", Action::Menu(Menu::Mapping)),
                    row("Video decoder", Action::Menu(Menu::Decoder)),
                    row("Rendering quality", Action::Menu(Menu::Rendering)),
                ]);
            }
            if v.media.hls {
                rows.push(note("HLS bitrate cap · reloads the stream"));
                for (label, value) in [
                    ("Best available", "max"),
                    ("Up to 20 Mbps", "20000000"),
                    ("Up to 8 Mbps", "8000000"),
                    ("Lowest available", "min"),
                ] {
                    rows.push(selected(label, Action::Quality(value), v.quality == value));
                }
            }
            "PLAYBACK"
        }
        Menu::Mapping => {
            rows.extend([
                note("Applies to HDR video on SDR output only."),
                selected(
                    "Chrome default (RWTMO)",
                    Action::CustomMapping(false),
                    !v.mapping.custom,
                ),
                selected(
                    "Use custom values",
                    Action::CustomMapping(true),
                    v.mapping.custom,
                ),
            ]);
            for setting in MappingSetting::ALL {
                rows.extend([note(setting.label()), stepper(Stepper::Mapping(setting))]);
            }
            rows.extend([
                row("Reset to Chrome defaults", Action::ResetMapping),
                row("Back to Playback", Action::Menu(Menu::Playback)),
            ]);
            "CUSTOM MAPPING"
        }
        Menu::Decoder => {
            rows.push(selected(
                "Automatic (recommended)",
                Action::Decode(DecodeChoice::Auto),
                v.decoder == DecodeChoice::Auto,
            ));
            for (i, device) in v.devices.iter().enumerate() {
                let choice = DecodeChoice::Gpu(i);
                rows.push(selected(
                    &device.name,
                    Action::Decode(choice),
                    v.decoder == choice,
                ));
            }
            rows.push(selected(
                "Software only (CPU)",
                Action::Decode(DecodeChoice::Software),
                v.decoder == DecodeChoice::Software,
            ));
            if v.media.kind == Kind::Video {
                rows.push(note(format!("Active decoder: {}", v.media.decoder)));
            }
            if v.media.software_av1 {
                rows.push(note("AV1 is being decoded on the CPU."));
                rows.push(note("If playback stutters, try HEVC Main 10."));
            } else {
                rows.push(note("Unsupported formats fall back to the CPU."));
            }
            rows.push(row("Back to Playback", Action::Menu(Menu::Playback)));
            "VIDEO DECODER"
        }
        Menu::Rendering => {
            for (label, mode) in [
                ("Automatic (fast for 4K50+)", RenderMode::Auto),
                ("Quality", RenderMode::Quality),
                ("Fast", RenderMode::Fast),
            ] {
                rows.push(selected(label, Action::Render(mode), v.render_mode == mode));
            }
            rows.push(note(if v.fast_render {
                "Active: Fast · lighter scaling"
            } else {
                "Active: Quality · higher-quality scaling"
            }));
            rows.push(note("Fast disables renderer peak detection."));
            rows.push(row("Back to Playback", Action::Menu(Menu::Playback)));
            "RENDERING QUALITY"
        }
        Menu::Info => {
            if v.media.kind == Kind::Empty {
                rows.push(note("Open media to see its technical details."));
            } else {
                rows.extend(
                    v.media
                        .infos
                        .iter()
                        .map(|(name, value)| note(format!("{name}   ·   {value}"))),
                );
            }
            match v.media.kind {
                Kind::Image => "IMAGE INFO",
                Kind::Music => "AUDIO INFO",
                _ => "VIDEO INFO",
            }
        }
        Menu::About => {
            rows.extend([
                note("Coffee"),
                note(concat!("Version ", env!("CARGO_PKG_VERSION"))),
                note("Video, photo and music playback."),
                note("Built in Rust. Rendered by libmpv."),
                row("GitHub", Action::Link("https://github.com/arazgray/coffee")),
                row("Made by Araz Gray", Action::Link("https://arazgray.com")),
            ]);
            if let Some(update) = v.update {
                rows.push(update.progress.map_or_else(
                    || row(update_label(Some(update)), Action::Update),
                    |percent| note(format!("Downloading update · {percent}%")),
                ));
            }
            "ABOUT COFFEE"
        }
        Menu::Shortcuts => {
            for label in [
                "Space / K  —  Play or pause",
                "← / →  —  Seek or browse images",
                "[ / ]  —  Previous or next item",
                "↑ / ↓  —  Volume",
                "Enter / F  —  Fullscreen",
                if cfg!(target_os = "macos") {
                    "Cmd+C  —  Copy photo"
                } else {
                    "Ctrl+C  —  Copy photo"
                },
                if cfg!(target_os = "macos") {
                    "Cmd+Z  —  Undo photo edit"
                } else {
                    "Ctrl+Z  —  Undo photo edit"
                },
                if cfg!(target_os = "macos") {
                    "O / Cmd+O  —  Open files"
                } else {
                    "O  —  Open files"
                },
                "L  —  Playlist",
                "I  —  Media details",
                "J  —  Chapters",
                "Shift+D  —  Disc menu",
                "Shift+B  —  Blu-ray popup",
                "P  —  Playback settings",
                "Tab / Shift+Tab  —  Focus controls",
                "↑ / ↓ / Enter  —  Choose a menu item",
                "Esc  —  Close panel or exit fullscreen",
                "Esc  —  Stop slideshow",
            ] {
                rows.push(note(label));
            }
            "KEYBOARD SHORTCUTS"
        }
    };
    let total_rows = if menu == Menu::Playlist {
        v.media.playlist.len().max(1)
    } else {
        rows.len()
    };
    let max_scroll = total_rows.saturating_sub(max_rows);
    let scroll = v.scroll.min(max_scroll);
    f.menu_scroll = Some((scroll, max_scroll));
    let end = (scroll + max_rows).min(total_rows);
    let height = (end - scroll) as i32 * row_height + header + footer;
    let (x, y) = match menu {
        Menu::Open => (OPEN_LEFT, bar.height + 4),
        menu if menu.is_slideshow() => bar.panel_origin(v.w, width, TopAction::Slideshow),
        Menu::Context => {
            let (x, y) = v.context_anchor.unwrap_or(v.mouse);
            (
                x.clamp(8, (v.w - width - 8).max(8)),
                y.clamp(8, (v.h - height - 8).max(8)),
            )
        }
        _ => (
            v.w - width - pixels(10),
            (v.h - bottom_height(v) - height - pixels(6)).max(bar.height + 4),
        ),
    };
    f.rect(Rect::new(x, y, width, height), pixels(9), LINE, 0);
    f.rect(
        Rect::new(x + 1, y + 1, width - 2, height - 2),
        pixels(8),
        PANEL,
        0,
    );
    let about_logo = menu == Menu::About && v.stream.is_none() && width >= pixels(198);
    if about_logo {
        f.logo = Some(Rect::new(
            x + pixels(8),
            y + pixels(4),
            pixels(24),
            pixels(24),
        ));
    }
    f.text(
        x + pixels(if about_logo { 38 } else { 12 }),
        y + pixels(11),
        pixels(10),
        7,
        ACCENT,
        true,
        title,
    );
    f.hit(Rect::new(x, y, width, height), Action::Scroll(0));
    if max_scroll > 0 {
        f.icon_button(
            Rect::new(x + width - pixels(74), y + 2, pixels(23), pixels(23)),
            "ChevronUp",
            v,
            false,
            scroll > 0,
            Action::Scroll(-1),
        );
        f.icon_button(
            Rect::new(x + width - pixels(49), y + 2, pixels(23), pixels(23)),
            "ChevronDown",
            v,
            false,
            scroll < max_scroll,
            Action::Scroll(1),
        );
    }
    f.icon_button(
        Rect::new(x + width - pixels(25), y + 2, pixels(23), pixels(23)),
        "X",
        v,
        false,
        true,
        Action::Escape,
    );
    if menu == Menu::Playlist && max_scroll == 0 {
        f.text(
            x + width - pixels(38),
            y + pixels(11),
            pixels(10),
            9,
            MUTED,
            false,
            &format!("{} items", v.media.playlist.len()),
        );
    }
    if menu == Menu::SubtitleFont {
        let search = Rect::new(
            x + pixels(10),
            y + pixels(29),
            width - pixels(20),
            pixels(30),
        );
        f.rect(search, 5, LINE, 0);
        f.rect(
            Rect::new(search.x + 1, search.y + 1, search.w - 2, search.h - 2),
            4,
            "211A16",
            0,
        );
        let limit = ((search.w - pixels(16)) / pixels(7)).max(4) as usize;
        let text = if v.font_query.is_empty() {
            shorten("Type to search fonts", limit)
        } else {
            let start = v
                .font_query
                .chars()
                .count()
                .saturating_sub(limit.saturating_sub(2));
            let query: String = v.font_query.chars().skip(start).collect();
            format!("{query}│")
        };
        f.text(
            search.x + pixels(8),
            search.y + search.h / 2,
            pixels(12),
            4,
            if v.font_query.is_empty() { MUTED } else { TEXT },
            false,
            &text,
        );
    }
    let track_rows = matches!(menu, Menu::Audio | Menu::Subtitles);
    let row_inset = if track_rows { CONTROL_INSET } else { pixels(5) };
    let row_start = f.hits.len();
    for (i, item) in rows
        .into_iter()
        .skip(scroll - first_row)
        .take(end - scroll)
        .enumerate()
    {
        let row_y = y + header - pixels(4) + i as i32 * row_height;
        let r = Rect::new(x + row_inset, row_y, width - 2 * row_inset, pixels(26));
        if let Some(stepper) = item.stepper {
            let mut bounds = Rect::new(x + CONTROL_INSET, r.y, width - 2 * CONTROL_INSET, r.h);
            if !item.label.is_empty() {
                f.text(
                    bounds.x,
                    bounds.y + bounds.h / 2,
                    pixels(12),
                    4,
                    TEXT,
                    false,
                    &item.label,
                );
                let control_w = (bounds.w - pixels(83)).min(pixels(140));
                bounds.x += bounds.w - control_w;
                bounds.w = control_w;
            }
            stepper_buttons(f, v, bounds, stepper);
            continue;
        }
        if item.active || (r.contains(v.mouse) && item.action.is_some()) {
            f.rect(
                r,
                pixels(5),
                if item.active { "39271D" } else { "31251D" },
                0,
            );
        }
        let reserved = pixels(if item.trailing.is_some() {
            65
        } else if item.active {
            38
        } else {
            28
        });
        let inset_delta = row_inset - pixels(5);
        let limit = (((width - 2 * inset_delta - reserved) * 100 / PERCENT) / 7).max(4) as usize;
        let heading = track_heading == Some(i + scroll);
        let text_x = if track_rows && item.action.is_some() {
            r.x + pixels(8)
        } else {
            x + CONTROL_INSET
        };
        f.text(
            text_x,
            row_y + pixels(5),
            pixels(if heading { 11 } else { 12 }),
            7,
            if item.action.is_none() { MUTED } else { TEXT },
            heading || (menu == Menu::Playlist && item.active),
            &shorten(&item.label, limit),
        );
        if let Some(action) = item.action {
            f.hit(r, action);
        }
        if item.active {
            f.icon(
                x + width - inset_delta - pixels(if item.trailing.is_some() { 39 } else { 18 }),
                row_y + pixels(13),
                pixels(14),
                "Check",
                ACCENT,
            );
        }
        if let Some((icon, action)) = item.trailing {
            f.icon_button(
                Rect::new(x + width - pixels(30), row_y + 1, pixels(23), pixels(24)),
                icon,
                v,
                false,
                true,
                action,
            );
        }
    }
    if f.hits.len() > row_start {
        f.row_hits = Some((row_start, f.hits.len()));
    }
    if menu == Menu::Subtitles {
        subtitle_options(f, v, x, y + height - footer, width);
    } else if menu == Menu::Slideshow {
        f.labeled_button(
            Rect::new(
                x + width - pixels(91),
                y + height - pixels(36),
                pixels(80),
                pixels(29),
            ),
            "Play",
            (Some("Play"), None),
            v,
            (!v.picking_file, !v.picking_file),
            Action::StartSlideshow,
        );
    } else if menu == Menu::Playlist {
        let wide = (width - pixels(22)) / 4;
        for (i, label, action, enabled) in [
            (0, "Add files", Action::AddFiles, true),
            (1, "Save", Action::Save, !v.media.playlist.is_empty()),
            (2, "Load", Action::Load, true),
            (3, "Clear", Action::Clear, !v.media.playlist.is_empty()),
        ] {
            f.button(
                Rect::new(
                    x + pixels(6) + i * (wide + pixels(3)),
                    y + height - pixels(35),
                    wide,
                    pixels(28),
                ),
                label,
                v,
                (false, enabled),
                action,
            );
        }
    }
}

fn subtitle_options(f: &mut Frame, v: View<'_>, x: i32, y: i32, width: i32) {
    let left = x + CONTROL_INSET;
    let content_width = width - 2 * CONTROL_INSET;
    let group = pixels(98).min(content_width);
    let start = left + content_width - group;
    let label = if v.subtitle_direction.is_none() {
        "Direction · Auto"
    } else {
        "Direction"
    };
    if start - left >= pixels(66) {
        f.text(
            left,
            y + pixels(18),
            pixels(11),
            4,
            MUTED,
            false,
            &shorten(label, ((start - left) / pixels(6)) as usize),
        );
    }
    let top = y + pixels(3);
    let height = pixels(30);
    f.rect(Rect::new(start, top, group, height), 6, LINE, 0);
    f.rect(
        Rect::new(start + 1, top + 1, group - 2, height - 2),
        5,
        "211A16",
        0,
    );
    let width_ltr = (group - 2) / 2;
    for (offset, size, direction) in [
        (1, width_ltr, Direction::Ltr),
        (1 + width_ltr, group - 2 - width_ltr, Direction::Rtl),
    ] {
        let part = Rect::new(start + offset, top + 1, size, height - 2);
        let active = v.subtitle_direction == Some(direction);
        if active || part.contains(v.mouse) {
            f.rect(part, 4, if active { "3D2A1E" } else { "31251D" }, 0);
        }
        if offset > 1 {
            f.rect(Rect::new(part.x, top + 6, 1, height - 12), 0, LINE, 0);
        }
        f.text(
            part.x + size / 2,
            top + height / 2,
            pixels(12),
            5,
            if active { ACCENT } else { TEXT },
            active,
            direction.label(),
        );
        f.hit(part, Action::SubtitleDirection(direction));
    }
    for (offset, label, menu) in [
        (
            39,
            format!("Encoding: {}", v.subtitle_encoding.label),
            Menu::SubtitleEncoding,
        ),
        (
            73,
            format!("Font: {}", v.subtitle_font.unwrap_or("System default")),
            Menu::SubtitleFont,
        ),
    ] {
        let button = Rect::new(left, y + pixels(offset), content_width, pixels(29));
        f.labeled_button(
            button,
            &shorten(
                &label,
                ((button.w - pixels(34)) / pixels(7)).max(6) as usize,
            ),
            (None, Some("ChevronDown")),
            v,
            (false, true),
            Action::Menu(menu),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_open_replaces_the_empty_screen_with_an_animated_loading_bar() {
        let media = Media::default();
        let mut v = video(&media);
        let idle = draw(v);
        assert!(idle.osd().lines().any(|line| line.ends_with("}Coffee")));
        assert!(
            idle.osd()
                .contains("Drop videos, music, or images here to get started.")
        );
        for action in [Action::OpenFiles, Action::OpenStream] {
            assert!(idle.hits.iter().any(|(_, target)| *target == action));
        }

        v.opening = Some(Duration::ZERO);
        let loading = draw(v);
        assert!(loading.osd().contains("Loading media"));
        for label in ["Coffee", "Open Files", "Open Streams", "Open IPTV"] {
            assert!(
                !loading
                    .osd()
                    .lines()
                    .any(|line| line.rsplit_once('}').is_some_and(|(_, text)| text == label))
            );
        }
        assert!(
            !loading
                .hits
                .iter()
                .any(|(_, target)| matches!(target, Action::OpenFiles | Action::OpenStream))
        );
        v.opening = Some(Duration::from_millis(400));
        assert_ne!(loading.osd(), draw(v).osd());
    }

    #[test]
    fn saved_position_is_clickable_even_with_playback_controls_hidden() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut v = video(&media);
        v.controls_opacity = 0;
        v.controls_interactive = false;
        v.resume = Some(754.25);
        let frame = draw(v);
        assert!(
            frame
                .osd()
                .lines()
                .any(|line| line.ends_with("Resume from 12:34"))
        );
        for action in [Action::Resume(754.25), Action::StartOver] {
            let (r, _) = frame
                .hits
                .iter()
                .find(|(_, target)| *target == action)
                .unwrap();
            assert!(r.y + r.h <= TOP_HEIGHT);
            assert_eq!(
                frame.at(frame.layout.physical_point((r.x + r.w / 2, r.y + r.h / 2))),
                action
            );
        }
        v.menu = Some(Menu::Playback);
        assert!(
            !draw(v)
                .hits
                .iter()
                .any(|(_, action)| matches!(action, Action::Resume(_)))
        );
    }

    #[test]
    fn stream_modal_shows_clickable_history_and_pages_in_a_short_window() {
        let media = Media::default();
        let mut v = video(&media);
        let recent: Vec<_> = (0..8)
            .map(|i| format!("https://source.test/{i}?token=private"))
            .collect();
        v.w = 380;
        v.h = 210;
        let stream = StreamView {
            before: "https://",
            after: "",
            all: false,
            invalid: false,
            recent: &recent,
            history_offset: 0,
        };
        v.stream = Some(stream);
        let first = draw(v);
        assert!(first.osd().contains("https://source.test/0"));
        assert!(!first.osd().contains("token="));
        assert!(
            first
                .hits
                .iter()
                .any(|(_, a)| *a == Action::ScrollStream(1))
        );
        assert!(
            first
                .hits
                .iter()
                .any(|(_, a)| *a == Action::RecallStream(0))
        );
        v.stream = Some(StreamView {
            history_offset: 30,
            ..stream
        });
        let last = draw(v);
        let (r, _) = last
            .hits
            .iter()
            .find(|(_, a)| *a == Action::RecallStream(7))
            .unwrap();
        assert_eq!(
            last.at(last.layout.physical_point((r.x + 8, r.y + 8))),
            Action::RecallStream(7)
        );
        let (open, _) = last
            .hits
            .iter()
            .find(|(_, a)| *a == Action::SubmitStream)
            .unwrap();
        assert!(open.y >= r.y + r.h);
        assert!(
            !last
                .hits
                .iter()
                .any(|(_, a)| matches!(a, Action::OpenFiles))
        );
    }

    #[test]
    fn photos_have_a_segmented_zoom_control_and_a_slideshow_dropdown() {
        let media = Media {
            kind: Kind::Image,
            ..Default::default()
        };
        let mut v = video(&media);
        v.photo_position = Some((0, 3));
        v.live_available = true;
        for width in [1100, 320, 250] {
            v.w = width;
            let frame = draw(v);
            let (w, h) = frame.resolution();
            let compact = w < COMPACT_PHOTO_WIDTH;
            let x = if compact { 9 } else { w - 271 };
            let y = h - if compact { 23 } else { 24 };
            for (offset, zoom) in [
                (19, PhotoZoom::Fit),
                (55, PhotoZoom::Fill),
                (96, PhotoZoom::Actual),
            ] {
                assert_eq!(
                    frame.at(frame.layout.physical_point((x + offset, y))),
                    Action::PhotoZoom(zoom)
                );
            }
            assert!(
                frame
                    .hits
                    .iter()
                    .any(|(_, action)| *action == Action::Menu(Menu::Playback))
            );
            let bar = TopBar::new(View { w, h, ..v });
            let anchor = bar.anchor(TopAction::Slideshow).unwrap();
            assert_eq!(
                frame.at(frame
                    .layout
                    .physical_point((anchor.x + anchor.w / 2, anchor.y + 15))),
                Action::Menu(Menu::Slideshow)
            );
        }
        v.w = 1100;
        v.menu = Some(Menu::Slideshow);
        let frame = draw(v);
        assert!(frame.hits.iter().any(|(_, a)| *a == Action::SlideshowMusic));
        assert!(frame.hits.iter().any(|(_, a)| *a == Action::StartSlideshow));
        for menu in [Menu::SlideshowTransition, Menu::SlideshowTime] {
            assert!(frame.hits.iter().any(|(_, a)| *a == Action::Menu(menu)));
        }
        v.picking_file = true;
        let frame = draw(v);
        assert!(!frame.hits.iter().any(|(_, a)| *a == Action::StartSlideshow));
    }

    #[test]
    fn live_button_tracks_the_visible_photo_corner_outside_the_toolbar() {
        let media = Media {
            kind: Kind::Image,
            ..Default::default()
        };
        let mut v = video(&media);
        v.live_available = true;
        v.photo_origin = (176, 118);
        for backing_scale in [1.0, 2.0] {
            v.backing_scale = backing_scale;
            let frame = draw(v);
            let (w, h) = frame.resolution();
            let bar = TopBar::new(View { w, h, ..v });
            let (button, _) = frame
                .hits
                .iter()
                .find(|(_, action)| *action == Action::LivePhoto)
                .unwrap();
            let (left, top) = floor(frame.layout.logical_point(v.photo_origin));
            assert_eq!(button.x, left + pixels(8));
            assert_eq!(button.y, top.max(bar.height) + pixels(8));
            assert_eq!(
                frame.at(frame.layout.physical_point((button.x + 5, button.y + 5))),
                Action::LivePhoto
            );
        }
        v.live_available = false;
        assert!(
            !draw(v)
                .hits
                .iter()
                .any(|(_, action)| *action == Action::LivePhoto)
        );
    }

    #[test]
    fn media_actions_stay_inside_the_top_bar_without_overlapping() {
        for kind in [Kind::Image, Kind::Video] {
            let media = Media {
                kind,
                ..Default::default()
            };
            let mut v = video(&media);
            if kind == Kind::Image {
                v.photo_position = Some((0, 3));
                v.live_available = true;
            } else {
                v.resume = Some(72.0);
                v.prepare = Some(PrepareView {
                    cached: true,
                    legacy: false,
                    playing: false,
                    in_cache: false,
                    suggested: true,
                    file_name: "sample.mp4",
                    status: None,
                });
            }
            v.update = Some(UpdateView {
                version: "2.0",
                progress: None,
            });
            for native_titlebar in [false, true] {
                v.native_titlebar = native_titlebar;
                for width in [140, 320, 530, 1100] {
                    v.w = width;
                    let frame = draw(v);
                    let (w, h) = frame.resolution();
                    let bar = TopBar::new(View { w, h, ..v });
                    assert_eq!(
                        bar.actions.iter().flatten().count(),
                        if kind == Kind::Image { 2 } else { 3 }
                    );
                    if width == 1100 {
                        assert_eq!(bar.height, TOP_HEIGHT);
                    }
                    for &(action, rect) in bar.actions.iter().flatten() {
                        let expected = match action {
                            TopAction::Edit => Action::EditPhoto,
                            TopAction::Slideshow => Action::Menu(Menu::Slideshow),
                            TopAction::Prepare => Action::Menu(Menu::Prepare),
                            TopAction::Resume => Action::Resume(72.0),
                            TopAction::Restart => Action::StartOver,
                        };
                        assert!(rect.x >= 0 && rect.x + rect.w <= w);
                        assert!(rect.y + rect.h < bar.height);
                        for point in [
                            (rect.x + 2, rect.y + 2),
                            (rect.x + rect.w - 2, rect.y + rect.h - 2),
                        ] {
                            assert_eq!(frame.at(frame.layout.physical_point(point)), expected);
                        }
                        for (other, target) in &frame.hits {
                            if *target == expected || *target == Action::DragWindow {
                                continue;
                            }
                            assert!(
                                rect.x + rect.w <= other.x
                                    || other.x + other.w <= rect.x
                                    || rect.y + rect.h <= other.y
                                    || other.y + other.h <= rect.y
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn slideshow_submenus_expose_transition_and_time_choices() {
        let media = Media {
            kind: Kind::Image,
            ..Default::default()
        };
        let mut v = video(&media);
        v.photo_position = Some((0, 2));
        v.menu = Some(Menu::SlideshowTransition);
        let frame = draw(v);
        for transition in Transition::ALL {
            assert!(
                frame
                    .hits
                    .iter()
                    .any(|(_, action)| *action == Action::SlideshowTransition(transition))
            );
        }
        v.menu = Some(Menu::SlideshowTime);
        let frame = draw(v);
        for seconds in slideshow::TIMES {
            assert!(
                frame
                    .hits
                    .iter()
                    .any(|(_, action)| *action == Action::SlideshowTime(seconds))
            );
        }
    }

    #[test]
    fn slideshow_chrome_and_its_hit_targets_hide_together() {
        let media = Media {
            kind: Kind::Image,
            ..Default::default()
        };
        let mut v = video(&media);
        v.photo_position = Some((1, 3));
        v.slideshow_playing = true;
        v.live_available = true;
        v.controls_opacity = 0;
        v.controls_interactive = false;
        let hidden = draw(v);
        assert!(hidden.osd().is_empty());
        assert!(hidden.hits.is_empty());
        v.controls_opacity = 255;
        v.controls_interactive = true;
        let shown = draw(v);
        assert!(
            shown
                .hits
                .iter()
                .any(|(_, action)| *action == Action::StopSlideshow)
        );
    }

    fn video(media: &Media) -> View<'_> {
        View {
            w: 1100,
            h: 660,
            backing_scale: 1.0,
            mouse: (0, 0),
            media,
            update: None,
            opening: None,
            failure: None,
            bookmarks: &[],
            history_detail: None,
            chapters: &[],
            focus: None,
            tooltips: false,
            photo_position: None,
            live_available: false,
            live_playing: false,
            gallery: None,
            photo_origin: (0, 0),
            prepare: None,
            timeline: None,
            caption: None,
            caption_style: CaptionStyle::default(),
            subtitle_direction: None,
            subtitle_encoding: ENCODINGS[0],
            subtitle_font: None,
            font_catalog: &Catalog::Unloaded,
            font_query: "",
            photo_zoom: Some(PhotoZoom::Fit),
            slideshow_playing: false,
            slideshow_settings: slideshow::Settings::default(),
            slideshow_music: None,
            picking_file: false,
            stream: None,
            network_browser: None,
            resume: None,
            paused: false,
            muted: false,
            repeat: RepeatMode::Off,
            editor: None,
            fullscreen: false,
            native_titlebar: false,
            resize_grips: false,
            controls_interactive: true,
            controls_opacity: 255,
            buffering: false,
            volume: 80.0,
            position: 10.0,
            duration: 60.0,
            buffered: 55.0,
            menu: None,
            context_anchor: None,
            context_gallery_photo: None,
            scroll: 0,
            hdr: Hdr::Auto,
            mapping: MappingControls::default(),
            devices: &[],
            decoder: DecodeChoice::Auto,
            render_mode: RenderMode::Auto,
            picture: picture::Settings::default(),
            fast_render: false,
            speed: 1.0,
            sync_delay: SyncDelay::default(),
            seekable: true,
            quality: "max",
            toast: "",
        }
    }

    #[test]
    fn logo_is_drawn_on_the_home_screen_and_in_about_but_not_over_media() {
        let empty = Media::default();
        let mut home = video(&empty);
        let (x, y, w, h) = draw(home).logo_bounds().unwrap();
        assert!((x * 2 + w - home.w).abs() <= 2);
        assert!(y > 44 && w == h);
        home.opening = Some(Duration::ZERO);
        assert_eq!(draw(home).logo_bounds(), None);
        home.opening = None;
        home.menu = Some(Menu::Open);
        assert_eq!(draw(home).logo_bounds(), None);
        home.menu = None;
        home.h = 180;
        assert_eq!(draw(home).logo_bounds(), None);

        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut playing = video(&media);
        assert_eq!(draw(playing).logo_bounds(), None);
        playing.menu = Some(Menu::About);
        let (_, _, w_about, _) = draw(playing).logo_bounds().unwrap();
        assert!(w_about < w);
    }

    #[test]
    fn audio_and_subtitle_choices_line_up_with_their_controls_and_section_headings() {
        use crate::state::Track;

        let media = Media {
            kind: Kind::Video,
            tracks: vec![
                Track {
                    kind: "audio".into(),
                    id: 2,
                    title: "English audio".into(),
                    selected: true,
                    cover: false,
                },
                Track {
                    kind: "sub".into(),
                    id: 3,
                    title: "English subtitles".into(),
                    selected: true,
                    cover: false,
                },
            ],
            ..Default::default()
        };
        let mut v = video(&media);
        for (menu, kind, title, track, label) in [
            (
                Menu::Audio,
                DelayTrack::Audio,
                "Available audio tracks",
                Action::Audio(2),
                "English audio",
            ),
            (
                Menu::Subtitles,
                DelayTrack::Subtitle,
                "Available subtitles",
                Action::Subtitles(3),
                "English subtitles",
            ),
        ] {
            v.menu = Some(menu);
            let frame = draw(v);
            let hit = |action| {
                frame
                    .hits
                    .iter()
                    .find(|(_, target)| *target == action)
                    .unwrap()
                    .0
            };
            let panel = hit(Action::Scroll(0));
            let minus = hit(Action::Delay(kind, Some(Step::Decrease)));
            let choice = hit(track);
            assert_eq!(choice.x, panel.x + CONTROL_INSET);
            assert_eq!(choice.x + 1, minus.x);
            let lines: Vec<_> = frame.osd().lines().collect();
            let heading = lines.iter().position(|line| line.ends_with(title)).unwrap();
            let option = lines.iter().position(|line| line.ends_with(label)).unwrap();
            assert!(heading < option);
            assert!(lines[heading].contains(&format!("\\pos({},", choice.x)));
            assert!(lines[option].contains(&format!("\\pos({},", choice.x + pixels(8))));
            if menu == Menu::Subtitles {
                for action in [
                    Action::Subtitles(0),
                    Action::OpenSubtitles,
                    Action::Menu(Menu::SubtitleEncoding),
                    Action::Menu(Menu::SubtitleFont),
                ] {
                    let other = hit(action);
                    assert_eq!((other.x, other.w), (choice.x, choice.w));
                }
            }
        }
    }

    #[test]
    fn subtitle_controls_are_segmented_and_encoding_menu_selects_codepages() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut v = video(&media);
        v.menu = Some(Menu::Subtitles);
        let frame = draw(v);
        let hit = |target| frame.hits.iter().find(|(_, a)| *a == target).unwrap().0;
        let ltr = hit(Action::SubtitleDirection(Direction::Ltr));
        let rtl = hit(Action::SubtitleDirection(Direction::Rtl));
        assert_eq!(ltr.x + ltr.w, rtl.x);
        assert_eq!(ltr.y, rtl.y);
        assert!(hit(Action::Menu(Menu::SubtitleEncoding)).y > rtl.y + rtl.h);
        assert!(
            hit(Action::Menu(Menu::SubtitleFont)).y > hit(Action::Menu(Menu::SubtitleEncoding)).y
        );
        v.menu = Some(Menu::SubtitleEncoding);
        let frame = draw(v);
        assert!(frame.hits.iter().any(
            |(_, action)| matches!(action, Action::SubtitleEncoding(e) if e.label.contains("1256"))
        ));
    }

    #[test]
    fn font_picker_keeps_original_indices_when_filtered() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let catalog = Catalog::Ready(vec!["DejaVu Sans".into(), "Noto Sans Arabic".into()]);
        let mut v = video(&media);
        v.menu = Some(Menu::SubtitleFont);
        v.font_catalog = &catalog;
        let unfiltered = draw(v);
        assert!(
            unfiltered
                .hits
                .iter()
                .any(|(_, action)| *action == Action::SubtitleFont(None))
        );
        v.font_query = "ARABIC";
        let filtered = draw(v);
        assert!(
            filtered
                .hits
                .iter()
                .any(|(_, action)| *action == Action::SubtitleFont(Some(1)))
        );
        assert!(
            !filtered
                .hits
                .iter()
                .any(|(_, action)| *action == Action::SubtitleFont(Some(0)))
        );
    }

    #[test]
    fn directed_subtitle_inherits_the_selected_mpv_font() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut v = video(&media);
        v.caption = Some("test caption");
        let frame = draw(v);
        let cue = frame
            .osd()
            .lines()
            .find(|line| line.ends_with("test caption"))
            .unwrap();
        assert!(cue.contains(r"\fs31.67\bord1.38"));
        assert!(!cue.contains(r"\fn"));
    }

    #[test]
    fn subtitles_rise_when_the_bar_is_visible_in_wide_and_compact_views() {
        for (width, height) in [(1100, 660), (480, 440)] {
            let (w, h) = Layout::new(width, height, 1.0).logical;
            let pos = subtitle_position((width, height), 1.0, true);
            assert!(i32::from(100 - pos) * h / 100 >= video_bar_height(w));
            assert_eq!(subtitle_position((width, height), 1.0, false), 100);
        }
    }

    #[test]
    fn prepare_panel_can_start_cancel_and_play_the_cached_copy() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut v = video(&media);
        let mut p = crate::prepare::Progress::default();
        p.done = 5.0;
        p.total = 10.0;
        let status = Status::Running(Method::Gpu, p);
        v.menu = Some(Menu::Prepare);
        for (status, action) in [
            (None, Action::StartPreparation),
            (Some(&status), Action::CancelPreparation),
            (Some(&Status::Ready), Action::PlayPrepared),
        ] {
            v.prepare = Some(PrepareView {
                in_cache: false,
                suggested: true,
                cached: false,
                legacy: false,
                playing: false,
                file_name: "sample-coffee.mp4",
                status,
            });
            let frame = draw(v);
            assert!(frame.hits.iter().any(|(_, a)| *a == action));
            if action == Action::CancelPreparation {
                assert!(frame.osd().contains("50%"));
                assert!(frame.osd().contains("ETA"));
            }
        }
    }

    #[test]
    fn scaled_volume_hitbox_follows_the_track() {
        let media = Media {
            kind: Kind::Video,
            ..Media::default()
        };
        let frame = draw(video(&media));
        assert_eq!(frame.resolution(), (1000, 600));
        let point = |x, y| frame.layout.physical_point((x, y));
        assert_eq!(frame.at(point(254, 574)), Action::SetVolume(0));
        assert_eq!(frame.at(point(283, 574)), Action::SetVolume(50));
        assert_eq!(frame.at(point(312, 574)), Action::SetVolume(100));
        assert_eq!(frame.at(point(230, 574)), Action::Mute);
        assert_eq!(frame.volume_at(point(345, 400), false), None);
        assert_eq!(frame.volume_at(point(345, 400), true), Some(100));
        assert_eq!(frame.volume_at(point(190, 400), true), Some(0));
    }

    #[test]
    fn repeat_is_left_of_volume_and_distinguishes_all_modes() {
        for kind in [Kind::Video, Kind::Music] {
            let media = Media {
                kind,
                ..Media::default()
            };
            let mut view = video(&media);
            for width in [1100, 810, 410, 250] {
                view.w = width;
                let off = draw(view);
                let (repeat, _) = off.hits.iter().find(|(_, a)| *a == Action::Repeat).unwrap();
                let (volume, _) = off.hits.iter().find(|(_, a)| *a == Action::Mute).unwrap();
                assert!(repeat.x + repeat.w <= volume.x);
                assert_eq!(repeat.y, volume.y);

                view.repeat = RepeatMode::One;
                let one = draw(view);
                view.repeat = RepeatMode::Playlist;
                let playlist = draw(view);
                assert_ne!(off.osd(), playlist.osd());
                assert_ne!(one.osd(), playlist.osd());
                view.repeat = RepeatMode::Off;
            }
            view.live_playing = true;
            assert!(!draw(view).hits.iter().any(|(_, a)| *a == Action::Repeat));
        }
    }

    #[test]
    fn photo_context_and_editor_expose_their_own_controls() {
        let media = Media {
            kind: Kind::Image,
            ..Media::default()
        };
        let mut view = video(&media);
        view.menu = Some(Menu::Context);
        let frame = draw(view);
        assert!(frame.focus_targets(false).contains(&Action::CopyPhoto));
        assert!(frame.focus_targets(false).contains(&Action::EditPhoto));
        assert!(!frame.focus_targets(false).contains(&Action::Repeat));

        let mut editor = Editor::new(crate::engine::Snapshot {
            width: 2,
            height: 1,
            pixels: vec![255; 8],
        })
        .unwrap();
        editor.apply(Edit::Tool(Tool::Pencil)).unwrap();
        view.menu = None;
        view.editor = Some(&editor);
        for width in [280, 1000] {
            view.w = width;
            let frame = draw(view);
            let (x, y, w, h) = frame.edit_bounds.unwrap().image;
            assert!(x >= 0 && y > 0 && x + w <= width && y + h < view.h);
            let controls = frame.focus_targets(true);
            for edit in [
                Edit::Tool(Tool::Crop),
                Edit::Tool(Tool::Pencil),
                Edit::Color(5),
                Edit::Width(64),
                Edit::RotateRight,
                Edit::RotateLeft,
                Edit::FlipHorizontal,
                Edit::FlipVertical,
                Edit::Copy,
                Edit::Save,
                Edit::Close,
            ] {
                assert!(controls.contains(&Action::PhotoEdit(edit)));
            }
            assert!(!controls.contains(&Action::Next));
            assert_eq!(frame.at((x + w / 2, y + h / 2)), Action::ClickStage);
        }
    }

    #[test]
    fn compact_player_keeps_primary_controls_and_more_can_be_navigated() {
        let media = Media {
            kind: Kind::Video,
            ..Media::default()
        };
        let mut v = video(&media);
        v.w = 410;
        let frame = draw(v);
        assert!(frame.seek.is_some());
        let controls = frame.focus_targets(true);
        for action in [
            Action::Play,
            Action::Mute,
            Action::Menu(Menu::Subtitles),
            Action::Menu(Menu::More),
            Action::Fullscreen,
        ] {
            assert!(controls.contains(&action));
        }
        assert!(controls.contains(&Action::Repeat));
        v.menu = Some(Menu::More);
        v.focus = Some(&Action::Repeat);
        let menu = draw(v);
        assert!(menu.focus_targets(false).contains(&Action::Repeat));
        assert!(!menu.focus_targets(true).contains(&Action::Mute));
        v.repeat = RepeatMode::Playlist;
        assert_ne!(menu.osd(), draw(v).osd());
    }

    #[test]
    fn playback_menu_combines_speed_hdr_decoder_and_rendering() {
        let media = Media {
            kind: Kind::Video,
            ..Media::default()
        };
        let mut view = video(&media);
        let toolbar = draw(view);
        assert!(toolbar.osd().contains(icon_path("Settings", 19)));
        assert!(!toolbar.osd().lines().any(|line| line.ends_with("Playback")));
        view.menu = Some(Menu::Playback);
        let frame = draw(view);
        let (bounds, _) = frame
            .hits
            .iter()
            .find(|(_, action)| *action == Action::Scroll(0))
            .unwrap();
        assert_eq!(bounds.w, pixels(PLAYBACK_WIDTH));
        for (label, menu) in [
            ("Video decoder", Menu::Decoder),
            ("Rendering quality", Menu::Rendering),
        ] {
            assert!(
                frame
                    .osd()
                    .lines()
                    .any(|line| line.contains(r"\fs13") && line.ends_with(label))
            );
            let (r, _) = frame
                .hits
                .iter()
                .find(|(_, a)| *a == Action::Menu(menu))
                .unwrap();
            let point = frame.layout.physical_point((r.x + 25, r.y + 10));
            assert_eq!(frame.at(point), Action::Menu(menu));

            view.menu = Some(menu);
            let submenu = draw(view);
            assert!(
                submenu
                    .osd()
                    .lines()
                    .any(|line| line.ends_with("Back to Playback"))
            );
            assert!(
                submenu
                    .hits
                    .iter()
                    .any(|(_, action)| *action == Action::Menu(Menu::Playback))
            );
        }
        for action in [
            Action::Speed(Step::Decrease),
            Action::Speed(Step::Increase),
            Action::Hdr(Hdr::Prefer),
        ] {
            assert!(frame.hits.iter().any(|(_, a)| *a == action));
        }
        view.menu = Some(Menu::Playback);
        view.speed = 0.25;
        view.seekable = false;
        assert!(
            !draw(view)
                .hits
                .iter()
                .any(|(_, a)| *a == Action::Speed(Step::Decrease))
        );
        assert!(frame.osd().lines().any(|line| line.ends_with("1.0×")));
        assert_eq!(speed_label(1.25), "1.25×");
        assert_eq!(speed_label(1.5), "1.5×");
        assert_eq!(speed_label(-64.0), "−64.0×");
    }

    #[test]
    fn speed_and_delay_steppers_have_the_same_left_inset() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut view = video(&media);
        view.sync_delay = SyncDelay::default().advance(Step::Increase).unwrap();
        for (menu, minus, plus, label) in [
            (
                Menu::Playback,
                Action::Speed(Step::Decrease),
                Action::Speed(Step::Increase),
                "1.0×",
            ),
            (
                Menu::Audio,
                Action::Delay(DelayTrack::Audio, Some(Step::Decrease)),
                Action::Delay(DelayTrack::Audio, Some(Step::Increase)),
                "+50 ms",
            ),
            (
                Menu::Subtitles,
                Action::Delay(DelayTrack::Subtitle, Some(Step::Decrease)),
                Action::Delay(DelayTrack::Subtitle, Some(Step::Increase)),
                "+50 ms",
            ),
        ] {
            view.menu = Some(menu);
            let frame = draw(view);
            let hit = |action| frame.hits.iter().find(|(_, a)| *a == action).unwrap().0;
            let bounds = hit(Action::Scroll(0));
            let left = hit(minus);
            let right = hit(plus);
            assert_eq!(left.x, bounds.x + pixels(13) + 1);
            assert_eq!(right.x + right.w, left.x + pixels(158) - 2);
            assert_eq!(left.y, right.y);
            assert!(frame.osd().lines().any(|line| line.ends_with(label)));
            if let Some(track) = match menu {
                Menu::Audio => Some(DelayTrack::Audio),
                Menu::Subtitles => Some(DelayTrack::Subtitle),
                _ => None,
            } {
                assert!(
                    frame
                        .osd()
                        .lines()
                        .any(|line| line.ends_with(track.label()))
                );
                let reset = hit(Action::Delay(track, None));
                let point = frame
                    .layout
                    .physical_point((reset.x + reset.w / 2, reset.y + reset.h / 2));
                assert_eq!(frame.at(point), Action::Delay(track, None));
            }
        }
    }

    #[test]
    fn timeline_preview_uses_the_same_track_as_seek_and_stays_inside_window() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        for width in [1100, 420] {
            let mut v = video(&media);
            v.w = width;
            let frame = draw(v);
            let (w, h) = frame.resolution();
            let bar = h - video_bar_height(w);
            for x in [14, w / 2, w - 14] {
                let point = frame.layout.physical_point((x, bar + 9));
                let hover = seek_hover((width, v.h), v.backing_scale, point).unwrap();
                assert_eq!(frame.at(point), Action::Seek(hover.fraction));
                let (x, y, image_w, image_h) = hover.image_bounds;
                assert!(x >= 0 && x + image_w <= width && y >= 0 && y + image_h < v.h);
                if width == 1100 {
                    assert_eq!(hover.box_rect.w, 400);
                    assert!(hover.image.w >= 2 * 192 && hover.image.h >= 2 * 108);
                } else {
                    assert!(hover.box_rect.w < 400);
                }
            }
            assert!(
                seek_hover(
                    (width, v.h),
                    v.backing_scale,
                    frame.layout.physical_point((w / 2, bar + 33))
                )
                .is_none()
            );
        }
    }

    #[test]
    fn retina_overlay_and_hit_targets_keep_their_size_in_points() {
        let media = Media {
            kind: Kind::Video,
            ..Default::default()
        };
        let mut v = video(&media);
        let standard = draw(v);
        v.w *= 2;
        v.h *= 2;
        v.backing_scale = 2.0;
        let retina = draw(v);
        assert_eq!(standard.resolution(), retina.resolution());
        let (w, h) = retina.resolution();
        let center = standard
            .layout
            .physical_point((w / 2, h - video_bar_height(w) + 9));
        let doubled = (center.0 * 2, center.1 * 2);
        assert_eq!(standard.at(center), retina.at(doubled));
        let hover = seek_hover((v.w, v.h), v.backing_scale, doubled).unwrap();
        let baseline = seek_hover((v.w / 2, v.h / 2), 1.0, center).unwrap();
        assert_eq!(retina.at(doubled), Action::Seek(hover.fraction));
        assert_eq!(
            (hover.image.w, hover.image.h),
            (baseline.image.w, baseline.image.h)
        );
        // Both edges are rounded separately to keep the bitmap aligned.
        assert!((hover.image_bounds.2 - 2 * baseline.image_bounds.2).abs() <= 2);
        assert!((hover.image_bounds.3 - 2 * baseline.image_bounds.3).abs() <= 2);
        assert_eq!(
            subtitle_position((v.w, v.h), 2.0, true),
            subtitle_position((v.w / 2, v.h / 2), 1.0, true)
        );
    }

    #[test]
    fn bare_bars_and_video_have_distinct_click_targets() {
        let media = Media {
            kind: Kind::Video,
            ..Media::default()
        };
        let frame = draw(video(&media));
        let point = |x, y| frame.layout.physical_point((x, y));
        assert_eq!(frame.at(point(500, 20)), Action::DragWindow);
        assert_eq!(frame.at(point(500, 250)), Action::ClickStage);
        assert_eq!(frame.at(point(500, 575)), Action::ClickBar);
        assert_eq!(frame.at(point(27, 575)), Action::Play);
    }

    #[test]
    fn update_is_next_to_top_bar_info_and_disabled_during_download() {
        let media = Media::default();
        let mut v = video(&media);
        assert!(!draw(v).focus_targets(true).contains(&Action::Update));
        v.update = Some(UpdateView {
            version: "1.14.0",
            progress: None,
        });
        let f = draw(v);
        let info = f
            .hits
            .iter()
            .find(|(_, action)| *action == Action::Menu(Menu::About))
            .unwrap()
            .0;
        let update = f
            .hits
            .iter()
            .find(|(_, action)| *action == Action::Update)
            .unwrap()
            .0;
        assert_eq!(update.y, info.y);
        assert!(update.x + update.w < info.x);
        v.update.as_mut().unwrap().progress = Some(50);
        let downloading = draw(v);
        assert!(downloading.osd().contains("50%"));
        assert!(!downloading.focus_targets(true).contains(&Action::Update));
    }

    #[test]
    fn native_titlebar_owns_window_buttons_and_media_info_has_a_play_frame() {
        let media = Media {
            kind: Kind::Video,
            ..Media::default()
        };
        let mut view = video(&media);
        view.native_titlebar = true;
        let frame = draw(view);
        assert!(frame.osd().contains(icon_path("SquarePlay", 19)));
        assert!(
            frame
                .hits
                .iter()
                .any(|(_, action)| *action == Action::Menu(Menu::Info))
        );
        assert!(!frame.hits.iter().any(|(_, action)| matches!(
            action,
            Action::Minimize | Action::Maximize | Action::Quit
        )));
    }

    #[test]
    fn icons_align_to_physical_pixels_without_stretching() {
        let side = 19;
        for (w, h, backing_scale) in [(1049, 631, 1.0), (2099, 1263, 2.0)] {
            let layout = Layout::new(w, h, backing_scale);
            let (origin, zoom) = layout.pixel_aligned_icon((300, 444), side);
            let check = |offset: f64, zoom: f64, physical: i32, logical: i32| {
                let scale = f64::from(physical) / f64::from(logical);
                let start = offset * scale;
                assert!((start - start.round()).abs() < 0.0001);
                let actual_size = f64::from(side) * zoom / 100.0 * scale;
                assert!((actual_size - f64::from(pixels(side)) * backing_scale).abs() < 0.0001);
            };
            check(origin.0, zoom.0, layout.physical.0, layout.logical.0);
            check(origin.1, zoom.1, layout.physical.1, layout.logical.1);
        }
    }

    #[test]
    fn context_menu_stays_in_window_and_current_playlist_entry_is_bold() {
        let media = Media {
            kind: Kind::Video,
            path: "/media/current.mkv".into(),
            playlist: vec!["/media/first.mkv".into(), "/media/current.mkv".into()],
            index: Some(1),
            ..Media::default()
        };
        let mut view = video(&media);
        view.menu = Some(Menu::Context);
        view.context_anchor = Some((1099, 659));
        let frame = draw(view);
        let (bounds, _) = frame
            .hits
            .iter()
            .find(|(_, action)| *action == Action::Scroll(0))
            .unwrap();
        let point = frame
            .layout
            .physical_point((bounds.x + 15, bounds.y + pixels(43 + 56)));
        assert!(bounds.x + bounds.w < 1000 && bounds.y + bounds.h < 600);
        assert_eq!(frame.at(point), Action::ShowInPlaylist);
        view.menu = Some(Menu::Playlist);
        let frame = draw(view);
        assert!(
            frame
                .osd()
                .lines()
                .any(|line| line.contains(r"\b1") && line.ends_with("02  current.mkv"))
        );
    }

    #[test]
    fn fading_controls_share_artwork_opacity_and_stop_accepting_hits() {
        let media = Media {
            kind: Kind::Video,
            ..Media::default()
        };
        let mut view = video(&media);
        view.controls_interactive = false;
        view.controls_opacity = 128;
        let frame = draw(view);
        assert!(frame.osd().contains(r"\1a&H7F&"));
        assert!(
            frame.osd().lines().any(
                |line| line.contains(icon_path("FolderOpen", 14)) && line.contains(r"\1a&H7F&")
            )
        );
        assert!(
            frame
                .osd()
                .lines()
                .any(|line| line.contains(icon_path("Pause", 20)) && line.contains(r"\1a&H7F&"))
        );
        assert_eq!(
            frame.at(frame.layout.physical_point((248, 574))),
            Action::ClickStage
        );
        view.controls_opacity = 0;
        let frame = draw(view);
        assert!(frame.osd().is_empty());
    }

    #[test]
    fn open_button_and_menu_align_at_the_left_edge() {
        let media = Media::default();
        let mut view = video(&media);
        let frame = draw(view);
        assert_eq!(
            frame.at(frame.layout.physical_point((OPEN_LEFT + 10, 20))),
            Action::Menu(Menu::Open),
        );
        view.menu = Some(Menu::Open);
        let frame = draw(view);
        let (panel, _) = frame
            .hits
            .iter()
            .find(|(_, a)| *a == Action::Scroll(0))
            .unwrap();
        assert_eq!(panel.x, OPEN_LEFT);
    }
}
