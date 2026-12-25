//! Optional read-only, seekable SMB and NFS streams for distro libmpv builds.
use crate::preload::StreamInfo;
use libc::{SEEK_CUR, SEEK_END, SEEK_SET, c_char, c_int, c_void};
use libloading::Library;
use std::{ffi::CStr, ptr, sync::OnceLock};

type Handle = *mut c_void;
type Read = unsafe extern "C" fn(Handle, Handle, *mut c_void, usize) -> isize;
type Seek = unsafe extern "C" fn(Handle, Handle, libc::off_t, c_int) -> libc::off_t;
type Close = unsafe extern "C" fn(Handle, Handle) -> c_int;
type NfsRead = unsafe extern "C" fn(Handle, Handle, u64, *mut c_void) -> c_int;
type NfsSeek = unsafe extern "C" fn(Handle, Handle, i64, c_int, *mut u64) -> c_int;
type Auth = unsafe extern "C" fn(
    Handle,
    *const c_char,
    *const c_char,
    *mut c_char,
    c_int,
    *mut c_char,
    c_int,
    *mut c_char,
    c_int,
);

enum Api {
    Smb {
        read: Read,
        seek: Seek,
        close: Close,
        free: unsafe extern "C" fn(Handle, c_int) -> c_int,
    },
    Nfs {
        read: NfsRead,
        seek: NfsSeek,
        close: Close,
        free: unsafe extern "C" fn(Handle),
    },
}

struct File {
    context: Handle,
    file: Handle,
    api: Api,
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            match self.api {
                Api::Smb { close, free, .. } => {
                    if !self.file.is_null() {
                        close(self.context, self.file);
                    }
                    free(self.context, 1);
                }
                Api::Nfs { close, free, .. } => {
                    if !self.file.is_null() {
                        close(self.context, self.file);
                    }
                    free(self.context);
                }
            }
        }
    }
}

impl File {
    fn seek(&self, offset: i64, mode: c_int) -> Option<i64> {
        unsafe {
            match self.api {
                Api::Smb { seek, .. } => {
                    #[cfg(target_pointer_width = "32")]
                    let offset = libc::off_t::try_from(offset).ok()?;
                    let pos = seek(self.context, self.file, offset, mode);
                    #[cfg(target_pointer_width = "32")]
                    let pos = i64::from(pos);
                    (pos >= 0).then_some(pos)
                }
                Api::Nfs { seek, .. } => {
                    let mut pos = 0;
                    (seek(self.context, self.file, offset, mode, &mut pos) >= 0)
                        .then(|| i64::try_from(pos).ok())?
                }
            }
        }
    }
}

macro_rules! symbol {
    ($lib:ident, $name:literal, $kind:ty) => {
        *$lib.get::<$kind>(concat!($name, "\0").as_bytes()).ok()?
    };
}

fn library(scheme: &str) -> Option<&'static Library> {
    static SMB: OnceLock<Option<Library>> = OnceLock::new();
    static NFS: OnceLock<Option<Library>> = OnceLock::new();
    // Only these ABI versions match the signatures below.
    let (slot, name) = match scheme {
        "smb" => (&SMB, "libsmbclient.so.0"),
        "nfs" => (&NFS, "libnfs.so.14"),
        _ => return None,
    };
    slot.get_or_init(|| unsafe { Library::new(name).ok() })
        .as_ref()
}

pub fn available(scheme: &str) -> bool {
    library(scheme).is_some()
}

unsafe extern "C" fn guest(
    _: Handle,
    _: *const c_char,
    _: *const c_char,
    _: *mut c_char,
    _: c_int,
    _: *mut c_char,
    _: c_int,
    password: *mut c_char,
    length: c_int,
) {
    if !password.is_null() && length > 0 {
        unsafe { *password = 0 };
    }
}

fn smb(url: &CStr) -> Option<File> {
    let mut address = url::Url::parse(url.to_str().ok()?).ok()?;
    let port = address.port().unwrap_or(445);
    address.set_port(None).ok()?;
    let url = std::ffi::CString::new(address.as_str()).ok()?;
    unsafe {
        let lib = library("smb")?;
        let new = symbol!(lib, "smbc_new_context", unsafe extern "C" fn() -> Handle);
        let init = symbol!(
            lib,
            "smbc_init_context",
            unsafe extern "C" fn(Handle) -> Handle
        );
        let free = symbol!(
            lib,
            "smbc_free_context",
            unsafe extern "C" fn(Handle, c_int) -> c_int
        );
        let auth = symbol!(
            lib,
            "smbc_setFunctionAuthDataWithContext",
            unsafe extern "C" fn(Handle, Auth)
        );
        let timeout = symbol!(lib, "smbc_setTimeout", unsafe extern "C" fn(Handle, c_int));
        let set_port = symbol!(lib, "smbc_setPort", unsafe extern "C" fn(Handle, u16));
        let protocols = symbol!(
            lib,
            "smbc_setOptionProtocols",
            unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int
        );
        let open = symbol!(
            lib,
            "smbc_getFunctionOpen",
            unsafe extern "C" fn(
                Handle,
            ) -> Option<
                unsafe extern "C" fn(Handle, *const c_char, c_int, libc::mode_t) -> Handle,
            >
        );
        let read = symbol!(
            lib,
            "smbc_getFunctionRead",
            unsafe extern "C" fn(Handle) -> Option<Read>
        );
        let seek = symbol!(
            lib,
            "smbc_getFunctionLseek",
            unsafe extern "C" fn(Handle) -> Option<Seek>
        );
        let close = symbol!(
            lib,
            "smbc_getFunctionClose",
            unsafe extern "C" fn(Handle) -> Option<Close>
        );
        let ctx = new();
        if ctx.is_null() {
            return None;
        }
        auth(ctx, guest);
        timeout(ctx, 4_000);
        set_port(ctx, port);
        if protocols(ctx, c"SMB2_02".as_ptr(), ptr::null()) == 0 || init(ctx).is_null() {
            free(ctx, 1);
            return None;
        }
        let Some((read, seek, close)) = read(ctx)
            .zip(seek(ctx))
            .zip(close(ctx))
            .map(|((r, s), c)| (r, s, c))
        else {
            free(ctx, 1);
            return None;
        };
        let mut result = File {
            context: ctx,
            file: ptr::null_mut(),
            api: Api::Smb {
                read,
                seek,
                close,
                free,
            },
        };
        result.file = open(ctx)?(ctx, url.as_ptr(), libc::O_RDONLY, 0);
        (!result.file.is_null()).then_some(result)
    }
}

#[repr(C)]
struct NfsUrl {
    server: *mut c_char,
    path: *mut c_char,
    file: *mut c_char,
}

fn nfs(url: &CStr) -> Option<File> {
    unsafe {
        let lib = library("nfs")?;
        let init = symbol!(lib, "nfs_init_context", unsafe extern "C" fn() -> Handle);
        let parse = symbol!(
            lib,
            "nfs_parse_url_full",
            unsafe extern "C" fn(Handle, *const c_char) -> *mut NfsUrl
        );
        let free_url = symbol!(lib, "nfs_destroy_url", unsafe extern "C" fn(*mut NfsUrl));
        let mount = symbol!(
            lib,
            "nfs_mount",
            unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int
        );
        let open = symbol!(
            lib,
            "nfs_open",
            unsafe extern "C" fn(Handle, *const c_char, c_int, *mut Handle) -> c_int
        );
        let timeout = symbol!(lib, "nfs_set_timeout", unsafe extern "C" fn(Handle, c_int));
        let reconnect = symbol!(
            lib,
            "nfs_set_autoreconnect",
            unsafe extern "C" fn(Handle, c_int)
        );
        let api = Api::Nfs {
            read: symbol!(lib, "nfs_read", NfsRead),
            seek: symbol!(lib, "nfs_lseek", NfsSeek),
            close: symbol!(lib, "nfs_close", Close),
            free: symbol!(lib, "nfs_destroy_context", unsafe extern "C" fn(Handle)),
        };
        let ctx = init();
        if ctx.is_null() {
            return None;
        }
        let mut result = File {
            context: ctx,
            file: ptr::null_mut(),
            api,
        };
        let raw = parse(ctx, url.as_ptr());
        let parts = raw.as_ref()?;
        timeout(ctx, 4_000);
        reconnect(ctx, 0);
        let success = mount(ctx, parts.server, parts.path) == 0
            && open(ctx, parts.file, libc::O_RDONLY, &mut result.file) == 0;
        free_url(raw);
        (success && !result.file.is_null()).then_some(result)
    }
}

pub unsafe extern "C" fn open(_: Handle, uri: *mut c_char, info: *mut StreamInfo) -> c_int {
    let original = unsafe { CStr::from_ptr(uri) }
        .to_str()
        .ok()
        .and_then(|uri| uri.strip_prefix("coffee-share://"));
    let Some(url) = original
        .and_then(crate::library::normalize_stream)
        .and_then(|s| std::ffi::CString::new(s).ok())
    else {
        return -13; // MPV_ERROR_LOADING_FAILED
    };
    let file = if url.to_bytes().starts_with(b"smb://") {
        smb(&url)
    } else if url.to_bytes().starts_with(b"nfs://") {
        nfs(&url)
    } else {
        None
    };
    let Some(file) = file else { return -13 };
    unsafe {
        *info = StreamInfo {
            cookie: Box::into_raw(Box::new(file)).cast(),
            read,
            seek,
            size,
            close,
            cancel: None,
        };
    }
    0
}

unsafe extern "C" fn read(cookie: Handle, buffer: *mut c_char, size: u64) -> i64 {
    let file = unsafe { &*cookie.cast::<File>() };
    let size = size.min(1024 * 1024);
    let count = unsafe {
        match file.api {
            Api::Smb { read, .. } => {
                read(file.context, file.file, buffer.cast(), size as usize) as i64
            }
            Api::Nfs { read, .. } => i64::from(read(file.context, file.file, size, buffer.cast())),
        }
    };
    if count < 0 { -1 } else { count }
}

unsafe extern "C" fn seek(cookie: Handle, offset: i64) -> i64 {
    unsafe { &*cookie.cast::<File>() }
        .seek(offset, SEEK_SET)
        .unwrap_or(-1)
}

unsafe extern "C" fn size(cookie: Handle) -> i64 {
    let file = unsafe { &*cookie.cast::<File>() };
    let Some(position) = file.seek(0, SEEK_CUR) else {
        return -1;
    };
    let end = file.seek(0, SEEK_END);
    if file.seek(position, SEEK_SET) != Some(position) {
        return -1;
    }
    end.unwrap_or(-1)
}

unsafe extern "C" fn close(cookie: Handle) {
    unsafe { drop(Box::from_raw(cookie.cast::<File>())) };
}
