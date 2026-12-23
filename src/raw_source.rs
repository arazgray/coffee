//! Develop camera RAW stills with the system or packaged LibRaw.
use std::{
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    ptr, slice,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, Receiver},
    },
    thread,
};
use tempfile::NamedTempFile;

const INPUT_LIMIT: u64 = 512 * 1024 * 1024;
const PIXEL_LIMIT: usize = 100_000_000;
static DECODER: Mutex<()> = Mutex::new(());

pub fn extension(ext: &str) -> bool {
    crate::state::RAW_EXTENSIONS
        .split_whitespace()
        .any(|raw| raw.eq_ignore_ascii_case(ext))
}

pub fn local(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(extension)
}

pub struct Output {
    pub file: NamedTempFile,
    pub mode: &'static str,
}

pub struct Job {
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<Output, String>>,
}

impl Job {
    pub fn start(path: PathBuf) -> Result<Self, String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let (send, result) = mpsc::channel();
        thread::Builder::new()
            .name("coffee-raw".into())
            .spawn(move || {
                let _ = send.send(develop(&path, &stop));
            })
            .map_err(|e| format!("Could not start the RAW decoder: {e}"))?;
        Ok(Self { cancelled, result })
    }

    pub fn take_result(&self) -> Option<Result<Output, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("RAW decoder stopped unexpectedly.".into()))
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Relaxed);
    }
}

type Handle = *mut c_void;

#[repr(C)]
struct RawImage {
    kind: c_int,
    height: u16,
    width: u16,
    colors: u16,
    bits: u16,
    size: c_uint,
    data: [u8; 1],
}

struct Camera(Handle, unsafe extern "C" fn(Handle));
impl Drop for Camera {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) }
    }
}

struct Pixels(*mut RawImage, unsafe extern "C" fn(*mut RawImage));
impl Drop for Pixels {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) }
    }
}

unsafe extern "C" fn progress(data: Handle, _: c_int, _: c_int, _: c_int) -> c_int {
    // LibRaw calls this only while the context (and the borrowed flag) is alive.
    unsafe { i32::from((*data.cast::<AtomicBool>()).load(Relaxed)) }
}

fn develop(path: &Path, stop: &AtomicBool) -> Result<Output, String> {
    // A rapid album scan must not start multiple large demosaics at once.
    let _slot = DECODER.lock().map_err(|_| "RAW decoder unavailable.")?;
    let active = || {
        if stop.load(Relaxed) {
            Err("RAW decode cancelled.")
        } else {
            Ok(())
        }
    };
    active()?;
    let metadata = path.metadata().map_err(|e| format!("RAW: {e}"))?;
    if !metadata.is_file() || metadata.len() > INPUT_LIMIT {
        return Err("RAW: expected a local file no larger than 512 MiB.".into());
    }
    let lib = crate::platform::libraw_paths()
        .iter()
        .find_map(|path| crate::engine::load_provider(path).ok())
        .ok_or("Camera RAW needs LibRaw 0.21 or newer. Install LibRaw and reopen this photo.")?;
    macro_rules! ffi {
        ($name:literal, $signature:ty) => {
            *unsafe { lib.get::<$signature>(concat!("libraw_", $name, "\0").as_bytes()) }
                .map_err(|e| format!("LibRaw: {e}"))?
        };
    }
    let init = ffi!("init", unsafe extern "C" fn(c_uint) -> Handle);
    let close = ffi!("close", unsafe extern "C" fn(Handle));
    let describe = ffi!("strerror", unsafe extern "C" fn(c_int) -> *const c_char);
    let set_progress = ffi!(
        "set_progress_handler",
        unsafe extern "C" fn(
            Handle,
            unsafe extern "C" fn(Handle, c_int, c_int, c_int) -> c_int,
            Handle,
        )
    );
    let width = ffi!("get_raw_width", unsafe extern "C" fn(Handle) -> c_int);
    let height = ffi!("get_raw_height", unsafe extern "C" fn(Handle) -> c_int);
    let unpack = ffi!("unpack", unsafe extern "C" fn(Handle) -> c_int);
    let process = ffi!("dcraw_process", unsafe extern "C" fn(Handle) -> c_int);
    let thumbnail = ffi!("unpack_thumb", unsafe extern "C" fn(Handle) -> c_int);
    let full = ffi!(
        "dcraw_make_mem_image",
        unsafe extern "C" fn(Handle, *mut c_int) -> *mut RawImage
    );
    let preview = ffi!(
        "dcraw_make_mem_thumb",
        unsafe extern "C" fn(Handle, *mut c_int) -> *mut RawImage
    );
    let free = ffi!("dcraw_clear_mem", unsafe extern "C" fn(*mut RawImage));
    let set_color = ffi!("set_output_color", unsafe extern "C" fn(Handle, c_int));
    let set_gamma = ffi!("set_gamma", unsafe extern "C" fn(Handle, c_int, f32));
    let camera_mul = ffi!("get_cam_mul", unsafe extern "C" fn(Handle, c_int) -> f32);
    let set_mul = ffi!("set_user_mul", unsafe extern "C" fn(Handle, c_int, f32));

    let check = |code| {
        if code == 0 {
            Ok(())
        } else {
            let message = unsafe { CStr::from_ptr(describe(code)) }.to_string_lossy();
            Err(format!("RAW: {message}"))
        }
    };
    let handle = unsafe { init(0) };
    if handle.is_null() {
        return Err("LibRaw could not allocate a decoder.".into());
    }
    let _camera = Camera(handle, close);
    unsafe { set_progress(handle, progress, ptr::from_ref(stop).cast_mut().cast()) };
    #[cfg(unix)]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let filename =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| "Invalid RAW path.")?;
        let open = ffi!(
            "open_file",
            unsafe extern "C" fn(Handle, *const c_char) -> c_int
        );
        check(unsafe { open(handle, filename.as_ptr()) })?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let filename: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let open = ffi!(
            "open_wfile",
            unsafe extern "C" fn(Handle, *const u16) -> c_int
        );
        check(unsafe { open(handle, filename.as_ptr()) })?;
    }

    let limits = |w: c_int, h: c_int| {
        w > 0 && h > 0 && (w as usize).saturating_mul(h as usize) <= PIXEL_LIMIT
    };
    let decoded = (|| {
        if !limits(unsafe { width(handle) }, unsafe { height(handle) }) {
            return Err("RAW sensor exceeds the 100-megapixel decode limit.".into());
        }
        active()?;
        unsafe {
            set_color(handle, 1); // sRGB
            set_gamma(handle, 0, 1.0 / 2.4);
            set_gamma(handle, 1, 12.92);
            let wb = [0, 1, 2, 3].map(|i| camera_mul(handle, i));
            if wb[..3].iter().all(|v| v.is_finite() && *v > 0.0) {
                for (i, value) in wb.into_iter().enumerate() {
                    set_mul(handle, i as c_int, value);
                }
            }
        }
        check(unsafe { unpack(handle) })?;
        active()?;
        check(unsafe { process(handle) })?;
        active()?;
        write_image(full, handle, free, stop)
    })();

    let (file, mode) = match decoded {
        Ok(file) => (file, "Full sensor decode"),
        Err(full_error) => {
            active()?;
            let file = check(unsafe { thumbnail(handle) })
                .and_then(|()| write_image(preview, handle, free, stop))
                .map_err(|_| full_error)?;
            (file, "Embedded preview (full RAW unavailable)")
        }
    };
    Ok(Output { file, mode })
}

fn write_image(
    make: unsafe extern "C" fn(Handle, *mut c_int) -> *mut RawImage,
    handle: Handle,
    free: unsafe extern "C" fn(*mut RawImage),
    stop: &AtomicBool,
) -> Result<NamedTempFile, String> {
    let mut error = 0;
    let image = unsafe { make(handle, &mut error) };
    if image.is_null() {
        return Err(format!("LibRaw could not return pixels ({error})."));
    }
    let _pixels = Pixels(image, free);
    // Read the fixed header; the pixel data is a trailing C array.
    let header = unsafe { &*image };
    let (w, h) = (u32::from(header.width), u32::from(header.height));
    let size = header.size as usize;
    if size == 0 || size > PIXEL_LIMIT * 3 || (w as usize) * (h as usize) > PIXEL_LIMIT {
        return Err("LibRaw returned an invalid image size.".into());
    }
    let bytes = unsafe { slice::from_raw_parts(ptr::addr_of!((*image).data).cast::<u8>(), size) };
    let reason = |err: &dyn std::fmt::Display| format!("RAW preview: {err}");
    let mut file = tempfile::Builder::new()
        .prefix("coffee-")
        .suffix(if header.kind == 1 { ".jpg" } else { ".png" })
        .tempfile()
        .map_err(|e| reason(&e))?;
    if header.kind == 1 {
        if !bytes.starts_with(b"\xff\xd8") {
            return Err("LibRaw returned an invalid embedded JPEG.".into());
        }
        file.write_all(bytes).map_err(|e| reason(&e))?;
    } else {
        let row = w as usize * 3;
        if header.kind != 2
            || header.colors != 3
            || header.bits != 8
            || w == 0
            || h == 0
            || size != row * h as usize
        {
            return Err("LibRaw returned an unsupported pixel layout.".into());
        }
        let mut encoder = png::Encoder::new(BufWriter::new(file.as_file()), w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        encoder.set_compression(png::Compression::Fast);
        let mut png = encoder.write_header().map_err(|e| reason(&e))?;
        let mut stream = png.stream_writer().map_err(|e| reason(&e))?;
        for line in bytes.chunks_exact(row) {
            if stop.load(Relaxed) {
                return Err("RAW decode cancelled.".into());
            }
            stream.write_all(line).map_err(|e| reason(&e))?;
        }
        stream.finish().map_err(|e| reason(&e))?;
        png.finish().map_err(|e| reason(&e))?;
    }
    Ok(file)
}
