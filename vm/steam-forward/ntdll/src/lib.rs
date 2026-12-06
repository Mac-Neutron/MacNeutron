#![allow(non_snake_case)]

use std::cell::{Cell, UnsafeCell};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::Write;
use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::{Mutex, OnceLock, RwLock};

pub const STATUS_SUCCESS: u32 = 0x0000_0000;
pub const STATUS_NOT_IMPLEMENTED: u32 = 0xC000_0002;
pub const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
pub const STATUS_NO_MEMORY: u32 = 0xC000_0017;
pub const STATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;
pub const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
pub const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
pub const STATUS_INSUFFICIENT_RESOURCES: u32 = 0xC000_009A;
pub const STATUS_INVALID_PARAMETER_4: u32 = 0xC000_00F2;
pub const STATUS_NAME_TOO_LONG: u32 = 0xC000_0106;

pub const REG_OPENED_EXISTING_KEY: u32 = 2;
pub const TOKEN_USER_CLASS: u32 = 1;

pub const MN_REG_SET_VALUE: u16 = 1;
pub const MN_MAX_MESSAGE: usize = 64 << 20;
const MN_REP_HDR_SIZE: usize = 12;
const MN_E_TOO_BIG: i32 = -3;
const MN_E_NOMEM: i32 = -5;

const MAX_KEYS: usize = 64;
const USER_PREFIX: &[u8] = b"\\Registry\\User\\S-1-5-21-0-0-0-1000\\";

const DBCL_FIXME: c_int = 0;
const DBCL_ERR: c_int = 1;
const DBCL_WARN: c_int = 2;
const DBCL_TRACE: c_int = 3;

#[repr(C)]
pub struct MnBuf {
    pub data: *mut u8,
    pub len: usize,
    pub cap: usize,
}

#[repr(C)]
pub struct MnRegLog {
    pub entries: MnBuf,
    pub count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MnRegHdr {
    pub kind: u16,
    pub reserved: u16,
    pub rtype: u32,
    pub key_len: u32,
    pub name_len: u32,
    pub data_len: u32,
}

#[repr(C)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *mut u16,
}

#[repr(C)]
pub struct ObjectAttributes {
    pub length: u32,
    pub root_directory: *mut c_void,
    pub object_name: *const UnicodeString,
    pub attributes: u32,
    pub security_descriptor: *mut c_void,
    pub security_quality_of_service: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SidIdentifierAuthority {
    pub value: [u8; 6],
}

#[repr(C)]
pub struct Sid {
    pub revision: u8,
    pub sub_authority_count: u8,
    pub identifier_authority: SidIdentifierAuthority,
    pub sub_authority: [u32; 1],
}

#[repr(C)]
pub struct SidAndAttributes {
    pub sid: *mut c_void,
    pub attributes: u32,
}

#[repr(C)]
pub struct TokenUser {
    pub user: SidAndAttributes,
}

#[repr(C)]
pub struct WineDebugChannel {
    pub flags: u8,
    pub name: [u8; 15],
}

struct PathMap {
    host_root: Vec<u8>,
    guest_root: Vec<u8>,
}

static PATH_MAP: RwLock<PathMap> = RwLock::new(PathMap {
    host_root: Vec::new(),
    guest_root: Vec::new(),
});

static KEYS: Mutex<[Option<Vec<u8>>; MAX_KEYS]> = Mutex::new([const { None }; MAX_KEYS]);

struct DbgRing {
    bufs: [[u8; 1024]; 16],
    next: usize,
}

thread_local! {
    static THREAD_LOG: Cell<*mut MnRegLog> = const { Cell::new(ptr::null_mut()) };
    static DBG_RING: UnsafeCell<DbgRing> = const {
        UnsafeCell::new(DbgRing {
            bufs: [[0u8; 1024]; 16],
            next: 0,
        })
    };
}

fn cstr_bytes_capped(p: *const c_char, max_len: usize) -> Vec<u8> {
    if p.is_null() {
        return Vec::new();
    }
    // SAFETY: Caller passed a NUL-terminated C string; we stop at the first NUL or `max_len`.
    let bytes = unsafe { CStr::from_ptr(p) }.to_bytes();
    let take = bytes.len().min(max_len);
    bytes[..take].to_vec()
}

/// # Safety
/// `host` and `guest` must be null or valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_stub_set_map(host: *const c_char, guest: *const c_char) {
    let h = cstr_bytes_capped(host, 4095);
    let g = cstr_bytes_capped(guest, 4095);
    let mut guard = PATH_MAP.write().unwrap_or_else(|e| e.into_inner());
    guard.host_root = h;
    guard.guest_root = g;
}

/// # Safety
/// `log` must be null or point to a valid `MnRegLog` owned by the calling thread for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_stub_set_reg_log(log: *mut MnRegLog) {
    THREAD_LOG.with(|cell| cell.set(log));
}

/// # Safety
/// `src` must be valid for `srclen` bytes when `srclen > 0`; `dst` must be valid for `dstlen` UTF-16 code units when `dstlen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ntdll_umbstowcs(
    src: *const c_char,
    srclen: u32,
    dst: *mut u16,
    dstlen: u32,
) -> u32 {
    let src_bytes = if srclen == 0 || src.is_null() {
        &[]
    } else {
        // SAFETY: Caller guarantees `src` is readable for `srclen` bytes.
        unsafe { std::slice::from_raw_parts(src.cast::<u8>(), srclen as usize) }
    };
    let dst_slice = if dstlen == 0 || dst.is_null() {
        &mut []
    } else {
        // SAFETY: Caller guarantees `dst` is writable for `dstlen` u16 code units.
        unsafe { std::slice::from_raw_parts_mut(dst, dstlen as usize) }
    };

    let mut i = 0usize;
    let mut n = 0usize;
    while i < src_bytes.len() {
        let b = src_bytes[i];
        i += 1;
        let mut c = u32::from(b);
        let mut extra = 0u8;
        if (0xf0..0xf8).contains(&b) {
            c &= 7;
            extra = 3;
        } else if b >= 0xe0 {
            c &= 15;
            extra = 2;
        } else if b >= 0xc0 {
            c &= 31;
            extra = 1;
        } else if b >= 0x80 {
            c = 0xfffd;
        }
        while extra > 0 {
            extra -= 1;
            if i >= src_bytes.len() || (src_bytes[i] & 0xc0) != 0x80 {
                c = 0xfffd;
                break;
            }
            c = (c << 6) | u32::from(src_bytes[i] & 0x3f);
            i += 1;
        }
        if c >= 0x10000 {
            if n + 2 > dst_slice.len() {
                break;
            }
            c -= 0x10000;
            dst_slice[n] = (0xd800 | (c >> 10)) as u16;
            dst_slice[n + 1] = (0xdc00 | (c & 0x3ff)) as u16;
            n += 2;
        } else {
            if n + 1 > dst_slice.len() {
                break;
            }
            dst_slice[n] = c as u16;
            n += 1;
        }
    }
    n as u32
}

/// # Safety
/// `src` must be valid for `srclen` UTF-16 code units when `srclen > 0`; `dst` must be valid for `dstlen` bytes when `dstlen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ntdll_wcstoumbs(
    src: *const u16,
    srclen: u32,
    dst: *mut c_char,
    dstlen: u32,
    strict: i32,
) -> c_int {
    let src_slice = if srclen == 0 || src.is_null() {
        &[]
    } else {
        // SAFETY: Caller guarantees `src` is readable for `srclen` u16 code units.
        unsafe { std::slice::from_raw_parts(src, srclen as usize) }
    };
    let dst_slice = if dstlen == 0 || dst.is_null() {
        &mut []
    } else {
        // SAFETY: Caller guarantees `dst` is writable for `dstlen` bytes.
        unsafe { std::slice::from_raw_parts_mut(dst.cast::<u8>(), dstlen as usize) }
    };

    let mut i = 0usize;
    let mut n = 0usize;
    while i < src_slice.len() {
        let mut c = u32::from(src_slice[i]);
        if (0xd800..0xdc00).contains(&c)
            && i + 1 < src_slice.len()
            && (0xdc00..0xe000).contains(&src_slice[i + 1])
        {
            i += 1;
            c = 0x10000 + ((c - 0xd800) << 10) + (u32::from(src_slice[i]) - 0xdc00);
        } else if (0xd800..0xe000).contains(&c) {
            if strict != 0 {
                return -1;
            }
            c = 0xfffd;
        }
        let mut b = [0u8; 4];
        let k = if c < 0x80 {
            b[0] = c as u8;
            1usize
        } else if c < 0x800 {
            b[0] = 0xc0 | (c >> 6) as u8;
            b[1] = 0x80 | (c & 0x3f) as u8;
            2usize
        } else if c < 0x10000 {
            b[0] = 0xe0 | (c >> 12) as u8;
            b[1] = 0x80 | ((c >> 6) & 0x3f) as u8;
            b[2] = 0x80 | (c & 0x3f) as u8;
            3usize
        } else {
            b[0] = 0xf0 | (c >> 18) as u8;
            b[1] = 0x80 | ((c >> 12) & 0x3f) as u8;
            b[2] = 0x80 | ((c >> 6) & 0x3f) as u8;
            b[3] = 0x80 | (c & 0x3f) as u8;
            4usize
        };
        if n + k > dst_slice.len() {
            break;
        }
        dst_slice[n..n + k].copy_from_slice(&b[..k]);
        n += k;
        i += 1;
    }
    n as c_int
}

/// # Safety
/// `src` must be valid for `srclen` bytes when non-null; `dst` must be valid for `dstlen` bytes when non-null; `reslen` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RtlUTF8ToUnicodeN(
    dst: *mut u16,
    dstlen: u32,
    reslen: *mut u32,
    src: *const c_char,
    srclen: u32,
) -> u32 {
    if src.is_null() {
        return STATUS_INVALID_PARAMETER_4;
    }
    let n = if dst.is_null() {
        let mut tmp = vec![0u16; (srclen as usize).max(1)];
        // SAFETY: `tmp` has at least `srclen` elements; `src` is valid for `srclen` bytes per caller.
        unsafe { ntdll_umbstowcs(src, srclen, tmp.as_mut_ptr(), srclen) }
    } else {
        // SAFETY: `dst` has `dstlen / 2` WCHAR capacity per caller.
        unsafe { ntdll_umbstowcs(src, srclen, dst, dstlen / 2) }
    };
    if !reslen.is_null() {
        // SAFETY: Caller provided non-null `reslen`.
        unsafe {
            *reslen = n * 2;
        }
    }
    STATUS_SUCCESS
}

/// # Safety
/// `unix_name` must be a valid NUL-terminated C string; `dos` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ntdll_get_dos_file_name(
    unix_name: *const c_char,
    dos: *mut *mut u16,
    _disposition: u32,
) -> u32 {
    if !dos.is_null() {
        // SAFETY: `dos` is non-null.
        unsafe {
            *dos = ptr::null_mut();
        }
    } else {
        return STATUS_OBJECT_PATH_NOT_FOUND;
    }
    if unix_name.is_null() {
        return STATUS_OBJECT_PATH_NOT_FOUND;
    }
    // SAFETY: Caller guarantees `unix_name` is a NUL-terminated C string.
    let unix_bytes = unsafe { CStr::from_ptr(unix_name) }.to_bytes();

    let (host_root, guest_root) = {
        let guard = PATH_MAP.read().unwrap_or_else(|e| e.into_inner());
        (guard.host_root.clone(), guard.guest_root.clone())
    };
    let hl = host_root.len();
    if hl == 0
        || !unix_bytes.starts_with(&host_root)
        || (unix_bytes.len() > hl && unix_bytes[hl] != b'/')
    {
        return STATUS_OBJECT_PATH_NOT_FOUND;
    }

    let suffix = &unix_bytes[hl..];
    let len = 2 + guest_root.len() + suffix.len();
    if len == 0 || len >= 8192 {
        return STATUS_NAME_TOO_LONG;
    }
    let mut guest = Vec::with_capacity(len);
    guest.extend_from_slice(b"Z:");
    guest.extend_from_slice(&guest_root);
    guest.extend_from_slice(suffix);
    for b in &mut guest {
        if *b == b'/' {
            *b = b'\\';
        }
    }

    let alloc_bytes = (len + 1) * size_of::<u16>();
    // SAFETY: Returned buffer must be freeable with `libc::free` by C callers.
    let w = unsafe { libc::malloc(alloc_bytes) }.cast::<u16>();
    if w.is_null() {
        return STATUS_NO_MEMORY;
    }
    // SAFETY: `guest` is valid for `len` bytes and `w` was allocated for `len + 1` u16s.
    let n = unsafe { ntdll_umbstowcs(guest.as_ptr().cast(), len as u32, w, len as u32) };
    // SAFETY: `n <= len`, so `w.add(n)` is within the `len + 1` allocation.
    unsafe {
        *w.add(n as usize) = 0;
        *dos = w;
    }
    STATUS_SUCCESS
}

/// # Safety
/// `dos` must be a valid NUL-terminated UTF-16 string; `unix_name` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ntdll_get_unix_file_name(
    dos: *const u16,
    unix_name: *mut *mut c_char,
    _disposition: u32,
) -> u32 {
    if !unix_name.is_null() {
        // SAFETY: `unix_name` is non-null.
        unsafe {
            *unix_name = ptr::null_mut();
        }
    } else {
        return STATUS_OBJECT_NAME_INVALID;
    }
    if dos.is_null() {
        return STATUS_OBJECT_NAME_INVALID;
    }
    let mut wlen = 0usize;
    // SAFETY: Caller guarantees `dos` is a NUL-terminated UTF-16 string.
    while unsafe { *dos.add(wlen) } != 0 {
        wlen += 1;
    }

    let mut path = [0u8; 8192];
    // SAFETY: `dos` has `wlen` code units and `path` has 8191 bytes capacity before NUL.
    let n = unsafe {
        ntdll_wcstoumbs(
            dos,
            wlen as u32,
            path.as_mut_ptr().cast(),
            (path.len() - 1) as u32,
            0,
        )
    };
    if n < 0 {
        return STATUS_OBJECT_NAME_INVALID;
    }
    let mut slice = &mut path[..n as usize];
    if slice.starts_with(b"\\??\\") {
        slice = &mut slice[4..];
    }
    if slice.len() < 2 || (slice[0] != b'Z' && slice[0] != b'z') || slice[1] != b':' {
        return STATUS_OBJECT_PATH_NOT_FOUND;
    }
    for b in slice.iter_mut() {
        if *b == b'\\' {
            *b = b'/';
        }
    }
    let g = &slice[2..];

    let (host_root, guest_root) = {
        let guard = PATH_MAP.read().unwrap_or_else(|e| e.into_inner());
        (guard.host_root.clone(), guard.guest_root.clone())
    };
    let gl = guest_root.len();
    if gl == 0 || !g.starts_with(&guest_root) || (g.len() > gl && g[gl] != b'/') {
        return STATUS_OBJECT_PATH_NOT_FOUND;
    }
    let tail = &g[gl..];
    let need = host_root.len() + tail.len() + 1;
    // SAFETY: Returned buffer must be freeable with `libc::free` by C callers.
    let out = unsafe { libc::malloc(need) }.cast::<u8>();
    if out.is_null() {
        return STATUS_NO_MEMORY;
    }
    // SAFETY: `out` has `need` bytes allocated; copy `host_root`, `tail`, and NUL byte.
    unsafe {
        ptr::copy_nonoverlapping(host_root.as_ptr(), out, host_root.len());
        ptr::copy_nonoverlapping(tail.as_ptr(), out.add(host_root.len()), tail.len());
        *out.add(host_root.len() + tail.len()) = 0;
        *unix_name = out.cast();
    }
    STATUS_SUCCESS
}

/// # Safety
/// `info` must be valid for `length` bytes when non-null and `length > 0`; `retlen` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtQueryInformationToken(
    _token: *mut c_void,
    class: u32,
    info: *mut c_void,
    length: u32,
    retlen: *mut u32,
) -> u32 {
    if class != TOKEN_USER_CLASS {
        return STATUS_NOT_IMPLEMENTED;
    }
    let need =
        (size_of::<TokenUser>() + offset_of!(Sid, sub_authority) + 5 * size_of::<u32>()) as u32;
    if !retlen.is_null() {
        // SAFETY: Caller provided non-null `retlen`.
        unsafe {
            *retlen = need;
        }
    }
    if length < need || info.is_null() {
        return STATUS_BUFFER_TOO_SMALL;
    }
    // SAFETY: `info` has at least `need` (44) bytes. Write `TokenUser` followed by a 5-subauthority `Sid`.
    unsafe {
        let tu = info.cast::<TokenUser>();
        let sid_ptr = tu.add(1).cast::<u8>();
        let sid = sid_ptr.cast::<Sid>();
        (*sid).revision = 1;
        (*sid).sub_authority_count = 5;
        (*sid).identifier_authority = SidIdentifierAuthority {
            value: [0, 0, 0, 0, 0, 5],
        };
        let sub_ptr = sid_ptr.add(offset_of!(Sid, sub_authority)).cast::<u32>();
        let subs: [u32; 5] = [21, 0, 0, 0, 1000];
        ptr::copy_nonoverlapping(subs.as_ptr(), sub_ptr, 5);
        (*tu).user.sid = sid_ptr.cast();
        (*tu).user.attributes = 0;
    }
    STATUS_SUCCESS
}

/// # Safety
/// `retkey` and `attr` (and `attr.object_name`) must be valid pointers; `dispos` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtCreateKey(
    retkey: *mut *mut c_void,
    _access: u32,
    attr: *const ObjectAttributes,
    _index: u32,
    _class: *const UnicodeString,
    _options: u32,
    dispos: *mut u32,
) -> u32 {
    if retkey.is_null() || attr.is_null() {
        return STATUS_OBJECT_NAME_INVALID;
    }
    // SAFETY: `attr` is non-null per check above.
    let obj_name = unsafe { (*attr).object_name };
    if obj_name.is_null() {
        return STATUS_OBJECT_NAME_INVALID;
    }
    // SAFETY: `obj_name` is non-null per check above.
    let (buf, byte_len) = unsafe { ((*obj_name).buffer, (*obj_name).length) };
    let mut path = [0u8; 2048];
    // SAFETY: `buf` is valid for `byte_len / 2` WCHARs; `path` has 2047 bytes capacity before NUL.
    let n = unsafe {
        ntdll_wcstoumbs(
            buf,
            u32::from(byte_len / 2),
            path.as_mut_ptr().cast(),
            (path.len() - 1) as u32,
            0,
        )
    };
    if n < 0 {
        return STATUS_OBJECT_NAME_INVALID;
    }
    let key_vec = path[..n as usize].to_vec();

    let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = keys.iter().position(Option::is_none) else {
        return STATUS_INSUFFICIENT_RESOURCES;
    };
    keys[slot] = Some(key_vec);
    drop(keys);

    // SAFETY: `retkey` and `dispos` (when non-null) are valid output pointers.
    unsafe {
        *retkey = (slot + 1) as *mut c_void;
        if !dispos.is_null() {
            *dispos = REG_OPENED_EXISTING_KEY;
        }
    }
    STATUS_SUCCESS
}

fn buf_put(b: &mut MnBuf, data: &[u8]) -> i32 {
    let Some(new_len) = b.len.checked_add(data.len()) else {
        return MN_E_TOO_BIG;
    };
    if new_len > MN_MAX_MESSAGE + MN_REP_HDR_SIZE {
        return MN_E_TOO_BIG;
    }
    if new_len > b.cap {
        let mut cap = if b.cap != 0 { b.cap } else { 256 };
        while cap < new_len {
            cap *= 2;
        }
        // SAFETY: `b.data` is either null or previously allocated by `libc::realloc`/`libc::malloc`.
        let d = unsafe { libc::realloc(b.data.cast(), cap) }.cast::<u8>();
        if d.is_null() {
            return MN_E_NOMEM;
        }
        b.data = d;
        b.cap = cap;
    }
    if !data.is_empty() {
        // SAFETY: `b.data` has at least `new_len` bytes capacity; `data` does not overlap `b.data`.
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), b.data.add(b.len), data.len());
        }
    }
    b.len = new_len;
    0
}

pub fn reg_log_add(log: &mut MnRegLog, rtype: u32, key: &[u8], name: &[u8], data: &[u8]) -> i32 {
    let hdr = MnRegHdr {
        kind: MN_REG_SET_VALUE,
        reserved: 0,
        rtype,
        key_len: key.len() as u32,
        name_len: name.len() as u32,
        data_len: data.len() as u32,
    };
    // SAFETY: `MnRegHdr` is `#[repr(C)]` with no padding invariants beyond plain bytes.
    let hdr_bytes =
        unsafe { std::slice::from_raw_parts((&raw const hdr).cast::<u8>(), size_of::<MnRegHdr>()) };
    let mut r = buf_put(&mut log.entries, hdr_bytes);
    if r == 0 {
        r = buf_put(&mut log.entries, key);
    }
    if r == 0 {
        r = buf_put(&mut log.entries, name);
    }
    if r == 0 {
        r = buf_put(&mut log.entries, data);
    }
    if r == 0 {
        log.count += 1;
    }
    r
}

/// # Safety
/// `name` must point to a valid `UnicodeString`; `data` must be valid for `count` bytes when `count > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtSetValueKey(
    key: *mut c_void,
    name: *const UnicodeString,
    _index: u32,
    rtype: u32,
    data: *const c_void,
    count: u32,
) -> u32 {
    let slot = (key as usize).wrapping_sub(1);
    let kpath = {
        let keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
        if slot < MAX_KEYS {
            keys[slot].clone()
        } else {
            None
        }
    };
    let Some(kpath) = kpath else {
        return STATUS_INVALID_HANDLE;
    };
    if name.is_null() {
        return STATUS_OBJECT_NAME_INVALID;
    }
    // SAFETY: `name` is non-null per check above.
    let (nbuf, nbyte_len) = unsafe { ((*name).buffer, (*name).length) };
    let mut vname = [0u8; 512];
    // SAFETY: `nbuf` is valid for `nbyte_len / 2` WCHARs; `vname` has 511 bytes capacity before NUL.
    let n = unsafe {
        ntdll_wcstoumbs(
            nbuf,
            u32::from(nbyte_len / 2),
            vname.as_mut_ptr().cast(),
            (vname.len() - 1) as u32,
            0,
        )
    };
    if n < 0 {
        return STATUS_OBJECT_NAME_INVALID;
    }
    let rel = if kpath.len() >= USER_PREFIX.len()
        && kpath[..USER_PREFIX.len()].eq_ignore_ascii_case(USER_PREFIX)
    {
        &kpath[USER_PREFIX.len()..]
    } else {
        &kpath[..]
    };

    let log_ptr = THREAD_LOG.with(Cell::get);
    if log_ptr.is_null() {
        return STATUS_SUCCESS;
    }
    let data_slice = if count == 0 || data.is_null() {
        &[]
    } else {
        // SAFETY: Caller guarantees `data` is readable for `count` bytes.
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), count as usize) }
    };
    // SAFETY: `log_ptr` is set by `mn_stub_set_reg_log` on this thread for the duration of the call.
    let log = unsafe { &mut *log_ptr };
    if reg_log_add(log, rtype, rel, &vname[..n as usize], data_slice) != 0 {
        STATUS_NO_MEMORY
    } else {
        STATUS_SUCCESS
    }
}

/// # Safety
/// `key` must be a handle returned by `NtCreateKey` (or invalid handle, which returns `STATUS_INVALID_HANDLE`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtClose(key: *mut c_void) -> u32 {
    let slot = (key as usize).wrapping_sub(1);
    if slot >= MAX_KEYS {
        return STATUS_INVALID_HANDLE;
    }
    let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    keys[slot] = None;
    STATUS_SUCCESS
}

fn debug_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("MN_STEAM_DEBUG").and_then(|v| v.as_encoded_bytes().first().copied())
            == Some(b'1')
    })
}

/// # Safety
/// `channel` must be null or point to a valid `WineDebugChannel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wine_dbg_get_channel_flags(channel: *mut WineDebugChannel) -> u8 {
    let flags = if debug_on() {
        (1 << DBCL_FIXME) | (1 << DBCL_ERR) | (1 << DBCL_WARN) | (1 << DBCL_TRACE)
    } else {
        1 << DBCL_ERR
    };
    if !channel.is_null() {
        // SAFETY: `channel` is non-null per check above.
        unsafe {
            (*channel).flags = flags;
        }
    }
    flags
}

/// # Safety
/// `channel` must be null or point to a valid `WineDebugChannel`; `function` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wine_dbg_header(
    cls: c_int,
    channel: *mut WineDebugChannel,
    function: *const c_char,
) -> c_int {
    if !debug_on() && cls != DBCL_ERR {
        return -1;
    }
    let cls_str = match cls {
        0 => "fixme",
        1 => "err",
        2 => "warn",
        3 => "trace",
        _ => "?",
    };
    let ch_name = if channel.is_null() {
        ""
    } else {
        // SAFETY: `channel` is non-null; `name` is a NUL-terminated buffer of up to 15 bytes.
        let bytes = unsafe { &(*channel).name };
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..len]).unwrap_or("?")
    };
    let fn_name = if function.is_null() {
        ""
    } else {
        // SAFETY: `function` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(function) }.to_str().unwrap_or("?")
    };
    let msg = format!("{cls_str}:{ch_name}:{fn_name} ");
    let mut err = std::io::stderr().lock();
    if err.write_all(msg.as_bytes()).is_err() {
        -1
    } else {
        msg.len() as c_int
    }
}

/// # Safety
/// `str_ptr` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wine_dbg_output(str_ptr: *const c_char) -> c_int {
    if str_ptr.is_null() {
        return -1;
    }
    // SAFETY: `str_ptr` is a NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(str_ptr) }.to_bytes();
    let mut err = std::io::stderr().lock();
    if err.write_all(bytes).is_err() {
        -1
    } else {
        0
    }
}

/// # Safety
/// `str_ptr` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wine_dbg_strdup(str_ptr: *const c_char) -> *const c_char {
    let bytes = if str_ptr.is_null() {
        b"".as_slice()
    } else {
        // SAFETY: `str_ptr` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(str_ptr) }.to_bytes()
    };
    DBG_RING.with(|cell| {
        // SAFETY: Thread-local `UnsafeCell` accessed exclusively on the owning thread without overlapping borrows.
        let ring = unsafe { &mut *cell.get() };
        let idx = ring.next % ring.bufs.len();
        ring.next = ring.next.wrapping_add(1);
        let slot = &mut ring.bufs[idx];
        let copy_len = bytes.len().min(slot.len() - 1);
        slot[..copy_len].copy_from_slice(&bytes[..copy_len]);
        slot[copy_len] = 0;
        slot.as_ptr().cast()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    // Serialize global PATH_MAP / KEYS tests so parallel test threads do not clobber shared state.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn set_map(host: &str, guest: &str) {
        let h = CString::new(host).unwrap();
        let g = CString::new(guest).unwrap();
        unsafe { mn_stub_set_map(h.as_ptr(), g.as_ptr()) };
    }

    fn dos_result(unix_name: &str) -> Result<String, u32> {
        let c = CString::new(unix_name).unwrap();
        let mut w: *mut u16 = ptr::null_mut();
        let st = unsafe { ntdll_get_dos_file_name(c.as_ptr(), &mut w, 0) };
        if st != STATUS_SUCCESS || w.is_null() {
            return Err(st);
        }
        let mut len = 0u32;
        while unsafe { *w.add(len as usize) } != 0 {
            len += 1;
        }
        let mut out = vec![0u8; 512];
        let n = unsafe { ntdll_wcstoumbs(w, len, out.as_mut_ptr().cast(), 511, 0) };
        unsafe { libc::free(w.cast()) };
        assert!(n >= 0);
        Ok(String::from_utf8(out[..n as usize].to_vec()).unwrap())
    }

    fn unix_result(dos_name: &str) -> Result<String, u32> {
        let mut w = [0u16; 512];
        let n = unsafe {
            ntdll_umbstowcs(
                dos_name.as_ptr().cast(),
                dos_name.len() as u32,
                w.as_mut_ptr(),
                511,
            )
        };
        w[n as usize] = 0;
        let mut u: *mut c_char = ptr::null_mut();
        let st = unsafe { ntdll_get_unix_file_name(w.as_ptr(), &mut u, 0) };
        if st != STATUS_SUCCESS || u.is_null() {
            return Err(st);
        }
        let res = unsafe { CStr::from_ptr(u) }.to_str().unwrap().to_owned();
        unsafe { libc::free(u.cast()) };
        Ok(res)
    }

    #[test]
    fn path_mapping_and_rtl_utf8_to_unicode() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_map("/Users/x/Steam/steamapps/common", "/mnt/games");

        assert_eq!(
            dos_result("/Users/x/Steam/steamapps/common/SMITE 2/bin").as_deref(),
            Ok("Z:\\mnt\\games\\SMITE 2\\bin")
        );
        assert_eq!(
            dos_result("/Users/x/Steam/steamapps/common").as_deref(),
            Ok("Z:\\mnt\\games")
        );
        assert_eq!(
            dos_result("/Users/x/Steam/steamapps/commonX/a"),
            Err(STATUS_OBJECT_PATH_NOT_FOUND)
        );
        assert_eq!(dos_result("/etc/passwd"), Err(STATUS_OBJECT_PATH_NOT_FOUND));

        assert_eq!(
            unix_result("Z:\\mnt\\games\\SMITE 2\\x.dll").as_deref(),
            Ok("/Users/x/Steam/steamapps/common/SMITE 2/x.dll")
        );
        assert_eq!(
            unix_result("\\??\\Z:\\mnt\\games\\a").as_deref(),
            Ok("/Users/x/Steam/steamapps/common/a")
        );
        assert_eq!(
            unix_result("C:\\windows\\system32"),
            Err(STATUS_OBJECT_PATH_NOT_FOUND)
        );
        assert_eq!(
            unix_result("Z:\\mnt\\gamesX\\a"),
            Err(STATUS_OBJECT_PATH_NOT_FOUND)
        );
        assert_eq!(
            unix_result("Z:\\etc\\passwd"),
            Err(STATUS_OBJECT_PATH_NOT_FOUND)
        );

        // RtlUTF8ToUnicodeN: UTF-8 in, UTF-16 out, lengths in bytes (NULL dst asks for length).
        let mut w = [0u16; 8];
        let mut bytes = 0u32;
        let mut need = 0u32;
        let src = b"a\xc3\xa9\0";
        let st1 = unsafe {
            RtlUTF8ToUnicodeN(
                w.as_mut_ptr(),
                (w.len() * 2) as u32,
                &mut bytes,
                src.as_ptr().cast(),
                4,
            )
        };
        let st2 =
            unsafe { RtlUTF8ToUnicodeN(ptr::null_mut(), 0, &mut need, src.as_ptr().cast(), 4) };
        assert_eq!(st1, STATUS_SUCCESS);
        assert_eq!(st2, STATUS_SUCCESS);
        assert_eq!(w[0], b'a' as u16);
        assert_eq!(w[1], 0xe9);
        assert_eq!(w[2], 0);
        assert_eq!(bytes, 6);
        assert_eq!(need, 6);
        assert_eq!(
            unsafe { RtlUTF8ToUnicodeN(ptr::null_mut(), 0, &mut need, ptr::null(), 0) },
            STATUS_INVALID_PARAMETER_4
        );
    }

    #[test]
    fn token_user_information() {
        let mut retlen = 0u32;
        let mut small = [0u8; 16];
        let st = unsafe {
            NtQueryInformationToken(
                ptr::null_mut(),
                TOKEN_USER_CLASS,
                small.as_mut_ptr().cast(),
                small.len() as u32,
                &mut retlen,
            )
        };
        assert_eq!(st, STATUS_BUFFER_TOO_SMALL);
        assert_eq!(retlen, 44);

        let st_bad =
            unsafe { NtQueryInformationToken(ptr::null_mut(), 2, ptr::null_mut(), 0, &mut retlen) };
        assert_eq!(st_bad, STATUS_NOT_IMPLEMENTED);

        #[repr(C, align(8))]
        struct AlignedBuf([u8; 44]);
        let mut buf = AlignedBuf([0u8; 44]);
        let st_ok = unsafe {
            NtQueryInformationToken(
                ptr::null_mut(),
                TOKEN_USER_CLASS,
                buf.0.as_mut_ptr().cast(),
                44,
                &mut retlen,
            )
        };
        assert_eq!(st_ok, STATUS_SUCCESS);
        assert_eq!(retlen, 44);
        unsafe {
            let tu = &*buf.0.as_ptr().cast::<TokenUser>();
            assert_eq!(tu.user.attributes, 0);
            assert_eq!(tu.user.sid, buf.0.as_ptr().add(16).cast_mut().cast());
            let sid = &*tu.user.sid.cast::<Sid>();
            assert_eq!(sid.revision, 1);
            assert_eq!(sid.sub_authority_count, 5);
            assert_eq!(sid.identifier_authority.value, [0, 0, 0, 0, 0, 5]);
            let subs = tu.user.sid.cast::<u8>().add(8).cast::<u32>();
            let got = std::slice::from_raw_parts(subs, 5);
            assert_eq!(got, &[21, 0, 0, 0, 1000]);
        }
    }

    #[test]
    fn registry_create_set_close_and_log() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key_utf16: Vec<u16> = "\\registry\\user\\s-1-5-21-0-0-0-1000\\Software\\Valve\\Steam"
            .encode_utf16()
            .collect();
        let mut key_ustr = UnicodeString {
            length: (key_utf16.len() * 2) as u16,
            maximum_length: (key_utf16.len() * 2) as u16,
            buffer: key_utf16.as_ptr().cast_mut(),
        };
        let attr = ObjectAttributes {
            length: size_of::<ObjectAttributes>() as u32,
            root_directory: ptr::null_mut(),
            object_name: &mut key_ustr,
            attributes: 0,
            security_descriptor: ptr::null_mut(),
            security_quality_of_service: ptr::null_mut(),
        };
        let mut handle: *mut c_void = ptr::null_mut();
        let mut dispos = 0u32;
        let st = unsafe { NtCreateKey(&mut handle, 0, &attr, 0, ptr::null(), 0, &mut dispos) };
        assert_eq!(st, STATUS_SUCCESS);
        assert!(!handle.is_null());
        assert_eq!(dispos, REG_OPENED_EXISTING_KEY);

        let mut log = MnRegLog {
            entries: MnBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            },
            count: 0,
        };
        unsafe { mn_stub_set_reg_log(&mut log) };

        let name_utf16: Vec<u16> = "language".encode_utf16().collect();
        let name_ustr = UnicodeString {
            length: (name_utf16.len() * 2) as u16,
            maximum_length: (name_utf16.len() * 2) as u16,
            buffer: name_utf16.as_ptr().cast_mut(),
        };
        let val = b"english\0";
        let st_set = unsafe {
            NtSetValueKey(
                handle,
                &name_ustr,
                0,
                1,
                val.as_ptr().cast(),
                val.len() as u32,
            )
        };
        assert_eq!(st_set, STATUS_SUCCESS);
        unsafe { mn_stub_set_reg_log(ptr::null_mut()) };

        assert_eq!(log.count, 1);
        let entry_bytes = unsafe { std::slice::from_raw_parts(log.entries.data, log.entries.len) };
        let hdr = unsafe { &*entry_bytes.as_ptr().cast::<MnRegHdr>() };
        assert_eq!(hdr.kind, MN_REG_SET_VALUE);
        assert_eq!(hdr.rtype, 1);
        assert_eq!(hdr.key_len, 20);
        assert_eq!(hdr.name_len, 8);
        assert_eq!(hdr.data_len, 8);
        let off = size_of::<MnRegHdr>();
        assert_eq!(&entry_bytes[off..off + 20], b"Software\\Valve\\Steam");
        assert_eq!(&entry_bytes[off + 20..off + 28], b"language");
        assert_eq!(&entry_bytes[off + 28..off + 36], b"english\0");

        unsafe { libc::free(log.entries.data.cast()) };
        assert_eq!(unsafe { NtClose(handle) }, STATUS_SUCCESS);
        assert_eq!(
            unsafe {
                NtSetValueKey(
                    handle,
                    &name_ustr,
                    0,
                    1,
                    val.as_ptr().cast(),
                    val.len() as u32,
                )
            },
            STATUS_INVALID_HANDLE
        );
        assert_eq!(unsafe { NtClose(ptr::null_mut()) }, STATUS_INVALID_HANDLE);
    }

    #[test]
    fn wine_debug_channels_and_strdup_ring() {
        let mut ch = WineDebugChannel {
            flags: 0xff,
            name: *b"steam\0\0\0\0\0\0\0\0\0\0",
        };
        let flags = unsafe { __wine_dbg_get_channel_flags(&mut ch) };
        assert_ne!(flags & (1 << DBCL_ERR), 0);
        assert_eq!(ch.flags, flags);

        let fn_name = CString::new("test_fn").unwrap();
        let hdr_len = unsafe { __wine_dbg_header(DBCL_ERR, &mut ch, fn_name.as_ptr()) };
        assert!(hdr_len > 0);
        let msg = CString::new("dbg test\n").unwrap();
        assert_eq!(unsafe { __wine_dbg_output(msg.as_ptr()) }, 0);

        let s1 = CString::new("first").unwrap();
        let s2 = CString::new("second").unwrap();
        let p1 = unsafe { __wine_dbg_strdup(s1.as_ptr()) };
        let p2 = unsafe { __wine_dbg_strdup(s2.as_ptr()) };
        assert_ne!(p1, p2);
        assert_eq!(unsafe { CStr::from_ptr(p1) }.to_bytes(), b"first");
        assert_eq!(unsafe { CStr::from_ptr(p2) }.to_bytes(), b"second");
    }
}
