//! Bounded background read-ahead. libmpv keeps its native decoder and video
//! surface, but reads cached files through a seekable client stream.
use std::{
    collections::{HashMap, HashSet},
    ffi::{CStr, c_char, c_int, c_void},
    fs::{self, File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    ptr,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::SystemTime,
};

const BUDGET: usize = 256 * 1024 * 1024;
const FILE_LIMIT: usize = 128 * 1024 * 1024;
const STARTUP_MIN: u64 = 8 * 1024 * 1024;
const READ_CHUNK: u64 = 1024 * 1024;

pub struct Asset {
    bytes: Vec<u8>,
    stamp: (u64, Option<SystemTime>),
    extension: String,
    pub prepared_animation: bool,
}

impl Asset {
    fn read(
        path: &Path,
        limit: usize,
        minimum: u64,
        mut keep_reading: impl FnMut() -> bool,
    ) -> Option<Self> {
        if crate::raw_source::local(path) {
            // Develop on demand; don't demosaic a whole RAW album speculatively.
            return None;
        }
        let stamp = stamp(&path.metadata().ok()?)?;
        if !(minimum..=limit as u64).contains(&stamp.0) {
            return None;
        }
        let preview = crate::image_source::prepare_local(path).ok()?;
        let source = preview.as_ref().map_or(path, |preview| preview.path());
        let extension = source.extension()?.to_str()?.to_ascii_lowercase();
        if !extension.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let mut file = File::open(source).ok()?;
        let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if size > limit {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).ok()?;
        let mut bounded = file.by_ref().take(limit as u64 + 1);
        while keep_reading() {
            if bounded
                .by_ref()
                .take(READ_CHUNK)
                .read_to_end(&mut bytes)
                .ok()?
                < READ_CHUNK as usize
                || bounded.limit() == 0
            {
                break;
            }
        }
        if !keep_reading() {
            return None;
        }
        if bytes.is_empty() || bytes.len() > limit {
            return None;
        }
        Some(Self {
            bytes,
            stamp,
            prepared_animation: preview.is_some() && extension == "apng",
            extension,
        })
    }
}

fn stamp(meta: &Metadata) -> Option<(u64, Option<SystemTime>)> {
    meta.is_file().then(|| (meta.len(), meta.modified().ok()))
}

struct State {
    wanted: Vec<PathBuf>,
    cached: HashMap<PathBuf, Arc<Asset>>,
    attempted: HashSet<PathBuf>,
    generation: u64,
    startup: bool,
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    budget: usize,
}

pub struct Cache {
    shared: Arc<Shared>,
}

impl Cache {
    pub fn new() -> Self {
        Self::start(None)
    }

    pub fn for_startup(path: &str) -> Option<Self> {
        let path = Path::new(path);
        // Plain JPEG opens don't need a conversion, so this only overlaps
        // disk I/O. Don't race two SVG/HEIF/WebP conversions at startup.
        if !path.is_absolute()
            || !path.extension().is_some_and(|ext| {
                ["jpg", "jpeg", "jpe", "jfif"]
                    .iter()
                    .any(|jpeg| ext.eq_ignore_ascii_case(jpeg))
            })
        {
            return None;
        }
        Some(Self::start(Some(path.to_owned())))
    }

    fn start(photo: Option<PathBuf>) -> Self {
        let startup = photo.is_some();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                wanted: photo.into_iter().collect(),
                cached: HashMap::new(),
                attempted: HashSet::new(),
                generation: 0,
                startup,
                stopped: false,
            }),
            changed: Condvar::new(),
            budget: BUDGET,
        });
        let worker = Arc::clone(&shared);
        if let Err(error) = thread::Builder::new()
            .name("coffee-preload".into())
            .spawn(move || warm(worker))
        {
            eprintln!("Can't start photo read-ahead: {error}");
        }
        Self { shared }
    }

    pub fn plan(&self, wanted: Vec<PathBuf>) {
        let mut state = self.shared.state.lock().unwrap();
        if !state.startup && state.wanted == wanted {
            return;
        }
        state.cached.retain(|path, _| wanted.contains(path));
        state.attempted.clear();
        state.generation = state.generation.wrapping_add(1);
        state.startup = false;
        state.wanted = wanted;
        drop(state);
        self.shared.changed.notify_one();
    }

    pub fn get(&self, path: &Path) -> Option<Arc<Asset>> {
        let entry = self.shared.state.lock().ok()?.cached.get(path).cloned()?;
        (stamp(&fs::metadata(path).ok()?)? == entry.stamp).then_some(entry)
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stopped = true;
        self.shared.changed.notify_one();
    }
}

fn warm(shared: Arc<Shared>) {
    loop {
        let (path, limit, generation, startup) = {
            let mut state = shared.state.lock().unwrap();
            let path = loop {
                if state.stopped {
                    return;
                }
                if let Some(path) = state
                    .wanted
                    .iter()
                    .find(|&p| !state.cached.contains_key(p) && !state.attempted.contains(p))
                {
                    break path.clone();
                }
                state = shared.changed.wait(state).unwrap();
            };
            // Reserve space for earlier (closer or currently relevant) media.
            let used: usize = state
                .wanted
                .iter()
                .take_while(|p| *p != &path)
                .filter_map(|p| state.cached.get(p))
                .map(|a| a.bytes.len())
                .sum();
            (
                path,
                shared.budget.saturating_sub(used).min(FILE_LIMIT),
                state.generation,
                state.startup,
            )
        };
        let mut interrupted = false;
        let entry = if limit > 0 {
            Asset::read(&path, limit, if startup { STARTUP_MIN } else { 0 }, || {
                let state = shared.state.lock().unwrap();
                interrupted |= state.stopped
                    || (state.generation != generation
                        && state.wanted.iter().find(|&p| {
                            !state.cached.contains_key(p) && !state.attempted.contains(p)
                        }) != Some(&path));
                !interrupted
            })
        } else {
            None
        };
        if interrupted {
            continue;
        }
        if entry.is_none() && !startup {
            // A whole ten-photo neighborhood can exceed the private cache.
            // Warm the remainder in the system's reclaimable file cache.
            warm_file_pages(&path);
        }
        let mut state = shared.state.lock().unwrap();
        if state.stopped || !state.wanted.contains(&path) {
            continue;
        }
        state.attempted.insert(path.clone());
        if let Some(entry) = entry {
            let mut remaining = shared.budget;
            for candidate in state.wanted.clone() {
                if candidate == path {
                    if let Some(left) = remaining.checked_sub(entry.bytes.len()) {
                        remaining = left;
                    } else {
                        break;
                    }
                } else if let Some(prior) = state.cached.get(&candidate) {
                    if let Some(left) = remaining.checked_sub(prior.bytes.len()) {
                        remaining = left;
                    } else {
                        state.cached.remove(&candidate);
                    }
                }
            }
            let used: usize = state.cached.values().map(|a| a.bytes.len()).sum();
            if used + entry.bytes.len() <= shared.budget {
                state.cached.insert(path, Arc::new(entry));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn warm_file_pages(path: &Path) {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    if let Ok(file) = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        && let Ok(meta) = file.metadata()
        && let Some((bytes, _)) = stamp(&meta)
        && bytes <= FILE_LIMIT as u64
    {
        // A hint, not a blocking fallback decode or an unbounded allocation.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, bytes as _, libc::POSIX_FADV_WILLNEED);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn warm_file_pages(_path: &Path) {}

type Cookie = *mut c_void;
type ReadFn = unsafe extern "C" fn(Cookie, *mut c_char, u64) -> i64;
type SeekFn = unsafe extern "C" fn(Cookie, i64) -> i64;
type SizeFn = unsafe extern "C" fn(Cookie) -> i64;
type CloseFn = unsafe extern "C" fn(Cookie);
pub type OpenFn = unsafe extern "C" fn(Cookie, *mut c_char, *mut StreamInfo) -> c_int;

#[repr(C)]
pub struct StreamInfo {
    pub(crate) cookie: Cookie,
    pub(crate) read: ReadFn,
    pub(crate) seek: SeekFn,
    pub(crate) size: SizeFn,
    pub(crate) close: CloseFn,
    pub(crate) cancel: Option<CloseFn>,
}

#[derive(Default)]
pub struct StreamSlot {
    stream: Mutex<(u64, Option<(String, Arc<Asset>)>)>,
    motion: Mutex<(u64, Option<(String, crate::motion_photo::Clip)>)>,
}

impl StreamSlot {
    pub fn stage(&self, asset: Arc<Asset>) -> String {
        let mut slot = self.stream.lock().unwrap();
        slot.0 = slot.0.wrapping_add(1);
        // Keep a suffix for demuxers that use the filename to decide how
        // to probe. `path` and the visible playlist still name the original.
        let uri = format!("coffee-ram://{}/media.{}", slot.0, asset.extension);
        slot.1 = Some((uri.clone(), asset));
        uri
    }

    pub fn clear(&self) {
        self.stream.lock().unwrap().1 = None;
    }

    pub fn stage_motion(&self, clip: crate::motion_photo::Clip) -> String {
        let mut slot = self.motion.lock().unwrap();
        slot.0 = slot.0.wrapping_add(1);
        let uri = format!("coffee-ram://motion/{}/motion.mp4", slot.0);
        slot.1 = Some((uri.clone(), clip));
        uri
    }

    pub fn clear_motion(&self) {
        self.motion.lock().unwrap().1 = None;
    }
}

struct Cursor {
    source: Source,
    size: u64,
    pos: u64,
}

enum Source {
    Memory(Arc<Asset>),
    File {
        file: File,
        start: u64,
        buffer: Box<[u8]>,
    },
}

impl Cursor {
    fn new(slot: &StreamSlot, uri: &[u8]) -> Option<Self> {
        if uri.starts_with(b"coffee-ram://motion/") {
            let clip = {
                let slot = slot.motion.lock().ok()?;
                let (expected, clip) = slot.1.as_ref()?;
                (expected.as_bytes() == uri).then(|| clip.clone())?
            };
            let (file, range) = clip.open()?;
            return Some(Self {
                source: Source::File {
                    file,
                    start: range.start,
                    buffer: vec![0; 64 * 1024].into_boxed_slice(),
                },
                size: range.end - range.start,
                pos: 0,
            });
        }
        let slot = slot.stream.lock().ok()?;
        let (expected, asset) = slot.1.as_ref()?;
        (expected.as_bytes() == uri).then(|| Self {
            source: Source::Memory(Arc::clone(asset)),
            size: asset.bytes.len() as u64,
            pos: 0,
        })
    }
}

/// libmpv keeps `user` until `mpv_terminate_destroy` has finished. Only one
/// read/seek runs on a given cookie at a time; close returns ownership.
pub unsafe extern "C" fn open(user: Cookie, uri: *mut c_char, info: *mut StreamInfo) -> c_int {
    let slot = unsafe { &*user.cast::<StreamSlot>() };
    let uri = unsafe { CStr::from_ptr(uri) }.to_bytes();
    let Some(cursor) = Cursor::new(slot, uri) else {
        return -13; // MPV_ERROR_LOADING_FAILED
    };
    let cursor = Box::new(cursor);
    unsafe {
        info.write(StreamInfo {
            cookie: Box::into_raw(cursor).cast(),
            read,
            seek,
            size,
            close,
            cancel: None,
        })
    };
    0
}

unsafe extern "C" fn read(cookie: Cookie, buf: *mut c_char, count: u64) -> i64 {
    let cursor = unsafe { &mut *cookie.cast::<Cursor>() };
    let count = (cursor.size - cursor.pos).min(count).min(READ_CHUNK) as usize;
    if count == 0 {
        return 0;
    }
    let read = match &mut cursor.source {
        Source::Memory(asset) => {
            let start = cursor.pos as usize;
            unsafe {
                ptr::copy_nonoverlapping(asset.bytes.as_ptr().add(start), buf.cast(), count);
            }
            count
        }
        Source::File { file, buffer, .. } => {
            let count = count.min(buffer.len());
            match file.read(&mut buffer[..count]) {
                Ok(n) => {
                    unsafe { ptr::copy_nonoverlapping(buffer.as_ptr(), buf.cast(), n) };
                    n
                }
                Err(_) => return -1,
            }
        }
    };
    cursor.pos += read as u64;
    read as i64
}

unsafe extern "C" fn seek(cookie: Cookie, offset: i64) -> i64 {
    let cursor = unsafe { &mut *cookie.cast::<Cursor>() };
    let Ok(pos) = u64::try_from(offset) else {
        return -20;
    };
    if pos > cursor.size {
        return -20; // MPV_ERROR_GENERIC
    }
    if let Source::File { file, start, .. } = &mut cursor.source
        && file.seek(SeekFrom::Start(*start + pos)).is_err()
    {
        return -20;
    }
    cursor.pos = pos;
    offset
}

unsafe extern "C" fn size(cookie: Cookie) -> i64 {
    unsafe { &*cookie.cast::<Cursor>() }.size as i64
}

unsafe extern "C" fn close(cookie: Cookie) {
    drop(unsafe { Box::from_raw(cookie.cast::<Cursor>()) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reprioritized_read_does_not_publish_a_partial_asset() {
        let file = tempfile::Builder::new().suffix(".jpg").tempfile().unwrap();
        file.as_file().set_len(READ_CHUNK * 2).unwrap();
        let mut chunks = 0;
        let asset = Asset::read(file.path(), (READ_CHUNK * 2) as usize, 0, || {
            chunks += 1;
            chunks == 1
        });
        assert!(asset.is_none());
    }

    #[test]
    fn media_is_seekable_after_cache_slot_is_replaced() {
        let asset = Arc::new(Asset {
            bytes: vec![10, 20, 30, 40],
            stamp: (4, None),
            extension: "mov".to_owned(),
            prepared_animation: false,
        });
        let slot = StreamSlot::default();
        let uri = std::ffi::CString::new(slot.stage(asset)).unwrap();
        let mut info = std::mem::MaybeUninit::uninit();
        unsafe {
            assert_eq!(
                open(
                    ptr::from_ref(&slot).cast_mut().cast(),
                    uri.as_ptr().cast_mut(),
                    info.as_mut_ptr()
                ),
                0
            );
            let stream = info.assume_init();
            slot.clear();
            assert_eq!((stream.size)(stream.cookie), 4);
            assert_eq!((stream.seek)(stream.cookie, 2), 2);
            let mut buf = [0u8; 3];
            assert_eq!((stream.read)(stream.cookie, buf.as_mut_ptr().cast(), 3), 2);
            assert_eq!(buf, [30, 40, 0]);
            assert_eq!((stream.read)(stream.cookie, buf.as_mut_ptr().cast(), 3), 0);
            assert_eq!((stream.seek)(stream.cookie, -1), -20);
            (stream.close)(stream.cookie);
        }
    }
}
