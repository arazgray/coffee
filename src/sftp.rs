//! Read-only SFTP using libssh. Verify known hosts before authenticating.
use crate::preload::StreamInfo;
use libc::{c_char, c_int, c_void};
use libloading::Library;
use std::{
    ffi::{CStr, CString},
    os::unix::ffi::OsStrExt,
    ptr,
    sync::OnceLock,
};

type Handle = *mut c_void;
type Init = unsafe extern "C" fn(Handle) -> c_int;
type Free = unsafe extern "C" fn(Handle);
type Read = unsafe extern "C" fn(Handle, *mut c_void, usize) -> isize;
type Seek = unsafe extern "C" fn(Handle, u64) -> c_int;

struct File {
    session: Handle,
    sftp: Handle,
    file: Handle,
    size: i64,
    free_session: Free,
    free_sftp: Free,
    close: Init,
    read: Read,
    seek: Seek,
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            if !self.file.is_null() {
                (self.close)(self.file);
            }
            if !self.sftp.is_null() {
                (self.free_sftp)(self.sftp);
            }
            (self.free_session)(self.session);
        }
    }
}

#[repr(C)]
struct Attributes {
    name: *mut c_char,
    longname: *mut c_char,
    flags: u32,
    kind: u8,
    size: u64,
}

fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| unsafe { Library::new("libssh.so.4").ok() })
        .as_ref()
}

pub fn available() -> bool {
    library().is_some()
}

fn connect(input: &str) -> Option<File> {
    let url = url::Url::parse(input).ok()?;
    let host = CString::new(url.host_str()?.trim_matches(['[', ']'])).ok()?;
    let decode =
        |value| CString::new(percent_encoding::percent_decode_str(value).collect::<Vec<_>>()).ok();
    let user = decode(url.username())?;
    let path = decode(url.path())?;
    let known_hosts = std::env::var_os("COFFEE_SFTP_KNOWN_HOSTS")
        .and_then(|path| CString::new(path.as_bytes()).ok());
    let port = libc::c_uint::from(url.port().unwrap_or(22));
    let timeout: libc::c_long = 5;
    // Stable values in libssh's ssh_options_e ABI.
    const HOST: c_int = 0;
    const PORT: c_int = 1;
    const USER: c_int = 4;
    const KNOWN_HOSTS: c_int = 8;
    const TIMEOUT: c_int = 9;
    const PROCESS_CONFIG: c_int = 38;
    unsafe {
        let lib = library()?;
        macro_rules! get {
            ($name:literal, $kind:ty) => {
                *lib.get::<$kind>(concat!($name, "\0").as_bytes()).ok()?
            };
        }
        let new = get!("ssh_new", unsafe extern "C" fn() -> Handle);
        let options = get!(
            "ssh_options_set",
            unsafe extern "C" fn(Handle, c_int, *const c_void) -> c_int
        );
        let dial = get!("ssh_connect", Init);
        let verify = get!("ssh_session_is_known_server", Init);
        let authenticate = get!(
            "ssh_userauth_publickey_auto",
            unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int
        );
        let init_sftp = get!("sftp_init", Init);
        let new_sftp = get!("sftp_new", unsafe extern "C" fn(Handle) -> Handle);
        let open_file = get!(
            "sftp_open",
            unsafe extern "C" fn(Handle, *const c_char, c_int, libc::mode_t) -> Handle
        );
        let stat = get!(
            "sftp_fstat",
            unsafe extern "C" fn(Handle) -> *mut Attributes
        );
        let free_stat = get!(
            "sftp_attributes_free",
            unsafe extern "C" fn(*mut Attributes)
        );
        let free_session = get!("ssh_free", Free);
        let free_sftp = get!("sftp_free", Free);
        let close = get!("sftp_close", Init);
        let read = get!("sftp_read", Read);
        let seek = get!("sftp_seek64", Seek);
        let session = new();
        if session.is_null() {
            return None;
        }
        let mut file = File {
            session,
            sftp: ptr::null_mut(),
            file: ptr::null_mut(),
            size: -1,
            free_session,
            free_sftp,
            close,
            read,
            seek,
        };
        if options(session, PROCESS_CONFIG, ptr::from_ref(&false).cast()) != 0
            || options(session, HOST, host.as_ptr().cast()) != 0
            || options(session, PORT, ptr::from_ref(&port).cast()) != 0
            || options(session, TIMEOUT, ptr::from_ref(&timeout).cast()) != 0
            || (!user.is_empty() && options(session, USER, user.as_ptr().cast()) != 0)
            || known_hosts.as_ref().is_some_and(|file| options(session, KNOWN_HOSTS, file.as_ptr().cast()) != 0)
            || dial(session) != 0
            || verify(session) != 1 // SSH_KNOWN_HOSTS_OK
            || authenticate(session, ptr::null(), ptr::null()) != 0
        {
            return None;
        }
        file.sftp = new_sftp(session);
        if file.sftp.is_null() || init_sftp(file.sftp) != 0 {
            return None;
        }
        file.file = open_file(file.sftp, path.as_ptr(), libc::O_RDONLY, 0);
        if file.file.is_null() {
            return None;
        }
        let raw = stat(file.file);
        let attributes = raw.as_ref()?;
        let size = (attributes.flags & 1 != 0 && matches!(attributes.kind, 0 | 1 | 5))
            .then(|| i64::try_from(attributes.size).ok())
            .flatten();
        free_stat(raw);
        file.size = size?;
        Some(file)
    }
}

pub unsafe extern "C" fn open(_: Handle, uri: *mut c_char, info: *mut StreamInfo) -> c_int {
    let file = unsafe { CStr::from_ptr(uri) }
        .to_str()
        .ok()
        .and_then(|url| url.strip_prefix("coffee-sftp://"))
        .and_then(crate::library::normalize_stream)
        .filter(|url| url.starts_with("sftp://"))
        .and_then(|url| connect(&url));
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

unsafe extern "C" fn read(cookie: Handle, buffer: *mut c_char, length: u64) -> i64 {
    let file = unsafe { &*cookie.cast::<File>() };
    let result = unsafe { (file.read)(file.file, buffer.cast(), length.min(256 * 1024) as usize) };
    if result < 0 { -1 } else { result as i64 }
}

unsafe extern "C" fn seek(cookie: Handle, offset: i64) -> i64 {
    let file = unsafe { &*cookie.cast::<File>() };
    if offset < 0 || unsafe { (file.seek)(file.file, offset as u64) } != 0 {
        -1
    } else {
        offset
    }
}

unsafe extern "C" fn size(cookie: Handle) -> i64 {
    unsafe { &*cookie.cast::<File>() }.size
}

unsafe extern "C" fn close(cookie: Handle) {
    unsafe { drop(Box::from_raw(cookie.cast::<File>())) };
}
