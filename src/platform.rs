use std::{
    env,
    ffi::{OsStr, OsString},
    process::Command,
};

const VIDEO_EXTENSIONS: &str = "mp4 m4v mkv webm mov qt avi mpeg mpg m1v m2v m2t m2ts mts ts ogv wmv asf flv f4v vob evo 3gp 3g2 mxf dv rm rmvb rv nut sdp h264 264 h265 265 hevc h266 vvc obu ivf y4m apv mj2 mjp2 drc gxf lxf viv nsv fli flc amv mtv roq bik smk mve pss thp usm sfd film vqa r3d";
const AUDIO_EXTENSIONS: &str = "mp3 mp2 mp1 flac wav wave bwf w64 m4a m4b opus aac ogg oga wma aiff aif aifc alac ac3 eac3 ec3 dts dtshd thd mlp ape mka weba adts latm wv tta caf au snd amr awb gsm ra oma aa3 at3 ircam sph voc shn cue mid midi rmi mus sid dsf dff spx mpc mpp mp+ tak mod xm s3m it mtm stm 669 far med mmd okt ult amf dsm dbm dmf gdm j2b psm pt36 ptm imf mo3 umx brstm bcstm bfstm vag fsb xma wem";

fn media_extensions() -> impl Iterator<Item = &'static str> {
    [
        VIDEO_EXTENSIONS,
        AUDIO_EXTENSIONS,
        crate::state::PHOTO_EXTENSIONS,
        crate::state::RAW_EXTENSIONS,
    ]
    .into_iter()
    .flat_map(str::split_whitespace)
}

#[cfg(test)]
#[test]
fn picker_includes_new_photo_video_and_audio_extensions() {
    let (_, extensions) = picker_filter(crate::Picker::Files);
    for extension in [
        "arw", "dng", "cr2", "cr3", "nef", "raf", "rw2", "orf", "pef", "jxl", "jxr", "hdp", "wdp",
        "h264", "h266", "vvc", "ivf", "y4m", "asf", "apv", "jls", "dpx", "fits", "svgz", "ora",
        "crw", "nrw", "3fr", "iiq", "obu", "mj2", "bik", "r3d",
    ] {
        assert!(extensions.contains(&extension), "{extension}");
    }
    let (_, audio) = picker_filter(crate::Picker::SlideshowMusic);
    for extension in [
        "dsf", "dff", "spx", "mpc", "tak", "mod", "xm", "s3m", "it", "rmi", "w64", "thd", "shn",
        "weba", "med", "mo3",
    ] {
        assert!(
            extensions.contains(&extension) && audio.contains(&extension),
            "{extension}"
        );
    }
    assert!(crate::state::image_path("/local/Portrait.DNG"));
    assert!(!crate::state::image_path(
        "https://example.test/Portrait.DNG"
    ));
    assert!(!crate::state::image_path("/local/video.vvc"));
}

fn picker_filter(picker: crate::Picker) -> (&'static str, Vec<&'static str>) {
    use crate::Picker::*;
    match picker {
        Files | Add | Locate => ("Media files", media_extensions().collect()),
        Gallery => ("Folders", Vec::new()),
        SlideshowMusic => ("Audio files", AUDIO_EXTENSIONS.split_whitespace().collect()),
        Subtitles => (
            "Subtitle files",
            vec![
                "srt", "vtt", "ass", "ssa", "sub", "idx", "smi", "sami", "sup", "scc", "ttml",
                "dfxp", "stl", "usf", "kate", "ogg", "ogx", "ogv",
            ],
        ),
        Save => ("Coffee playlists", vec!["json"]),
        SaveVideo => ("Video file", vec!["mp4", "mov", "mkv"]),
        Load => (
            "Playlists",
            vec![
                "json", "m3u", "m3u8", "xspf", "pls", "asx", "wpl", "smil", "ram", "b4s", "qtl",
                "xml",
            ],
        ),
    }
}

fn save_picker(
    picker: crate::Picker,
    name: Option<&str>,
) -> Option<(&'static str, &str, &'static str)> {
    match picker {
        crate::Picker::Save => Some((
            "Save playlist · Coffee",
            "Playlist.coffee.json",
            "*.coffee.json|Coffee playlists",
        )),
        crate::Picker::SaveVideo => Some((
            "Save a cropped video copy · Coffee",
            name.unwrap_or("Video-cropped.mp4"),
            "*.mp4 *.mov *.mkv|Video file",
        )),
        _ => None,
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn pick(
    picker: crate::Picker,
    recent: &std::path::Path,
    name: Option<&str>,
) -> Result<Vec<String>, String> {
    use crate::Picker::*;
    let (label, extensions) = picker_filter(picker);
    let base = rfd::FileDialog::new()
        .set_title(match picker {
            Locate => "Locate media · Coffee",
            Gallery => "Open Folder as Gallery · Coffee",
            _ => "Coffee",
        })
        .set_directory(recent);
    let base = if extensions.is_empty() {
        base
    } else {
        base.add_filter(label, &extensions)
    };
    let paths = match picker {
        Gallery => base.pick_folder().map(|path| vec![path]),
        Files | Add => base.add_filter("All files", &["*"]).pick_files(),
        Save | SaveVideo => {
            let (title, filename, _) = save_picker(picker, name).unwrap();
            base.set_title(title)
                .set_file_name(filename)
                .save_file()
                .map(|path| vec![path])
        }
        Locate | SlideshowMusic => base
            .add_filter("All files", &["*"])
            .pick_file()
            .map(|path| vec![path]),
        Subtitles | Load => base.pick_file().map(|path| vec![path]),
    };
    Ok(paths
        .unwrap_or_default()
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect())
}

#[cfg(target_os = "linux")]
pub fn pick(
    picker: crate::Picker,
    recent: &std::path::Path,
    name: Option<&str>,
) -> Result<Vec<String>, String> {
    let kde = env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("kde"))
    });
    if kde && let Ok(paths) = kdialog_pick(picker, recent, name) {
        return Ok(paths);
    }
    portal_pick(picker, recent, name).or_else(|portal_error| {
        if kde {
            Err(portal_error)
        } else {
            kdialog_pick(picker, recent, name).map_err(|_| portal_error)
        }
    })
}

#[cfg(target_os = "linux")]
fn portal_pick(
    picker: crate::Picker,
    recent: &std::path::Path,
    name: Option<&str>,
) -> Result<Vec<String>, String> {
    use crate::Picker::*;
    use ashpd::{
        Error,
        desktop::{
            ResponseError,
            file_chooser::{FileFilter, OpenFileRequest, SaveFileRequest},
        },
    };
    let (label, extensions) = picker_filter(picker);
    let filter = extensions
        .iter()
        .fold(FileFilter::new(label), |filter, ext| {
            filter.glob(&format!("*.{ext}"))
        });
    let recent = recent.is_dir().then_some(recent);
    let choices = pollster::block_on(async {
        if let Some((title, filename, _)) = save_picker(picker, name) {
            SaveFileRequest::default()
                .title(title)
                .current_name(filename)
                .filter(filter)
                .current_folder::<&std::path::Path>(recent)?
                .send()
                .await?
                .response()
        } else if picker == Gallery {
            OpenFileRequest::default()
                .title("Open Folder as Gallery · Coffee")
                .directory(true)
                .current_folder::<&std::path::Path>(recent)?
                .send()
                .await?
                .response()
        } else {
            OpenFileRequest::default()
                .title(if picker == Locate {
                    "Locate media · Coffee"
                } else {
                    "Open · Coffee"
                })
                .multiple(matches!(picker, Files | Add))
                .filters([filter, FileFilter::new("All files").glob("*")])
                .current_folder::<&std::path::Path>(recent)?
                .send()
                .await?
                .response()
        }
    });
    match choices {
        Ok(choices) => Ok(choices
            .uris()
            .iter()
            .filter_map(|uri| uri.to_file_path().ok())
            .map(|path| path.to_string_lossy().into_owned())
            .collect()),
        Err(Error::Response(ResponseError::Cancelled)) => Ok(Vec::new()),
        Err(error) => {
            eprintln!("Coffee file picker: {error}");
            Err(
                "No file chooser. Install your desktop’s xdg-desktop-portal backend or KDialog."
                    .into(),
            )
        }
    }
}

#[cfg(target_os = "linux")]
fn kdialog_pick(
    picker: crate::Picker,
    recent: &std::path::Path,
    name: Option<&str>,
) -> Result<Vec<String>, String> {
    use crate::Picker::*;
    let (label, extensions) = picker_filter(picker);
    let patterns = extensions
        .iter()
        .map(|ext| format!("*.{ext}"))
        .collect::<Vec<_>>()
        .join(" ");
    let multi = matches!(picker, Files | Add);
    let mut dialog = crate::dialog();
    if multi {
        dialog.args(["--multiple", "--separate-output"]);
    }
    if picker == Gallery {
        dialog
            .args([
                "--title",
                "Open Folder as Gallery · Coffee",
                "--getexistingdirectory",
            ])
            .arg(recent);
    } else if let Some((title, filename, filter)) = save_picker(picker, name) {
        dialog
            .args(["--title", title])
            .arg("--getsavefilename")
            .arg(recent.join(filename))
            .arg(filter);
    } else {
        dialog
            .arg("--getopenfilename")
            .arg(recent)
            .arg(format!("{patterns}|{label}\n*|All files"));
    }
    let output = dialog.output().map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => {
            let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
            let text = text.strip_suffix('\n').unwrap_or(&text);
            Ok(if multi {
                text.lines().map(str::to_owned).collect()
            } else if text.is_empty() {
                Vec::new()
            } else {
                vec![text.to_owned()]
            })
        }
        Some(1) => Ok(Vec::new()),
        _ => Err("KDialog could not open the file chooser.".into()),
    }
}

pub fn open_photo_with(path: &std::path::Path) -> Result<(), String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("Open With needs a local photo file.".into());
    }
    choose_photo_app(path)
}

#[cfg(target_os = "linux")]
fn choose_photo_app(path: &std::path::Path) -> Result<(), String> {
    use ashpd::{
        Error,
        desktop::{ResponseError, open_uri::OpenFileRequest},
    };
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};

    let open = |write| {
        OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    };
    let (file, writeable) = open(true)
        .map(|file| (file, true))
        .or_else(|_| open(false).map(|file| (file, false)))
        .map_err(|error| format!("Couldn’t open the photo: {error}"))?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err("Open With needs a regular file.".into());
    }
    let chooser = pollster::block_on(async {
        OpenFileRequest::default()
            .ask(true)
            .writeable(writeable)
            .send_file(&file)
            .await?
            .response()
    });
    match chooser {
        Ok(()) | Err(Error::Response(ResponseError::Cancelled)) => Ok(()),
        Err(error) => Err(format!("Couldn’t open the system app chooser: {error}")),
    }
}

#[cfg(target_os = "macos")]
fn choose_photo_app(path: &std::path::Path) -> Result<(), String> {
    let Some(app) = rfd::FileDialog::new()
        .set_title("Choose an app to open this photo")
        .set_directory("/Applications")
        .add_filter("Applications", &["app"])
        .pick_file()
    else {
        return Ok(());
    };
    let status = Command::new("/usr/bin/open")
        .arg("-a")
        .arg(app)
        .arg(path)
        .status()
        .map_err(|error| format!("Couldn’t open the photo: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("The selected app couldn’t open the photo.".into())
    }
}

#[cfg(windows)]
fn choose_photo_app(path: &std::path::Path) -> Result<(), String> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

    #[repr(C)]
    struct OpenAsInfo {
        file: *const u16,
        class: *const u16,
        flags: u32,
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHOpenWithDialog(parent: *mut c_void, info: *const OpenAsInfo) -> i32;
    }
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // OAIF_EXEC opens the file without asking to change its default app.
    let result = unsafe {
        SHOpenWithDialog(
            ptr::null_mut(),
            &OpenAsInfo {
                file: name.as_ptr(),
                class: ptr::null(),
                flags: 0x4,
            },
        )
    };
    if result >= 0 || matches!(result as u32, 0x800704c7 | 0x80004004) {
        Ok(())
    } else {
        Err(format!(
            "Couldn’t open the system app chooser (0x{:08x}).",
            result as u32
        ))
    }
}

pub fn libmpv_paths() -> Vec<OsString> {
    if let Some(path) = env::var_os("COFFEE_LIBMPV").or_else(|| env::var_os("KAHVE_LIBMPV")) {
        return vec![path];
    }
    #[cfg(target_os = "macos")]
    {
        let app = env::current_exe().ok().and_then(|path| {
            Some(
                path.parent()?
                    .parent()?
                    .join("Frameworks/libmpv.2.dylib")
                    .into_os_string(),
            )
        });
        app.into_iter()
            .chain([
                "/opt/homebrew/opt/mpv/lib/libmpv.2.dylib".into(),
                "/usr/local/opt/mpv/lib/libmpv.2.dylib".into(),
                "libmpv.2.dylib".into(),
            ])
            .collect()
    }
    #[cfg(windows)]
    {
        windows_provider_paths("libmpv-2.dll")
    }
    #[cfg(target_os = "linux")]
    {
        vec!["libmpv.so.2".into()]
    }
}

pub fn libheif_paths() -> Vec<OsString> {
    #[cfg(target_os = "linux")]
    return vec!["libheif.so.1".into()];
    #[cfg(target_os = "macos")]
    return vec![
        "/opt/homebrew/opt/libheif/lib/libheif.1.dylib".into(),
        "/usr/local/opt/libheif/lib/libheif.1.dylib".into(),
        "libheif.1.dylib".into(),
    ];
    #[cfg(windows)]
    return windows_provider_paths("libheif.dll");
}

pub fn libraw_paths() -> Vec<OsString> {
    #[cfg(target_os = "linux")]
    return ["libraw_r.so.25", "libraw_r.so.23", "libraw_r.so.24"]
        .map(OsString::from)
        .to_vec();
    #[cfg(target_os = "macos")]
    return ["/opt/homebrew", "/usr/local"]
        .map(|prefix| format!("{prefix}/opt/libraw/lib/libraw_r.dylib").into())
        .to_vec();
    #[cfg(windows)]
    return ["libraw_r-25.dll", "libraw_r-24.dll", "libraw_r-23.dll"]
        .into_iter()
        .flat_map(windows_provider_paths)
        .collect();
}

#[cfg(windows)]
fn windows_provider_paths(name: &str) -> Vec<OsString> {
    let root = env::var_os("MSYS2_ROOT").unwrap_or_else(|| r"C:\msys64".into());
    let sys = std::path::PathBuf::from(root)
        .join(r"ucrt64\bin")
        .join(name);
    env::current_exe()
        .ok()
        .and_then(|path| Some(path.parent()?.join(name).into_os_string()))
        .into_iter()
        .chain([sys.into_os_string()])
        .collect()
}

#[cfg(windows)]
pub fn dark_windows_frame(id: i64) {
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut std::ffi::c_void,
            attribute: u32,
            data: *const std::ffi::c_void,
            bytes: u32,
        ) -> i32;
    }
    let enabled = 1i32;
    // libmpv reports the HWND for the window it owns. Windows 11 and recent
    // Windows 10 builds accept DWMWA_USE_IMMERSIVE_DARK_MODE (20).
    unsafe {
        DwmSetWindowAttribute(
            id as usize as *mut _,
            20,
            std::ptr::from_ref(&enabled).cast(),
            4,
        );
    }
}

#[cfg(windows)]
pub fn set_windows_icon(id: i64) {
    use std::{ffi::c_void, ptr};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn LoadIconW(module: *mut c_void, name: *const u16) -> *mut c_void;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    // libmpv owns the window class, so set its two icons from Coffee.exe.
    // LoadIconW returns a shared handle that remains valid for the process.
    const WM_SETICON: u32 = 0x0080;
    unsafe {
        let module = GetModuleHandleW(ptr::null());
        let icon = LoadIconW(module, ptr::without_provenance(1));
        if !icon.is_null() {
            let window = id as usize as *mut c_void;
            SendMessageW(window, WM_SETICON, 0, icon as isize);
            SendMessageW(window, WM_SETICON, 1, icon as isize);
        }
    }
}

pub fn open_target(target: &OsStr) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let mut cmd = Command::new("xdg-open");
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(windows)]
    let mut cmd = if crate::state::is_stream(&target.to_string_lossy()) {
        let mut cmd = Command::new("rundll32.exe");
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    } else {
        Command::new("explorer.exe")
    };
    let mut child = cmd.arg(target).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn error_dialog(message: &str) {
    #[cfg(target_os = "linux")]
    if env::var_os("DISPLAY").is_some() || env::var_os("WAYLAND_DISPLAY").is_some() {
        if crate::dialog().args(["--error", message]).status().is_err() {
            let _ = Command::new("zenity")
                .args(["--error", "--title=Coffee"])
                .arg("--text")
                .arg(message)
                .status();
        }
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        rfd::MessageDialog::new()
            .set_title("Coffee")
            .set_description(message)
            .show();
    }
}

const DEFAULT_WINDOW_SIZE: (i32, i32) = (1050, 630);
#[cfg(target_os = "macos")]
static MAC_WINDOW_SIZE: std::sync::OnceLock<(i32, i32)> = std::sync::OnceLock::new();

pub fn initial_window_geometry() -> String {
    #[cfg(target_os = "macos")]
    let (w, h) = MAC_WINDOW_SIZE
        .get()
        .copied()
        .unwrap_or(DEFAULT_WINDOW_SIZE);
    #[cfg(not(target_os = "macos"))]
    let (w, h) = DEFAULT_WINDOW_SIZE;
    format!("{w}x{h}")
}

#[cfg(any(target_os = "macos", test))]
fn mac_window_size((visible_w, visible_h): (f64, f64), backing_scale: f64) -> (i32, i32) {
    let (w, h) = DEFAULT_WINDOW_SIZE;
    let fit = (visible_w * 0.9 / f64::from(w))
        .min(visible_h * 0.9 / f64::from(h))
        .clamp(0.01, 1.0);
    let to_pixels = |points| (f64::from(points) * fit * backing_scale).round() as i32;
    (to_pixels(w), to_pixels(h))
}

// Cocoa's hardware codes are layout-independent only for navigation keys.
// Use the event's actual character for printable keys, including non-ASCII text.
#[cfg(any(target_os = "macos", test))]
fn mac_key_name(
    code: u16,
    chars: &str,
    shift: bool,
    control: bool,
    command: bool,
) -> Option<String> {
    let special = match code {
        36 => "ENTER",
        48 => "TAB",
        51 => "BS",
        53 => "ESC",
        76 => "KP_ENTER",
        115 => "HOME",
        117 => "DEL",
        119 => "END",
        123 => "LEFT",
        124 => "RIGHT",
        125 => "DOWN",
        126 => "UP",
        _ => "",
    };
    if control || command {
        // Leave other system and menu shortcuts to Cocoa.
        if shift
            || control && command
            || !matches!(
                (control, chars),
                (_, "a" | "c" | "o" | "v" | "z") | (false, "q")
            )
        {
            return None;
        }
        let modifier = if command { "Meta" } else { "Ctrl" };
        return Some(format!("{modifier}+{chars}"));
    }
    if !special.is_empty() {
        return Some(if shift {
            format!("Shift+{special}")
        } else {
            special.into()
        });
    }
    let mut text = chars.chars();
    let ch = text.next()?;
    if text.next().is_some() || ch.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&ch) {
        return None;
    }
    Some(if ch == ' ' {
        "SPACE".into()
    } else {
        ch.to_string()
    })
}

#[cfg(target_os = "macos")]
mod cocoa_launch {
    use objc2::{
        DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    };
    use objc2_app_kit::{
        NSApplication, NSApplicationDelegate, NSApplicationTerminateReply, NSModalPanelRunLoopMode,
    };
    use objc2_foundation::{
        NSArray, NSNotification, NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes,
        NSTimer, NSURL,
    };
    use std::{
        cell::RefCell,
        ptr::NonNull,
        sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
            mpsc::Sender,
        },
    };

    type Start = Box<dyn FnOnce(Vec<String>) + Send>;
    const RUNNING: u8 = 0;
    const STOPPING: u8 = 1;
    const STOPPED: u8 = 2;

    pub(super) struct State {
        start: Option<Start>,
        startup_files: Vec<String>,
        input: Sender<crate::Input>,
        shutdown: Arc<AtomicU8>,
    }

    define_class!(
        // NSObject has no subclassing requirements. Finder sends these
        // callbacks on the AppKit thread.
        #[unsafe(super = NSObject)]
        #[thread_kind = MainThreadOnly]
        #[ivars = RefCell<State>]
        pub(super) struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl NSApplicationDelegate for Delegate {
            #[unsafe(method(applicationShouldTerminate:))]
            fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
                let state = self.ivars().borrow();
                // A Dock or application-menu Quit must flush the current
                // position before AppKit tears down the event loop.
                if state.start.is_some() {
                    return NSApplicationTerminateReply::TerminateNow;
                }
                match state.shutdown.compare_exchange(
                    RUNNING, STOPPING, Ordering::AcqRel, Ordering::Acquire,
                ) {
                    Ok(_) => {}
                    Err(STOPPING) => return NSApplicationTerminateReply::TerminateLater,
                    Err(_) => return NSApplicationTerminateReply::TerminateNow,
                }
                if state.input.send(crate::Input::Quit).is_err() {
                    return NSApplicationTerminateReply::TerminateNow;
                }
                // AppKit waits in NSModalPanelRunLoopMode after TerminateLater.
                let shutdown = state.shutdown.clone();
                let reply = block2::RcBlock::new(move |timer: NonNull<NSTimer>| {
                    if shutdown.load(Ordering::Acquire) == STOPPED {
                        unsafe { timer.as_ref() }.invalidate();
                        let marker = MainThreadMarker::new().expect("AppKit run loop");
                        NSApplication::sharedApplication(marker).replyToApplicationShouldTerminate(true);
                    }
                });
                unsafe {
                    let timer = NSTimer::timerWithTimeInterval_repeats_block(0.025, true, &reply);
                    let run_loop = NSRunLoop::mainRunLoop();
                    run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
                    run_loop.addTimer_forMode(&timer, NSModalPanelRunLoopMode);
                }
                NSApplicationTerminateReply::TerminateLater
            }

            #[unsafe(method(application:openURLs:))]
            fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
                let files = (0..urls.count()).filter_map(|index| {
                    let url = urls.objectAtIndex(index);
                    if url.isFileURL() {
                        url.path()
                    } else {
                        url.absoluteString()
                    }
                    .map(|path| path.to_string())
                });
                let mut state = self.ivars().borrow_mut();
                if state.start.is_some() {
                    state.startup_files.extend(files);
                } else {
                    let _ = state.input.send(crate::Input::Launch(files.collect()));
                }
            }

            #[unsafe(method(applicationDidFinishLaunching:))]
            fn did_finish_launching(&self, _notification: &NSNotification) {
                let mut state = self.ivars().borrow_mut();
                if let Some(run) = state.start.take() {
                    let files = std::mem::take(&mut state.startup_files);
                    let shutdown = state.shutdown.clone();
                    std::thread::spawn(move || {
                        run(files);
                        if shutdown.swap(STOPPED, Ordering::AcqRel) == RUNNING {
                            std::process::exit(0);
                        }
                    });
                }
            }
        }
    );

    impl Delegate {
        pub(super) fn new(
            marker: MainThreadMarker,
            start: impl FnOnce(Vec<String>) + Send + 'static,
            input: Sender<crate::Input>,
        ) -> Retained<Self> {
            let delegate = Self::alloc(marker).set_ivars(RefCell::new(State {
                start: Some(Box::new(start)),
                startup_files: Vec::new(),
                input,
                shutdown: Arc::default(),
            }));
            unsafe { msg_send![super(delegate), init] }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn cocoa_loop(
    run: impl FnOnce(Vec<String>) + Send + 'static,
    input: std::sync::mpsc::Sender<crate::Input>,
) {
    use objc2::{MainThreadMarker, runtime::ProtocolObject};
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
        NSEvent, NSEventMask, NSEventModifierFlags as Modifiers, NSScreen,
    };
    use std::ptr::{self, NonNull};

    let marker = MainThreadMarker::new().expect("Cocoa must run on the main thread");
    let app = NSApplication::sharedApplication(marker);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // Keep Cocoa's native frame and the player UI in dark mode.
    let dark = unsafe { NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua) };
    app.setAppearance(dark.as_deref());
    if let Some(screen) = NSScreen::mainScreen(marker) {
        let visible = screen.visibleFrame().size;
        // mpv interprets absolute geometry sizes as backing pixels on Cocoa.
        let _ = MAC_WINDOW_SIZE.set(mac_window_size(
            (visible.width, visible.height),
            screen.backingScaleFactor(),
        ));
    }
    let delegate = cocoa_launch::Delegate::new(marker, run, input.clone());
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // mpv's executable forwards key events in its own NSApplication subclass.
    // libmpv uses our AppKit loop, so hand player keys to the Rust worker.
    let keyboard = block2::RcBlock::new(move |event: NonNull<NSEvent>| {
        let Some(marker) = MainThreadMarker::new() else {
            return event.as_ptr();
        };
        let app = NSApplication::sharedApplication(marker);
        let key_event = unsafe { event.as_ref() };
        if !app.isActive() || app.modalWindow().is_some() {
            return event.as_ptr();
        }
        let (Some(window), Some(key_window)) = (key_event.window(marker), app.keyWindow()) else {
            return event.as_ptr();
        };
        if !ptr::eq(&*window, &*key_window) || window.sheetParent().is_some() {
            return event.as_ptr();
        }
        let flags = key_event.modifierFlags();
        let control = flags.contains(Modifiers::Control);
        let command = flags.contains(Modifiers::Command);
        let chars = if command || control {
            key_event.charactersIgnoringModifiers()
        } else {
            key_event.characters()
        }
        .map(|text| text.to_string())
        .unwrap_or_default();
        let name = mac_key_name(
            key_event.keyCode(),
            &chars,
            flags.contains(Modifiers::Shift),
            control,
            command,
        );
        if let Some(name) = name
            && input
                .send(crate::Input::MacKey(name, key_event.isARepeat()))
                .is_ok()
        {
            return ptr::null_mut();
        }
        event.as_ptr()
    });
    // A local monitor runs on the AppKit thread and returns the original
    // borrowed event or nil; no event reference escapes the callback.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &keyboard)
    };
    app.run();
    app.setDelegate(None);
    if let Some(monitor) = monitor {
        unsafe { NSEvent::removeMonitor(&monitor) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_window_geometry_stays_the_same_size_in_points_and_fits_small_displays() {
        assert_eq!(mac_window_size((1440.0, 875.0), 1.0), (1050, 630));
        assert_eq!(mac_window_size((1440.0, 875.0), 2.0), (2100, 1260));
        assert_eq!(mac_window_size((900.0, 520.0), 2.0), (1560, 936));
    }

    #[test]
    fn cocoa_key_names_preserve_text_and_reserve_system_combinations() {
        let key = |code, text, shift, ctrl, cmd| mac_key_name(code, text, shift, ctrl, cmd);
        assert_eq!(key(49, " ", false, false, false).as_deref(), Some("SPACE"));
        assert_eq!(
            key(124, "\u{f703}", false, false, false).as_deref(),
            Some("RIGHT")
        );
        assert_eq!(
            key(76, "\n", false, false, false).as_deref(),
            Some("KP_ENTER")
        );
        assert_eq!(key(44, "?", true, false, false).as_deref(), Some("?"));
        assert_eq!(key(31, "ö", false, false, false).as_deref(), Some("ö"));
        assert_eq!(key(31, "o", false, false, true).as_deref(), Some("Meta+o"));
        assert_eq!(key(8, "c", false, false, true).as_deref(), Some("Meta+c"));
        assert_eq!(key(8, "c", false, true, false).as_deref(), Some("Ctrl+c"));
        assert_eq!(key(6, "z", false, false, true).as_deref(), Some("Meta+z"));
        assert_eq!(key(9, "v", false, true, false).as_deref(), Some("Ctrl+v"));
        assert_eq!(key(46, "m", false, false, true), None);
        assert_eq!(key(122, "\u{f704}", false, false, false), None);
    }
}

pub fn ensure_dark_frame() {
    #[cfg(target_os = "linux")]
    {
        if !env::var("XDG_CURRENT_DESKTOP").is_ok_and(|s| s.split(':').any(|part| part == "KDE"))
            || !std::path::Path::new("/usr/share/color-schemes/BreezeDark.colors").is_file()
        {
            return;
        }
        let read = |key: &str| {
            let result = Command::new("kreadconfig6")
                .args(["--file", "kwinrulesrc", "--group", "General", "--key", key])
                .output()
                .ok()?;
            result
                .status
                .success()
                .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
        };
        let Some(mut rules) = read("rules") else {
            return;
        };
        let group = "coffee-dark-frame";
        if rules.split(',').any(|id| id == group) {
            return;
        }
        // Preserve numbered rules from configurations predating the rules list.
        if rules.is_empty() {
            let count = read("count")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0)
                .min(10000);
            rules = (1..=count)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",");
        }
        let write = |group, key, value| {
            Command::new("kwriteconfig6")
                .args([
                    "--file",
                    "kwinrulesrc",
                    "--group",
                    group,
                    "--key",
                    key,
                    value,
                ])
                .status()
                .is_ok_and(|s| s.success())
        };
        for (key, value) in [
            ("Description", "Coffee dark window frame"),
            ("wmclass", "coffee"),
            ("wmclassmatch", "1"),
            ("decocolor", "BreezeDark"),
            ("decocolorrule", "2"),
        ] {
            if !write(group, key, value) {
                return;
            }
        }
        if !rules.is_empty() {
            rules.push(',');
        }
        rules.push_str(group);
        if write("General", "rules", &rules) {
            let _ = Command::new("qdbus6")
                .args(["org.kde.KWin", "/KWin", "org.kde.KWin.reconfigure"])
                .output();
        }
    }
}
