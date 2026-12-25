//! Minimal, dynamically linked libmpv client API. The mpv video output owns
//! the native Wayland surface; pixels never enter an SDR Rust GUI framebuffer.
use libloading::Library;
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    cell::{Cell, Ref, RefCell},
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::raw::c_double,
    path::{Path, PathBuf},
    ptr, slice,
};

type Handle = *mut c_void;
const MPV_FORMAT_NODE: c_int = 6;
const PLAYLIST_OBSERVER: u64 = 1;
const UNLOAD_HOOK: u64 = 2;
const HUD_OBSERVER: u64 = 100;
const HUD_PROPERTIES: &[&str] = &[
    "osd-dimensions",
    "seekable",
    "duration",
    "pause",
    "mute",
    "loop-file",
    "loop-playlist",
    "fullscreen",
    "window-maximized",
    "border",
    "paused-for-cache",
    "eof-reached",
    "time-pos",
    "demuxer-cache-duration",
    "volume",
    "speed",
    "play-direction",
    "partially-seekable",
    #[cfg(target_os = "macos")]
    "display-hidpi-scale",
];

#[repr(C)]
union NodeData {
    string: *mut c_char,
    flag: c_int,
    int64: i64,
    double_: c_double,
    list: *mut NodeList,
    bytes: *mut ByteArray,
}

#[repr(C)]
struct ByteArray {
    data: *const u8,
    size: usize,
}

#[repr(C)]
struct Node {
    data: NodeData,
    format: c_int,
}

#[repr(C)]
struct NodeList {
    num: c_int,
    values: *mut Node,
    keys: *mut *mut c_char,
}

#[repr(C)]
struct MpvEvent {
    id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct PropertyChange {
    _name: *const c_char,
    format: c_int,
    data: *const Node,
}

#[repr(C)]
struct ClientMessage {
    num_args: c_int,
    args: *const *const c_char,
}

#[repr(C)]
struct EndFile {
    reason: c_int,
    error: c_int,
    playlist_entry_id: i64,
}

#[repr(C)]
struct Hook {
    _name: *const c_char,
    id: u64,
}

pub enum Event {
    Shutdown,
    Start(i64),
    Loaded,
    Unloading(Option<PlaybackPosition>),
    FrameReady,
    End {
        id: i64,
        eof: bool,
        error: Option<String>,
    },
    Action(String),
    Pointer(PointerEvent),
    PlaylistChanged,
    TextInput(String),
    Changed,
}

pub struct PlaybackPosition {
    pub seconds: f64,
    pub duration: f64,
    pub finished: bool,
}

pub enum PointerEvent {
    Down,
    Up,
    Click,
    Cancel,
}

struct Api {
    _lib: Library,
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    destroy: unsafe extern "C" fn(Handle),
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    command_string: unsafe extern "C" fn(Handle, *const c_char) -> c_int,
    command_async: unsafe extern "C" fn(Handle, u64, *const *const c_char) -> c_int,
    command_ret: unsafe extern "C" fn(Handle, *const *const c_char, *mut Node) -> c_int,
    get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    observe_property: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    free_node_contents: unsafe extern "C" fn(*mut Node),
    wait_event: unsafe extern "C" fn(Handle, c_double) -> *mut MpvEvent,
    hook_add: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    hook_continue: unsafe extern "C" fn(Handle, u64) -> c_int,
    stream_add:
        unsafe extern "C" fn(Handle, *const c_char, *mut c_void, crate::preload::OpenFn) -> c_int,
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl Api {
    fn load() -> Result<Self, String> {
        let mut error = String::new();
        let lib = crate::platform::libmpv_paths()
            .into_iter()
            .find_map(|path| match load_provider(&path) {
                Ok(lib) => Some(lib),
                Err(err) => {
                    error = err.to_string();
                    None
                }
            })
            .ok_or_else(|| {
                let help = if std::env::var_os("COFFEE_LIBMPV").is_some() {
                    "Check the COFFEE_LIBMPV path and its dependencies."
                } else if cfg!(windows) {
                    "Reinstall Coffee using the setup installer, or keep all DLLs beside Coffee.exe."
                } else if cfg!(target_os = "macos") {
                    "Install mpv with Homebrew, or reinstall the Coffee cask."
                } else {
                    "Install libmpv2 (Debian/Ubuntu) or mpv-libs (Fedora) from your package manager."
                };
                format!("Cannot load libmpv 0.41 or newer. {help}\n\n{error}")
            })?;
        unsafe {
            macro_rules! symbol {
                ($symbol:literal) => {
                    *lib.get(concat!($symbol, "\0").as_bytes())
                        .map_err(|e| format!("{}: {e}", $symbol))?
                };
            }
            Ok(Self {
                create: symbol!("mpv_create"),
                initialize: symbol!("mpv_initialize"),
                destroy: symbol!("mpv_terminate_destroy"),
                set_option_string: symbol!("mpv_set_option_string"),
                command: symbol!("mpv_command"),
                command_string: symbol!("mpv_command_string"),
                command_async: symbol!("mpv_command_async"),
                command_ret: symbol!("mpv_command_ret"),
                get_property: symbol!("mpv_get_property"),
                observe_property: symbol!("mpv_observe_property"),
                free_node_contents: symbol!("mpv_free_node_contents"),
                wait_event: symbol!("mpv_wait_event"),
                hook_add: symbol!("mpv_hook_add"),
                hook_continue: symbol!("mpv_hook_continue"),
                stream_add: symbol!("mpv_stream_cb_add_ro"),
                error_string: symbol!("mpv_error_string"),
                _lib: lib,
            })
        }
    }

    fn error(&self, code: c_int) -> String {
        c_string(unsafe { (self.error_string)(code) })
    }
}

pub(crate) fn load_provider(path: &std::ffi::OsStr) -> Result<Library, libloading::Error> {
    #[cfg(windows)]
    if Path::new(path).is_absolute() {
        // Search the dependency's install directory and trusted loader
        // directories, not the process's current working directory.
        const SEARCH_DLL_DIR: u32 = 0x100;
        const SEARCH_DEFAULT_DIRS: u32 = 0x1000;
        return unsafe {
            libloading::os::windows::Library::load_with_flags(
                path,
                SEARCH_DLL_DIR | SEARCH_DEFAULT_DIRS,
            )
        }
        .map(Into::into);
    }
    unsafe { Library::new(path) }
}

fn c_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // Each string comes from the live libmpv client or event.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn to_value(node: &Node) -> Value {
    // The active union member and buffer lengths are defined by libmpv's
    // node format. The caller has not freed the owning node yet.
    unsafe {
        match node.format {
            1 | 2 => Value::String(c_string(node.data.string)),
            3 => Value::Bool(node.data.flag != 0),
            4 => Value::from(node.data.int64),
            5 => Value::from(node.data.double_),
            7 | 8 if !node.data.list.is_null() => {
                let list = &*node.data.list;
                if list.num <= 0 || list.values.is_null() {
                    return if node.format == 7 {
                        Value::Array(vec![])
                    } else {
                        Value::Object(Map::new())
                    };
                }
                let values = slice::from_raw_parts(list.values, list.num as usize);
                if node.format == 7 {
                    Value::Array(values.iter().map(|item| to_value(item)).collect())
                } else if !list.keys.is_null() {
                    let keys = slice::from_raw_parts(list.keys, values.len());
                    Value::Object(
                        keys.iter()
                            .zip(values)
                            .map(|(&key, value)| (c_string(key), to_value(value)))
                            .collect(),
                    )
                } else {
                    Value::Null
                }
            }
            _ => Value::Null,
        }
    }
}

pub struct Engine {
    api: Api,
    handle: Handle,
    prepared_source: RefCell<Option<tempfile::NamedTempFile>>,
    source_error: RefCell<Option<String>>,
    midi: RefCell<Option<PendingMidi>>,
    photo_decode: RefCell<Option<(u64, bool, crate::image_source::Job)>>,
    raw_mode: Cell<Option<&'static str>>,
    cancelled_source: Cell<bool>,
    cache: Option<crate::preload::Cache>,
    stream_slot: Box<crate::preload::StreamSlot>,
    photo_zoom: Cell<crate::state::PhotoZoom>,
    preview_raw: bool,
    hud_properties: RefCell<[Option<Value>; HUD_PROPERTIES.len()]>,
}

pub struct HudProperties<'a> {
    engine: &'a Engine,
    values: Ref<'a, [Option<Value>; HUD_PROPERTIES.len()]>,
}

impl HudProperties<'_> {
    pub fn get(&self, name: &str) -> Cow<'_, Value> {
        HUD_PROPERTIES
            .iter()
            .position(|&property| property == name)
            .and_then(|index| self.values[index].as_ref())
            .map_or_else(|| Cow::Owned(self.engine.get(name)), Cow::Borrowed)
    }
}

struct PendingMidi {
    hook: u64,
    job: crate::midi::Job,
}

enum Output {
    Window,
    Test,
    Soundtrack,
    Gallery,
}

pub struct Snapshot {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

const SNAPSHOT_ARGS: [*const c_char; 4] = [
    c"screenshot-raw".as_ptr(),
    c"scaled".as_ptr(),
    c"bgra".as_ptr(),
    ptr::null(),
];
const PHOTO_SNAPSHOT_ARGS: [*const c_char; 4] = [
    c"screenshot-raw".as_ptr(),
    c"video".as_ptr(),
    c"rgba".as_ptr(),
    ptr::null(),
];
const MAX_PHOTO_PIXELS: u64 = 64 * 1024 * 1024;

impl Engine {
    pub fn append_files<'a>(
        &self,
        files: impl Iterator<Item = &'a Path> + Clone,
    ) -> Result<(), String> {
        // Batch direct loads, not a temporary playlist. mpv restricts stream
        // protocols for items loaded through a playlist, including our
        // in-memory photo source.
        if files.clone().nth(15).is_some()
            && files
                .clone()
                .all(|path| path.is_absolute() && path.to_str().is_some())
        {
            let mut list = String::new();
            for path in files {
                if !list.is_empty() {
                    list.push_str("; ");
                }
                list.push_str("raw loadfile \"");
                for ch in path.to_str().unwrap().chars() {
                    match ch {
                        '"' | '\\' => {
                            list.push('\\');
                            list.push(ch);
                        }
                        '\n' => list.push_str("\\n"),
                        '\r' => list.push_str("\\r"),
                        _ => list.push(ch),
                    }
                }
                list.push_str("\" append");
            }
            let list = CString::new(list).map_err(|_| "Invalid playlist filename")?;
            let code = unsafe { (self.api.command_string)(self.handle, list.as_ptr()) };
            return if code < 0 {
                Err(self.api.error(code))
            } else {
                Ok(())
            };
        }
        for path in files {
            self.command(&["loadfile", &path.to_string_lossy(), "append"])?;
        }
        Ok(())
    }

    pub fn create(
        input_conf: Option<&Path>,
        headless: bool,
        vulkan_device: Option<&str>,
        automatic_hwdec: &str,
        cache: Option<crate::preload::Cache>,
    ) -> Result<Self, String> {
        Self::create_with_output(
            input_conf,
            if headless {
                Output::Test
            } else {
                Output::Window
            },
            vulkan_device,
            automatic_hwdec,
            cache,
        )
    }

    pub fn soundtrack(path: &str, volume: f64, muted: bool) -> Result<Self, String> {
        let mpv = Self::create_with_output(None, Output::Soundtrack, None, "auto-safe", None)?;
        mpv.set("volume", &volume.to_string())?;
        mpv.set("mute", if muted { "yes" } else { "no" })?;
        mpv.command(&["loadfile", path])?;
        Ok(mpv)
    }

    pub fn gallery_decoder() -> Result<Self, String> {
        Self::create_with_output(None, Output::Gallery, None, "no", None)
    }

    fn create_with_output(
        input_conf: Option<&Path>,
        output: Output,
        vulkan_device: Option<&str>,
        automatic_hwdec: &str,
        cache: Option<crate::preload::Cache>,
    ) -> Result<Self, String> {
        let api = Api::load()?;
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("libmpv could not create a client".into());
        }
        let mpv = Self {
            api,
            handle,
            prepared_source: RefCell::new(None),
            source_error: RefCell::new(None),
            photo_decode: RefCell::new(None),
            raw_mode: Cell::new(None),
            midi: RefCell::new(None),
            cancelled_source: Cell::new(false),
            cache: (!matches!(output, Output::Soundtrack | Output::Gallery))
                .then(|| cache.unwrap_or_else(crate::preload::Cache::new)),
            stream_slot: Box::default(),
            photo_zoom: Cell::default(),
            preview_raw: matches!(output, Output::Gallery),
            hud_properties: RefCell::new(Default::default()),
        };
        let options = [
            ("config", "no"),
            ("terminal", "yes"),
            ("idle", "yes"),
            ("osc", "no"),
            ("osd-level", "0"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "yes"),
            ("load-scripts", "no"),
            ("load-context-menu", "no"),
            ("load-stats-overlay", "no"),
            ("load-console", "no"),
            ("load-select", "no"),
            ("load-positioning", "no"),
            ("ytdl", "no"),
            ("keep-open", "yes"),
            ("resume-playback", "no"),
            // Keep crop offsets for the renderer. Applying them in the
            // decoder can round a valid left offset to a memory boundary.
            ("vd-apply-cropping", "no"),
            ("image-display-duration", "inf"),
            ("audio-display", "embedded-first"),
            ("cache", "yes"),
            ("cache-secs", "45"),
            ("demuxer-max-bytes", "256MiB"),
            ("demuxer-max-back-bytes", "48MiB"),
            ("cache-pause-wait", "2"),
            ("network-timeout", "20"),
            ("volume-max", "100"),
            ("title", "Coffee"),
            ("audio-client-name", "Coffee"),
        ];
        for (key, value) in options {
            mpv.option(key, value)?;
        }
        if matches!(output, Output::Test | Output::Gallery) {
            for (key, value) in [("vo", "null"), ("ao", "null"), ("pause", "yes")] {
                mpv.option(key, value)?;
            }
            if matches!(output, Output::Gallery) {
                for (key, value) in [
                    ("terminal", "no"),
                    ("aid", "no"),
                    ("sid", "no"),
                    ("audio-file-auto", "no"),
                    ("sub-auto", "no"),
                    ("vd-lavc-threads", "1"),
                    ("cache", "no"),
                    (
                        "vf",
                        "lavfi=[scale=w='min(iw,320)':h='min(ih,240)':force_original_aspect_ratio=decrease:flags=area]",
                    ),
                ] {
                    mpv.option(key, value)?;
                }
            }
        } else if matches!(output, Output::Soundtrack) {
            for (key, value) in [
                ("vo", "null"),
                ("vid", "no"),
                ("keep-open", "no"),
                ("loop-file", "inf"),
                ("terminal", "no"),
                ("audio-client-name", "Coffee Slideshow"),
            ] {
                mpv.option(key, value)?;
            }
        } else {
            let wayland =
                std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
            let geometry = crate::platform::initial_window_geometry();
            for (key, value) in [
                ("vo", "gpu-next"),
                ("force-window", "immediate"),
                ("hwdec", automatic_hwdec),
                ("target-colorspace-hint", "auto"),
                ("target-colorspace-hint-mode", "target"),
                // Keep the window's SDR color interpretation fixed. Changing
                // these per file or when a video LUT is enabled also changes
                // how gpu-next presents the controls and OSD.
                ("treat-srgb-as-power22", "input"),
                ("sdr-adjust-gamma", "yes"),
                ("sub-hdr-peak", "sdr"),
                ("geometry", &geometry),
                ("auto-window-resize", "no"),
                ("keepaspect-window", "no"),
                // The compositor provides resize cursors for a decorated
                // Wayland window. X11 can keep the border without a title bar.
                ("border", "yes"),
                (
                    "title-bar",
                    if cfg!(any(windows, target_os = "macos")) {
                        "yes"
                    } else {
                        "no"
                    },
                ),
                ("window-dragging", "yes"),
                ("input-builtin-dragging", "no"),
                ("input-doubleclick-time", "0"),
                ("cursor-autohide", "3000"),
                ("drag-and-drop", "append"),
            ] {
                mpv.option(key, value)?;
            }
            if wayland {
                mpv.option("wayland-app-id", "coffee")?;
                mpv.option("wayland-edge-pixels-pointer", "12")?;
                // Prefer the display's GPU on hybrid laptops, keeping decoded
                // frames on the device where the compositor will use them.
                if let Some(device) = vulkan_device {
                    mpv.option("vulkan-device", device)?;
                }
                let context = std::env::var("KAHVE_GPU_CONTEXT")
                    .unwrap_or_else(|_| "waylandvk,wayland".to_owned());
                mpv.option("gpu-context", &context)?;
            }
            #[cfg(target_os = "linux")]
            mpv.option("x11-name", "coffee")?;
            if let Ok(decoder) = std::env::var("KAHVE_HWDEC") {
                mpv.option("hwdec", &decoder)?;
            }
        }
        if let Some(path) = input_conf {
            mpv.option("input-conf", &path.to_string_lossy())?;
        }
        if let Ok(level) = std::env::var("KAHVE_MPV_LOG") {
            mpv.option("msg-level", &level)?;
        }
        let code = unsafe { (mpv.api.initialize)(mpv.handle) };
        if code < 0 {
            return Err(mpv.api.error(code));
        }
        if matches!(output, Output::Soundtrack) {
            mpv.add_hook(0, c"on_load")?;
            return Ok(mpv);
        }
        let stream = unsafe {
            (mpv.api.stream_add)(
                mpv.handle,
                c"coffee-ram".as_ptr(),
                ptr::from_ref(&*mpv.stream_slot).cast_mut().cast(),
                crate::preload::open,
            )
        };
        if stream < 0 {
            return Err(mpv.api.error(stream));
        }
        #[cfg(target_os = "linux")]
        {
            for (scheme, open) in [
                (
                    c"coffee-share",
                    crate::remote_share::open as crate::preload::OpenFn,
                ),
                (c"coffee-sftp", crate::sftp::open as crate::preload::OpenFn),
            ] {
                let stream = unsafe {
                    (mpv.api.stream_add)(mpv.handle, scheme.as_ptr(), ptr::null_mut(), open)
                };
                if stream < 0 {
                    return Err(mpv.api.error(stream));
                }
            }
        }
        mpv.add_hook(0, c"on_load")?;
        Ok(mpv)
    }

    fn add_hook(&self, id: u64, name: &CStr) -> Result<(), String> {
        let code = unsafe { (self.api.hook_add)(self.handle, id, name.as_ptr(), 50) };
        if code < 0 {
            return Err(self.api.error(code));
        }
        Ok(())
    }

    pub fn watch_unload(&self) -> Result<(), String> {
        self.add_hook(UNLOAD_HOOK, c"on_unload")
    }

    pub fn fully_seekable(&self) -> bool {
        self.get("seekable").as_bool() == Some(true)
            && self.get("partially-seekable").as_bool() != Some(true)
    }

    pub fn playback_position(&self) -> Option<PlaybackPosition> {
        if !self.fully_seekable() {
            return None;
        }
        Some(PlaybackPosition {
            seconds: self.get("time-pos").as_f64()?,
            duration: self.get("duration").as_f64()?,
            finished: self.get("eof-reached").as_bool() == Some(true),
        })
    }

    fn option(&self, key: &str, value: &str) -> Result<(), String> {
        let name = CString::new(key).map_err(|_| "Invalid option name")?;
        let val = CString::new(value).map_err(|_| "Invalid option value")?;
        let code =
            unsafe { (self.api.set_option_string)(self.handle, name.as_ptr(), val.as_ptr()) };
        if code < 0 {
            Err(format!("{key}: {}", self.api.error(code)))
        } else {
            Ok(())
        }
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        self.run_command(args, false)
    }

    pub fn command_async(&self, args: &[&str]) -> Result<(), String> {
        self.run_command(args, true)
    }

    fn run_command(&self, args: &[&str], asynchronous: bool) -> Result<(), String> {
        let interrupt = match args.first().copied() {
            Some("loadfile") => !matches!(args.get(2), Some(&("append" | "append-play"))),
            Some("playlist-play-index" | "playlist-next" | "playlist-prev" | "stop" | "quit") => {
                true
            }
            _ => false,
        };
        if interrupt {
            self.cancel_midi();
            self.cancel_photo_decode();
        }
        let strings = args
            .iter()
            .map(|x| CString::new(*x))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Invalid command argument")?;
        let mut argv: Vec<_> = strings.iter().map(|s| s.as_ptr()).collect();
        argv.push(ptr::null());
        let code = unsafe {
            if asynchronous {
                (self.api.command_async)(self.handle, 0, argv.as_ptr())
            } else {
                (self.api.command)(self.handle, argv.as_ptr())
            }
        };
        if code < 0 {
            Err(self.api.error(code))
        } else {
            Ok(())
        }
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.command(&["set", key, value])
    }

    pub fn preload(&self, files: Vec<PathBuf>) {
        if let Some(cache) = &self.cache {
            cache.plan(files);
        }
    }

    pub fn is_preloaded(&self, path: &Path) -> bool {
        self.cache
            .as_ref()
            .is_some_and(|cache| cache.get(path).is_some())
    }

    pub fn photo_zoom(&self, zoom: crate::state::PhotoZoom, apply_now: bool) -> Result<(), String> {
        self.photo_zoom.set(zoom);
        if apply_now {
            self.apply_photo_zoom()
        } else {
            Ok(())
        }
    }

    fn apply_photo_zoom(&self) -> Result<(), String> {
        for (key, value) in self.photo_zoom.get().options() {
            self.set(&format!("file-local-options/{key}"), value)?;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Option<Snapshot> {
        let dimensions = self.get("osd-dimensions");
        let pixels = dimensions["w"]
            .as_u64()?
            .checked_mul(dimensions["h"].as_u64()?)?;
        if pixels == 0 || pixels > 16 * 1024 * 1024 {
            return None;
        }
        // Scaled, opaque BGRA for libmpv's bitmap overlay.
        self.capture(&SNAPSHOT_ARGS, 16 * 1024 * 1024)
    }

    pub fn photo_snapshot(&self) -> Option<Snapshot> {
        let dimensions = self.get("video-params");
        let pixels = dimensions["dw"]
            .as_u64()?
            .checked_mul(dimensions["dh"].as_u64()?)?;
        if pixels == 0 || pixels > MAX_PHOTO_PIXELS {
            return None;
        }
        // Unscaled, opaque RGBA for the editor. This applies the displayed
        // orientation but excludes pan, zoom, letterboxing and controls.
        self.capture(&PHOTO_SNAPSHOT_ARGS, MAX_PHOTO_PIXELS as usize)
    }

    pub fn gallery_thumbnail(&self) -> Option<Snapshot> {
        self.capture(&PHOTO_SNAPSHOT_ARGS, 320 * 240)
    }

    fn capture(&self, args: &[*const c_char; 4], max_pixels: usize) -> Option<Snapshot> {
        let mut out = Node {
            data: NodeData { int64: 0 },
            format: 0,
        };
        if unsafe { (self.api.command_ret)(self.handle, args.as_ptr(), &mut out) } < 0 {
            return None;
        }
        let snapshot = unsafe { copy_snapshot(&out, max_pixels) };
        unsafe { (self.api.free_node_contents)(&mut out) };
        snapshot
    }

    pub fn bitmap_overlay(
        &self,
        id: &str,
        (width, height): (usize, usize),
        pixels: &[u8],
        (x, y, display_w, display_h): (i32, i32, i32, i32),
    ) -> bool {
        if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(pixels.len()) {
            return false;
        }
        // overlay-add copies the buffer before the command returns.
        self.command(&[
            "overlay-add",
            id,
            &x.to_string(),
            &y.to_string(),
            &format!("&{}", pixels.as_ptr() as usize),
            "0",
            "bgra",
            &width.to_string(),
            &height.to_string(),
            &(width * 4).to_string(),
            &display_w.to_string(),
            &display_h.to_string(),
        ])
        .is_ok()
    }

    pub fn watch_playlist(&self) -> Result<(), String> {
        // MPV_FORMAT_NONE requests change notifications without copying data.
        let code = unsafe {
            (self.api.observe_property)(self.handle, PLAYLIST_OBSERVER, c"playlist".as_ptr(), 0)
        };
        if code < 0 {
            Err(self.api.error(code))
        } else {
            Ok(())
        }
    }

    pub fn watch_hud(&self) {
        for (index, name) in HUD_PROPERTIES.iter().enumerate() {
            let name = CString::new(*name).unwrap();
            // Unsupported properties keep using the normal synchronous read.
            unsafe {
                (self.api.observe_property)(
                    self.handle,
                    HUD_OBSERVER + index as u64,
                    name.as_ptr(),
                    MPV_FORMAT_NODE,
                );
            }
        }
    }

    pub fn hud_properties(&self) -> HudProperties<'_> {
        HudProperties {
            engine: self,
            values: self.hud_properties.borrow(),
        }
    }

    pub fn get(&self, key: &str) -> Value {
        let Ok(key) = CString::new(key) else {
            return Value::Null;
        };
        let mut out = Node {
            data: NodeData { int64: 0 },
            format: 0,
        };
        let code = unsafe {
            (self.api.get_property)(
                self.handle,
                key.as_ptr(),
                MPV_FORMAT_NODE,
                ptr::from_mut(&mut out).cast(),
            )
        };
        if code < 0 {
            return Value::Null;
        }
        let copied = unsafe { to_value(&out) };
        unsafe { (self.api.free_node_contents)(&mut out) };
        copied
    }

    pub fn event(&self, seconds: f64) -> Option<Event> {
        self.poll_midi();
        self.poll_photo_decode();
        let ptr = unsafe { (self.api.wait_event)(self.handle, seconds) };
        let event = unsafe { ptr.as_ref()? };
        Some(match event.id {
            0 => return None,
            1 => Event::Shutdown,
            6 => Event::Start(unsafe { *event.data.cast::<i64>().as_ref()? }),
            7 => {
                let end = unsafe { event.data.cast::<EndFile>().as_ref()? };
                let source_error = self.source_error.take();
                let cancelled = self.cancelled_source.replace(false);
                Event::End {
                    id: end.playlist_entry_id,
                    eof: end.reason == 0,
                    error: (end.reason == 4 && !cancelled)
                        .then(|| source_error.unwrap_or_else(|| self.api.error(end.error))),
                }
            }
            8 => Event::Loaded,
            21 => Event::FrameReady,
            16 => {
                let message = unsafe { event.data.cast::<ClientMessage>().as_ref()? };
                if message.num_args < 2 || message.args.is_null() {
                    return Some(Event::Changed);
                }
                let args =
                    unsafe { slice::from_raw_parts(message.args, message.num_args as usize) };
                match c_string(args[0]).as_str() {
                    "kahve" => Event::Action(c_string(args[1])),
                    "key-binding" if args.len() >= 3 && c_string(args[1]) == "kahve-primary" => {
                        match c_string(args[2]).as_bytes() {
                            [_, _, b'c'] => Event::Pointer(PointerEvent::Cancel),
                            [b'd', ..] => Event::Pointer(PointerEvent::Down),
                            [b'u', ..] => Event::Pointer(PointerEvent::Up),
                            [b'p', ..] => Event::Pointer(PointerEvent::Click),
                            _ => Event::Changed,
                        }
                    }
                    "key-binding"
                        if args.len() >= 5 && c_string(args[1]) == "coffee-text-entry" =>
                    {
                        match c_string(args[2]).as_bytes().first() {
                            Some(b'd' | b'p' | b'r') => Event::TextInput(c_string(args[4])),
                            _ => Event::Changed,
                        }
                    }
                    _ => Event::Changed,
                }
            }
            22 if event.reply_userdata == PLAYLIST_OBSERVER => Event::PlaylistChanged,
            22 if (HUD_OBSERVER..HUD_OBSERVER + HUD_PROPERTIES.len() as u64)
                .contains(&event.reply_userdata) =>
            {
                let change = unsafe { event.data.cast::<PropertyChange>().as_ref()? };
                let value = if change.format == MPV_FORMAT_NODE {
                    unsafe {
                        change
                            .data
                            .as_ref()
                            .map_or(Value::Null, |node| to_value(node))
                    }
                } else {
                    // libmpv also reports a transition to "unavailable".
                    Value::Null
                };
                self.hud_properties.borrow_mut()[(event.reply_userdata - HUD_OBSERVER) as usize] =
                    Some(value);
                Event::Changed
            }
            25 => {
                let id = unsafe { event.data.cast::<Hook>().as_ref()?.id };
                if event.reply_userdata == UNLOAD_HOOK {
                    // Read the outgoing item while the core is still holding
                    // its demuxer and exact playback position.
                    let result = Event::Unloading(self.playback_position());
                    self.continue_hook(id);
                    result
                } else {
                    self.prepare_source(id);
                    Event::Changed
                }
            }
            _ => Event::Changed,
        })
    }

    fn continue_hook(&self, id: u64) {
        unsafe { (self.api.hook_continue)(self.handle, id) };
    }

    fn cancel_midi(&self) {
        let Some(pending) = self.midi.take() else {
            return;
        };
        self.cancelled_source.set(true);
        // Drop tells the rendering thread to stop and removes the receiver.
        drop(pending.job);
        let _ = self.set("stream-open-filename", "coffee-ram://cancelled-midi");
        self.continue_hook(pending.hook);
    }

    fn poll_midi(&self) {
        let result = self
            .midi
            .borrow()
            .as_ref()
            .and_then(|pending| pending.job.take_result());
        if let Some(result) = result
            && let Some(pending) = self.midi.take()
        {
            let result = result.and_then(|file| {
                self.set("stream-open-filename", &file.path().to_string_lossy())?;
                self.prepared_source.replace(Some(file));
                Ok(())
            });
            if let Err(error) = result {
                self.fail_source(error);
            }
            self.continue_hook(pending.hook);
        }
    }

    fn fail_source(&self, error: String) {
        let _ = self.set("stream-open-filename", "coffee-ram://unreadable-source");
        self.source_error.replace(Some(error));
    }

    fn protocol_available(&self, protocol: &str) -> bool {
        self.get("protocol-list")
            .as_array()
            .is_some_and(|list| list.iter().any(|value| value.as_str() == Some(protocol)))
    }

    fn share_source(&self, scheme: &str, url: &str) -> Result<String, String> {
        if scheme == "sftp" {
            #[cfg(target_os = "linux")]
            if crate::sftp::available() {
                return Ok(format!("coffee-sftp://{url}"));
            }
            return Err(
                "Verified SFTP requires the system libssh backend (currently Linux).".into(),
            );
        }
        if self.protocol_available(scheme) {
            return Ok(url.to_owned());
        }
        #[cfg(target_os = "linux")]
        if crate::remote_share::available(scheme) {
            return Ok(format!("coffee-share://{url}"));
        }
        #[cfg(windows)]
        if scheme == "smb" {
            let path = url::Url::parse(&format!("file://{}", &url[6..]))
                .ok()
                .and_then(|url| url.to_file_path().ok())
                .ok_or("Couldn’t convert the SMB URL to a Windows share path.")?;
            return Ok(path.to_string_lossy().into_owned());
        }
        Err(format!(
            "This libmpv build does not support {scheme} URLs and no compatible system share library was found."
        ))
    }

    pub fn disc_menu_available(&self) -> bool {
        self.get("options/disc-menu").as_bool().is_some()
    }

    fn prepare_device(&self, source: crate::device_source::Source<'_>) -> Result<(), String> {
        let (protocol, option) = source.runtime();
        if !self.protocol_available(protocol) {
            return Err(format!(
                "This libmpv build does not support {protocol} inputs."
            ));
        }
        if source.optical_menu() && source.target == "menu" && !self.disc_menu_available() {
            return Err("Disc menus require libmpv 0.42 or newer with disc navigation.".into());
        }
        if let Some((option, path)) = option.zip(source.device) {
            self.set(&format!("file-local-options/{option}"), path)?;
        }
        if source.kind == "dvb"
            && let Some(channels) = std::env::var_os("COFFEE_DVB_CHANNELS").map(PathBuf::from)
        {
            if !channels.is_file() {
                return Err("COFFEE_DVB_CHANNELS must point to an existing channel list.".into());
            }
            self.set("file-local-options/dvbin-file", &channels.to_string_lossy())?;
        }
        if matches!(source.kind, "av" | "dvb") {
            // Live devices shouldn't queue seconds of content or wait for a cache fill.
            let _ = self.set("file-local-options/cache", "no");
        }
        self.set(
            "stream-open-filename",
            &format!("{protocol}://{}", source.target),
        )
    }

    fn prepare_source(&self, hook: u64) {
        self.prepared_source.replace(None);
        self.source_error.replace(None);
        self.raw_mode.set(None);
        self.stream_slot.clear();
        let source = self.get("stream-open-filename");
        let Some(path) = source.as_str() else {
            self.continue_hook(hook);
            return;
        };
        if let Some(device) = crate::device_source::Source::parse(path) {
            if device.kind == "vcd" {
                let track = device.target.parse().unwrap_or(1);
                let source = device.device.map(PathBuf::from);
                match crate::midi::Job::spawn("Video CD", move |cancel| {
                    crate::video_cd::extract(track, source.as_deref(), cancel)
                }) {
                    Ok(job) => {
                        self.midi.replace(Some(PendingMidi { hook, job }));
                    }
                    Err(error) => {
                        self.fail_source(error);
                        self.continue_hook(hook);
                    }
                }
                return;
            }
            if let Err(error) = self.prepare_device(device) {
                self.fail_source(error);
            }
            self.continue_hook(hook);
            return;
        }
        if let Some(address) = path.strip_prefix("mms://")
            && !self.protocol_available("mms")
        {
            let _ = self.set("stream-open-filename", &format!("mmsh://{address}"));
        }
        if let Some(scheme @ ("smb" | "nfs" | "sftp")) = crate::library::stream_scheme(path) {
            let result = crate::library::normalize_stream(path)
                .ok_or_else(|| "Invalid network share URL.".to_owned())
                .and_then(|url| self.share_source(scheme, &url))
                .and_then(|source| self.set("stream-open-filename", &source));
            match result {
                Ok(()) if scheme == "sftp" => {
                    self.source_error.replace(Some(
                        "Couldn’t open SFTP. Check the file path, SSH keys and known_hosts entry."
                            .to_owned(),
                    ));
                }
                Err(error) => self.fail_source(error),
                _ => {}
            }
            self.continue_hook(hook);
            return;
        }
        if let Some(audio) = crate::midi::local_path(path)
            .or_else(|| crate::tracker::local_path(path))
            .or_else(|| crate::sid::local_path(path))
        {
            match crate::midi::Job::start(audio.to_owned()) {
                Ok(job) => {
                    self.midi.replace(Some(PendingMidi { hook, job }));
                }
                Err(error) => {
                    self.fail_source(error);
                    self.continue_hook(hook);
                }
            }
            return;
        }
        if (Path::new(path).is_absolute() || !path.contains("://"))
            && Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sdp"))
        {
            // Session descriptions may describe RTP channels. Keep this
            // file-local and permit only the transports they actually need.
            let _ = self.set(
                "file-local-options/demuxer-lavf-o",
                "protocol_whitelist=udp,rtp",
            );
        }
        if !self.prepare_image_source(path, hook) {
            self.continue_hook(hook);
        }
    }

    pub fn raw_mode(&self) -> Option<&'static str> {
        self.raw_mode.get()
    }

    pub fn stage_motion(&self, clip: crate::motion_photo::Clip) -> String {
        self.stream_slot.stage_motion(clip)
    }

    pub fn clear_motion(&self) {
        self.stream_slot.clear_motion();
    }

    fn image_decode_error(&self, error: String, raw: bool) {
        if raw {
            // A RAW file may look like an ordinary TIFF to libavformat.
            let _ = self.set("stream-open-filename", "coffee-ram://unreadable-raw");
        }
        self.source_error.replace(Some(error));
    }

    fn cancel_photo_decode(&self) {
        if let Some((hook, _, job)) = self.photo_decode.take() {
            self.cancelled_source.set(true);
            drop(job);
            let _ = self.set("stream-open-filename", "coffee-ram://cancelled-photo");
            self.continue_hook(hook);
        }
    }

    fn poll_photo_decode(&self) {
        let result = self
            .photo_decode
            .borrow()
            .as_ref()
            .and_then(|(_, _, job)| job.take_result());
        if let Some(result) = result
            && let Some((hook, raw, _)) = self.photo_decode.take()
        {
            let result = result.and_then(|out| {
                if let Some(file) = out.file {
                    self.use_prepared_image(file)?;
                }
                self.raw_mode.set(out.raw_mode);
                Ok(())
            });
            if let Err(error) = result {
                self.image_decode_error(error, raw);
            }
            self.continue_hook(hook);
        }
    }

    fn use_prepared_image(&self, file: tempfile::NamedTempFile) -> Result<(), String> {
        self.set("stream-open-filename", &file.path().to_string_lossy())?;
        if file.path().extension().is_some_and(|ext| ext == "apng") {
            let _ = self.set("file-local-options/demuxer-lavf-o", "ignore_loop=0");
        }
        self.prepared_source.replace(Some(file));
        Ok(())
    }

    // True when a background decoder has taken responsibility for this hook.
    fn prepare_image_source(&self, path: &str, hook: u64) -> bool {
        if crate::state::image_path(path) && self.photo_zoom.get() != crate::state::PhotoZoom::Fit {
            let _ = self.apply_photo_zoom();
        }
        let path = Path::new(path);
        if let Some(asset) = self.cache.as_ref().and_then(|cache| cache.get(path)) {
            let prepared_animation = asset.prepared_animation;
            let uri = self.stream_slot.stage(asset);
            if self.set("stream-open-filename", &uri).is_ok() {
                let _ = self.set("file-local-options/cache", "no");
                if prepared_animation {
                    let _ = self.set("file-local-options/demuxer-lavf-o", "ignore_loop=0");
                }
                return false;
            }
        }
        let raw = crate::raw_source::local(path);
        if raw || crate::extended_photo::local(path) {
            return match crate::image_source::Job::start(path.to_owned(), raw, self.preview_raw) {
                Ok(job) => {
                    self.photo_decode.replace(Some((hook, raw, job)));
                    true
                }
                Err(error) => {
                    self.image_decode_error(error, raw);
                    false
                }
            };
        }
        let media = crate::image_source::prepare_local(path);
        match media {
            Ok(Some(preview)) => {
                let _ = self.use_prepared_image(preview);
            }
            Ok(None) => {}
            Err(error) if crate::image_source::is_local_svg(path) => {
                // A failed SVG preview should not fall through to an
                // optional decoder with different resource rules.
                let _ = self.set("stream-open-filename", "coffee-ram://unreadable-svg");
                self.source_error.replace(Some(error));
            }
            Err(error) => eprintln!("{error}"),
        }
        false
    }
}

unsafe fn copy_snapshot(node: &Node, max_pixels: usize) -> Option<Snapshot> {
    if node.format != 8 {
        return None;
    }
    // The result and all of its children belong to libmpv until the caller
    // frees the node. Copy only validated rows using the reported stride.
    unsafe {
        let list = node.data.list.as_ref()?;
        if !(1..=16).contains(&list.num) || list.keys.is_null() || list.values.is_null() {
            return None;
        }
        let mut width = 0;
        let mut height = 0;
        let mut stride = 0;
        let mut data = None;
        for index in 0..list.num as usize {
            let key = CStr::from_ptr(*list.keys.add(index)).to_bytes();
            let value = &*list.values.add(index);
            match (key, value.format) {
                (b"w", 4) => width = usize::try_from(value.data.int64).ok()?,
                (b"h", 4) => height = usize::try_from(value.data.int64).ok()?,
                (b"stride", 4) => stride = usize::try_from(value.data.int64).ok()?,
                (b"data", 9) => data = value.data.bytes.as_ref(),
                _ => {}
            }
        }
        let data = data?;
        let row = width.checked_mul(4)?;
        let length = row.checked_mul(height)?;
        let required = stride
            .checked_mul(height.checked_sub(1)?)?
            .checked_add(row)?;
        if length == 0
            || length / 4 > max_pixels
            || stride < row
            || required > data.size
            || data.data.is_null()
        {
            return None;
        }
        let src = slice::from_raw_parts(data.data, required);
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(length).ok()?;
        if stride == row {
            pixels.extend_from_slice(src);
        } else {
            for y in 0..height {
                pixels.extend_from_slice(&src[y * stride..y * stride + row]);
            }
        }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Some(Snapshot {
            width,
            height,
            pixels,
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.cancel_midi();
        self.cancel_photo_decode();
        unsafe { (self.api.destroy)(self.handle) };
    }
}
