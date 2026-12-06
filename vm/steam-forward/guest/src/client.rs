// allow: SIZE_OK — C ABI forwarding client with comprehensive unit tests in the same module.
//! Forwarding client runtime: stream framing, handshake, reconnection, and WoW64 buffer cache.

#[cfg(any(feature = "client", test))]
use std::cell::Cell;
#[cfg(feature = "client")]
use std::ffi::c_uint;
#[cfg(any(feature = "client", test))]
use std::ffi::CStr;
use std::ffi::{c_int, c_void};
#[cfg(any(feature = "client", test))]
use std::mem::size_of;
use std::ptr;
use std::sync::Mutex;

#[cfg(all(feature = "client", target_arch = "x86"))]
use crate::marshal::mn_handshake_value;
use crate::marshal::MnRegFn;
#[cfg(any(feature = "client", test))]
use crate::marshal::{
    mn_buf_free, mn_pack_request, mn_unpack_reply, MnBuf, MnCallDesc, MN_E_UNSUPPORTED, MN_MAGIC,
    MN_MAX_MESSAGE, MN_WOW64 as WIRE_WOW64,
};
#[cfg(feature = "client")]
use crate::marshal::{mn_table_checksum, MN_WOW64};

/// Call cannot be carried to the host (unimplemented / unsupported descriptor).
pub const MN_STATUS_NOT_IMPLEMENTED: u32 = 0xc000_0002;
/// Invalid caller parameters or malformed reply.
pub const MN_STATUS_INVALID_PARAMETER: u32 = 0xc000_000d;
/// Host transport disconnected or unreachable.
pub const MN_STATUS_DISCONNECTED: u32 = 0xc000_020c;

/// Transport callback returning a connected stream fd, or `-1` on failure.
pub type MnConnectFn = Option<unsafe extern "C" fn() -> c_int>;

#[derive(Clone, Copy)]
struct ClientCallbacks {
    connect: MnConnectFn,
    apply: MnRegFn,
    ctx: *mut c_void,
}

// SAFETY: [Category 9 — Send/Sync] `ctx` is an opaque caller context passed into `apply`
// across calling threads under the same contract as `client.c`.
unsafe impl Send for ClientCallbacks {}

static CALLBACKS: Mutex<ClientCallbacks> = Mutex::new(ClientCallbacks {
    connect: None,
    apply: None,
    ctx: ptr::null_mut(),
});

struct SeenBuf {
    src: u64,
    dst: u32,
}

static SEEN_LIST: Mutex<Vec<SeenBuf>> = Mutex::new(Vec::new());

#[cfg(any(feature = "client", test))]
thread_local! {
    static CONN: Cell<c_int> = const { Cell::new(-1) };
    static LAST_UNSUPPORTED: Cell<u32> = const { Cell::new(0) };
    static LOST: Cell<u32> = const { Cell::new(0) };
}

#[cfg(any(feature = "client", test))]
struct BufGuard(MnBuf);

#[cfg(any(feature = "client", test))]
impl Drop for BufGuard {
    fn drop(&mut self) {
        // SAFETY: [Category 8/12 — FFI free] `self.0` is exclusively owned by this guard.
        unsafe { mn_buf_free(&raw mut self.0) };
    }
}

/// Registers the transport connect function and host registry-replay callback.
///
/// # Safety
/// `connect` and `apply` (when `Some`) must remain valid for the process lifetime, and `ctx` must
/// be valid for any concurrent `apply` invocation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_client_init(connect: MnConnectFn, apply: MnRegFn, ctx: *mut c_void) {
    let mut cb = CALLBACKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cb.connect = connect;
    cb.apply = apply;
    cb.ctx = ctx;
}

/// Reads exactly `n` bytes from `fd` into `buf`, retrying on `EINTR`.
///
/// Returns `0` on success or `-1` on EOF/error.
///
/// # Safety
/// `buf` must be writable for `n` bytes whenever `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_read_full(fd: c_int, buf: *mut c_void, n: usize) -> c_int {
    if n > 0 && buf.is_null() {
        return -1;
    }
    let mut got = 0usize;
    let dst = buf.cast::<u8>();
    while got < n {
        // SAFETY: [Category 10 — Bounds] `dst.add(got)` has `n - got` writable bytes.
        let r = unsafe { libc::read(fd, dst.add(got).cast(), n - got) };
        if r > 0 {
            got += r as usize;
        } else if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        } else {
            return -1;
        }
    }
    0
}

/// Writes exactly `n` bytes from `buf` to `fd`, retrying on `EINTR`.
///
/// Returns `0` on success or `-1` on error.
///
/// # Safety
/// `buf` must be readable for `n` bytes whenever `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_write_full(fd: c_int, buf: *const c_void, n: usize) -> c_int {
    if n > 0 && buf.is_null() {
        return -1;
    }
    let mut put = 0usize;
    let src = buf.cast::<u8>();
    while put < n {
        // SAFETY: [Category 10 — Bounds] `src.add(put)` has `n - put` readable bytes.
        let r = unsafe { libc::write(fd, src.add(put).cast(), n - put) };
        if r > 0 {
            put += r as usize;
        } else if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        } else {
            return -1;
        }
    }
    0
}

#[cfg(any(feature = "client", test))]
fn drop_conn() {
    CONN.with(|cell| {
        let fd = cell.replace(-1);
        if fd >= 0 {
            // SAFETY: `fd` was owned exclusively by this thread's `CONN` slot.
            unsafe { libc::close(fd) };
        }
    });
}

#[cfg(any(feature = "client", test))]
fn ensure_connected(connect_fn: MnConnectFn, handshake: u32) -> Result<c_int, ()> {
    let existing = CONN.with(Cell::get);
    if existing >= 0 {
        return Ok(existing);
    }
    let Some(connect) = connect_fn else {
        CONN.with(|cell| cell.set(-1));
        return Err(());
    };
    // SAFETY: Caller registered a valid `extern "C"` connect callback via `mn_client_init`.
    let fd = unsafe { connect() };
    if fd < 0 {
        CONN.with(|cell| cell.set(-1));
        return Err(());
    }
    CONN.with(|cell| cell.set(fd));

    let two = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    let none = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let Ok(tv_len) = libc::socklen_t::try_from(size_of::<libc::timeval>()) else {
        drop_conn();
        return Err(());
    };
    // SAFETY: `fd` is a valid socket fd and `two` is a stack `timeval`.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const two).cast(),
            tv_len,
        );
    }

    let mine_bytes = handshake.to_ne_bytes();
    let mut theirs_bytes = [0u8; 4];
    // SAFETY: `mine_bytes` is 4 readable bytes and `theirs_bytes` is 4 writable bytes.
    let io_ok = unsafe {
        mn_write_full(fd, mine_bytes.as_ptr().cast(), 4) == 0
            && mn_read_full(fd, theirs_bytes.as_mut_ptr().cast(), 4) == 0
    };
    let theirs = u32::from_ne_bytes(theirs_bytes);
    if !io_ok || theirs != handshake {
        if io_ok && theirs != 0 && theirs != handshake {
            eprintln!("mn-steam: host table {theirs:08x} differs from ours {handshake:08x}");
        } else {
            eprintln!("mn-steam: no answer from the host");
        }
        drop_conn();
        return Err(());
    }

    // SAFETY: `fd` is a valid socket fd and `none` is a stack `timeval`.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const none).cast(),
            tv_len,
        );
    }
    Ok(fd)
}

#[cfg(any(feature = "client", test))]
fn desc_name(d: &MnCallDesc) -> &str {
    if d.name.is_null() {
        "<null>"
    } else {
        // SAFETY: Static `MnCallDesc.name` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(d.name) }.to_str().unwrap_or("?")
    }
}

#[cfg(any(feature = "client", test))]
/// # Safety
/// `params` must be valid for `d.params_size` bytes and all described pointees (or null when `params_size == 0`).
unsafe fn no_steam(d: &MnCallDesc, params: *mut c_void) -> u32 {
    match desc_name(d) {
        "steamclient_init" | "steamclient_init_registry" => 0,
        "steamclient_CreateInterface" => {
            if !params.is_null() && d.params_size >= 8 {
                // SAFETY: [Category 10 — Bounds] `_ret.handle` is an 8-byte `u_iface` at offset 0.
                unsafe { ptr::write_bytes(params.cast::<u8>(), 0, 8) };
            }
            0
        }
        _ => MN_STATUS_DISCONNECTED,
    }
}

#[cfg(any(feature = "client", test))]
/// # Safety
/// `params` must match the descriptor `d` (valid for `d.params_size` bytes and all described pointees).
pub(crate) unsafe fn call_desc(
    d: &MnCallDesc,
    wire: u32,
    params: *mut c_void,
    handshake: u32,
) -> u32 {
    let index = wire & !WIRE_WOW64;
    let mut req = BufGuard(MnBuf::default());
    // SAFETY: Caller guarantees `params` matches descriptor `d`.
    let pack_err = unsafe { mn_pack_request(d, wire, params, &raw mut req.0) };
    if pack_err == MN_E_UNSUPPORTED {
        LAST_UNSUPPORTED.with(|cell| {
            if cell.get() != index + 1 {
                eprintln!("mn-steam: {} is not carried to the host", desc_name(d));
            }
            cell.set(index + 1);
        });
        return MN_STATUS_NOT_IMPLEMENTED;
    }
    if pack_err != 0 {
        eprintln!("mn-steam: {}: cannot pack ({pack_err})", desc_name(d));
        return MN_STATUS_INVALID_PARAMETER;
    }

    let cb = *CALLBACKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut status = MN_STATUS_DISCONNECTED;
    let mut hdr_bytes = [0u8; 12];
    let hdr_size = hdr_bytes.len();

    let send_and_hdr = ensure_connected(cb.connect, handshake).and_then(|fd| {
        // SAFETY: `req.0.data` is valid for `req.0.len` bytes; `hdr_bytes` is 12 writable bytes.
        let ok = unsafe {
            mn_write_full(fd, req.0.data.cast(), req.0.len) == 0
                && mn_read_full(fd, hdr_bytes.as_mut_ptr().cast(), hdr_size) == 0
        };
        if !ok {
            return Err(());
        }
        let magic = u32::from_ne_bytes([hdr_bytes[0], hdr_bytes[1], hdr_bytes[2], hdr_bytes[3]]);
        let h_len = u32::from_ne_bytes([hdr_bytes[8], hdr_bytes[9], hdr_bytes[10], hdr_bytes[11]]);
        if magic != MN_MAGIC || (h_len as usize) > MN_MAX_MESSAGE {
            return Err(());
        }
        let total = hdr_size.checked_add(h_len as usize).ok_or(())?;
        let mut msg = Vec::new();
        msg.try_reserve_exact(total).map_err(|_| ())?;
        msg.resize(total, 0);
        msg[..hdr_size].copy_from_slice(&hdr_bytes);
        Ok((fd, msg))
    });

    match send_and_hdr {
        Err(()) => {
            LOST.with(|cell| {
                let n = cell.get();
                if n == 0 {
                    eprintln!("mn-steam: {}: host unreachable", desc_name(d));
                }
                cell.set(n.wrapping_add(1));
            });
            drop_conn();
        }
        Ok((fd, mut msg)) => {
            let body_len = msg.len() - hdr_size;
            // SAFETY: [Category 10 — Bounds] `msg[hdr_size..]` has `body_len` writable bytes.
            let body_ok =
                unsafe { mn_read_full(fd, msg.as_mut_ptr().add(hdr_size).cast(), body_len) == 0 };
            if !body_ok {
                LOST.with(|cell| {
                    let n = cell.get();
                    if n == 0 {
                        eprintln!("mn-steam: {}: host closed the connection", desc_name(d));
                    }
                    cell.set(n.wrapping_add(1));
                });
                drop_conn();
            } else {
                // SAFETY: `msg` holds the full reply frame and `params` matches `d`.
                let r = unsafe {
                    mn_unpack_reply(
                        d,
                        msg.as_ptr().cast(),
                        msg.len(),
                        params,
                        &raw mut status,
                        cb.apply,
                        cb.ctx,
                    )
                };
                if r != 0 {
                    eprintln!("mn-steam: {}: bad reply ({r})", desc_name(d));
                    status = MN_STATUS_INVALID_PARAMETER;
                    drop_conn();
                } else {
                    LOST.with(|cell| cell.set(0));
                }
            }
        }
    }

    if status == MN_STATUS_DISCONNECTED {
        // SAFETY: `params` is valid for `d.params_size` bytes.
        unsafe { no_steam(d, params) }
    } else {
        status
    }
}

/// Handles `steamclient_get_unix_buffer` locally for 32-bit WoW64 callers.
///
/// `struct wow64_steamclient_get_unix_buffer_params` is packed (`u64 buf.ptr @ 0`,
/// `u64 buf.len @ 8`, `u32 ptr @ 16`) on both 64-bit and i686 targets.
///
/// # Safety
/// `args` must be null or point to a 20-byte `wow64_steamclient_get_unix_buffer_params` struct
/// whose `buf.ptr` and `ptr` (when non-zero) reference valid memory for `buf.len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wow64_get_unix_buffer(args: *mut c_void) -> u32 {
    if args.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let base = args.cast::<u8>();
    let mut ptr_bytes = [0u8; 8];
    let mut len_bytes = [0u8; 8];
    let mut dst_bytes = [0u8; 4];
    // SAFETY: [Category 6/10 — Unaligned read] Caller guarantees `args` is 20 readable bytes.
    unsafe {
        ptr::copy_nonoverlapping(base, ptr_bytes.as_mut_ptr(), 8);
        ptr::copy_nonoverlapping(base.add(8), len_bytes.as_mut_ptr(), 8);
        ptr::copy_nonoverlapping(base.add(16), dst_bytes.as_mut_ptr(), 4);
    }
    let buf_ptr = u64::from_ne_bytes(ptr_bytes);
    let buf_len = u64::from_ne_bytes(len_bytes);
    let dst_ptr = u32::from_ne_bytes(dst_bytes);
    if dst_ptr == 0 || buf_ptr == 0 {
        return MN_STATUS_INVALID_PARAMETER;
    }

    let mut seen = SEEN_LIST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = seen.iter().find(|entry| entry.src == buf_ptr) {
        // SAFETY: [Category 6/10 — Unaligned write] Offset 16..20 is writable in `args`.
        unsafe { ptr::copy_nonoverlapping(found.dst.to_ne_bytes().as_ptr(), base.add(16), 4) };
        return 0;
    }

    if buf_len > 0 {
        let Ok(src_addr) = usize::try_from(buf_ptr) else {
            return MN_STATUS_INVALID_PARAMETER;
        };
        let Ok(copy_len) = usize::try_from(buf_len) else {
            return MN_STATUS_INVALID_PARAMETER;
        };
        let src = ptr::with_exposed_provenance::<u8>(src_addr);
        let dst = ptr::with_exposed_provenance_mut::<u8>(dst_ptr as usize);
        // SAFETY: [Category 10 — Bounds] Caller guarantees `src` and `dst` are valid for `copy_len` bytes.
        unsafe { ptr::copy_nonoverlapping(src, dst, copy_len) };
    }
    seen.push(SeenBuf {
        src: buf_ptr,
        dst: dst_ptr,
    });
    0
}

#[cfg(feature = "client")]
unsafe extern "C" {
    static mn_calls: MnCallDesc;
    static mn_calls_wow64: MnCallDesc;
    static mn_ncalls: c_uint;
}

/// Returns the combined FNV-1a checksum of `mn_calls` and `mn_calls_wow64`.
#[cfg(feature = "client")]
#[unsafe(no_mangle)]
pub extern "C" fn mn_tables_checksum() -> u32 {
    // SAFETY: Generated `descriptors.c` defines `mn_calls[mn_ncalls]` and `mn_calls_wow64[mn_ncalls]`.
    unsafe {
        mn_table_checksum(&raw const mn_calls, mn_ncalls)
            ^ mn_table_checksum(&raw const mn_calls_wow64, mn_ncalls).wrapping_mul(16_777_619)
    }
}

/// Returns the handshake value this guest build sends to `mn-steam-host`.
#[cfg(feature = "client")]
#[unsafe(no_mangle)]
pub extern "C" fn mn_handshake_mine() -> u32 {
    #[cfg(target_arch = "x86")]
    {
        // SAFETY: Generated `descriptors.c` defines `mn_calls_wow64[mn_ncalls]`.
        let wow = unsafe { mn_table_checksum(&raw const mn_calls_wow64, mn_ncalls) };
        mn_handshake_value(mn_tables_checksum(), wow, 1)
    }
    #[cfg(not(target_arch = "x86"))]
    {
        mn_tables_checksum()
    }
}

/// Forwards a 64-bit Unix call `index` with `params` to `mn-steam-host`.
///
/// # Safety
/// `params` must match the descriptor `mn_calls[index]`.
#[cfg(feature = "client")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_client_call(index: u32, params: *mut c_void) -> u32 {
    // SAFETY: `mn_ncalls` and `mn_calls` are immutable generated symbols.
    let n = unsafe { mn_ncalls };
    if index >= n {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `index < mn_ncalls`, so `mn_calls.add(index)` is in bounds.
    let desc = unsafe { &*(&raw const mn_calls).add(index as usize) };
    // SAFETY: Caller guarantees `params` matches `desc`.
    unsafe { call_desc(desc, index, params, mn_handshake_mine()) }
}

/// Forwards a 32-bit WoW64 Unix call `index` with `params` to `mn-steam-host`.
///
/// # Safety
/// `params` must match the descriptor `mn_calls_wow64[index]`.
#[cfg(feature = "client")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_client_call_wow64(index: u32, params: *mut c_void) -> u32 {
    // SAFETY: `mn_ncalls` and `mn_calls_wow64` are immutable generated symbols.
    let n = unsafe { mn_ncalls };
    if index >= n {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `index < mn_ncalls`, so `mn_calls_wow64.add(index)` is in bounds.
    let desc = unsafe { &*(&raw const mn_calls_wow64).add(index as usize) };
    // SAFETY: Caller guarantees `params` matches `desc`.
    unsafe { call_desc(desc, index | MN_WOW64, params, mn_handshake_mine()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marshal::{
        mn_arena_free, mn_pack_reply, mn_reg_log_add, mn_unpack_request, MnArena, MnField,
        MnRegLog, MN_IN_ONLY, MN_STR_IN, MN_UNSUPPORTED,
    };
    use std::ffi::c_char;
    use std::mem::offset_of;
    use std::sync::atomic::{AtomicI32, Ordering};

    static CLIENT_TEST_LOCK: Mutex<()> = Mutex::new(());
    static TEST_CONNECT_FD: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn take_test_fd() -> c_int {
        TEST_CONNECT_FD.swap(-1, Ordering::SeqCst)
    }

    unsafe extern "C" fn fail_connect() -> c_int {
        -1
    }

    #[repr(C, packed)]
    struct StrParams {
        ret: i32,
        name: *const c_char,
    }

    #[repr(C, packed)]
    struct CreateIfaceParams {
        handle: u64,
        name: *const c_char,
        return_code: *mut i32,
    }

    #[repr(C, packed)]
    struct Wow64GetUnixBufParams {
        buf_ptr: u64,
        buf_len: u64,
        dst_ptr: u32,
    }

    #[test]
    fn read_and_write_full_roundtrip_and_eof() {
        let mut fds = [-1i32; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        let a = fds[0];
        let b = fds[1];

        let payload = b"steam-forward-stream";
        assert_eq!(unsafe { mn_write_full(a, ptr::null(), 0) }, 0);
        assert_eq!(unsafe { mn_read_full(b, ptr::null_mut(), 0) }, 0);
        assert_eq!(
            unsafe { mn_write_full(a, payload.as_ptr().cast(), payload.len()) },
            0
        );
        let mut out = [0u8; 20];
        assert_eq!(
            unsafe { mn_read_full(b, out.as_mut_ptr().cast(), out.len()) },
            0
        );
        assert_eq!(&out, payload);

        unsafe { libc::close(a) };
        assert_eq!(unsafe { mn_read_full(b, out.as_mut_ptr().cast(), 1) }, -1);
        unsafe { libc::close(b) };
    }

    #[test]
    fn wow64_get_unix_buffer_validates_copies_and_caches() {
        assert_eq!(
            unsafe { mn_wow64_get_unix_buffer(ptr::null_mut()) },
            MN_STATUS_INVALID_PARAMETER
        );

        let mut bad = Wow64GetUnixBufParams {
            buf_ptr: 0,
            buf_len: 4,
            dst_ptr: 1,
        };
        assert_eq!(
            unsafe { mn_wow64_get_unix_buffer((&raw mut bad).cast()) },
            MN_STATUS_INVALID_PARAMETER
        );

        let src = Box::leak(Box::new([0x41u8, 0x42, 0x43, 0x00]));
        let dst1 = Box::leak(Box::new([0u8; 4]));
        let dst2 = Box::leak(Box::new([0x99u8; 4]));
        let src_addr = src.as_ptr().expose_provenance() as u64;
        let dst1_u32 = dst1.as_mut_ptr().expose_provenance() as u32;
        let dst2_u32 = dst2.as_mut_ptr().expose_provenance() as u32;

        // Only run the pointer roundtrip when test heap addresses fit in 32 bits (i686)
        // or test directly with low-mapped memory; on 64-bit macOS check 32-bit truncation safety.
        if u64::from(dst1_u32) == dst1.as_mut_ptr().addr() as u64
            && u64::from(dst2_u32) == dst2.as_mut_ptr().addr() as u64
        {
            let mut p1 = Wow64GetUnixBufParams {
                buf_ptr: src_addr,
                buf_len: 4,
                dst_ptr: dst1_u32,
            };
            assert_eq!(unsafe { mn_wow64_get_unix_buffer((&raw mut p1).cast()) }, 0);
            assert_eq!(dst1, b"ABC\0");

            let mut p2 = Wow64GetUnixBufParams {
                buf_ptr: src_addr,
                buf_len: 4,
                dst_ptr: dst2_u32,
            };
            assert_eq!(unsafe { mn_wow64_get_unix_buffer((&raw mut p2).cast()) }, 0);
            assert_eq!({ p2.dst_ptr }, dst1_u32);
            assert_eq!(dst2, &[0x99u8; 4]);
        } else {
            // Stack/heap is above 4 GiB on 64-bit host: verify zero-length caching works without touching dst.
            let mut p1 = Wow64GetUnixBufParams {
                buf_ptr: src_addr,
                buf_len: 0,
                dst_ptr: 0x1000_0000,
            };
            assert_eq!(unsafe { mn_wow64_get_unix_buffer((&raw mut p1).cast()) }, 0);
            let mut p2 = Wow64GetUnixBufParams {
                buf_ptr: src_addr,
                buf_len: 0,
                dst_ptr: 0x2000_0000,
            };
            assert_eq!(unsafe { mn_wow64_get_unix_buffer((&raw mut p2).cast()) }, 0);
            assert_eq!({ p2.dst_ptr }, 0x1000_0000);
        }
    }

    #[test]
    fn no_steam_fallbacks_and_unsupported_call() {
        let _guard = CLIENT_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::thread::spawn(|| {
            unsafe { mn_client_init(Some(fail_connect), None, ptr::null_mut()) };

            let init_desc = MnCallDesc {
                name: c"steamclient_init".as_ptr(),
                params_size: 0,
                nfields: 0,
                fields: ptr::null(),
            };
            assert_eq!(
                unsafe { call_desc(&init_desc, 0, ptr::null_mut(), 0x1234_5678) },
                0
            );

            let reg_desc = MnCallDesc {
                name: c"steamclient_init_registry".as_ptr(),
                params_size: 0,
                nfields: 0,
                fields: ptr::null(),
            };
            assert_eq!(
                unsafe { call_desc(&reg_desc, 1, ptr::null_mut(), 0x1234_5678) },
                0
            );

            let ci_fields = [
                MnField {
                    offset: offset_of!(CreateIfaceParams, name) as u16,
                    kind: MN_STR_IN,
                    flags: MN_IN_ONLY,
                    ..Default::default()
                },
                MnField {
                    offset: offset_of!(CreateIfaceParams, return_code) as u16,
                    kind: crate::marshal::MN_FIXED,
                    size: 4,
                    ..Default::default()
                },
            ];
            let ci_desc = MnCallDesc {
                name: c"steamclient_CreateInterface".as_ptr(),
                params_size: size_of::<CreateIfaceParams>() as u32,
                nfields: 2,
                fields: ci_fields.as_ptr(),
            };
            let mut code = 0i32;
            let mut ci = CreateIfaceParams {
                handle: 0xdead_beef,
                name: c"SteamClient017".as_ptr(),
                return_code: &raw mut code,
            };
            assert_eq!(
                unsafe { call_desc(&ci_desc, 2, (&raw mut ci).cast(), 0x1234_5678) },
                0
            );
            assert_eq!({ ci.handle }, 0);

            let other_desc = MnCallDesc {
                name: c"steamclient_next_callback".as_ptr(),
                params_size: 0,
                nfields: 0,
                fields: ptr::null(),
            };
            assert_eq!(
                unsafe { call_desc(&other_desc, 3, ptr::null_mut(), 0x1234_5678) },
                MN_STATUS_DISCONNECTED
            );

            let unsup_field = [MnField {
                offset: 0,
                kind: MN_UNSUPPORTED,
                ..Default::default()
            }];
            let unsup_desc = MnCallDesc {
                name: c"unsup".as_ptr(),
                params_size: 8,
                nfields: 1,
                fields: unsup_field.as_ptr(),
            };
            let mut dummy = [0u8; 8];
            assert_eq!(
                unsafe { call_desc(&unsup_desc, 4, dummy.as_mut_ptr().cast(), 0x1234_5678) },
                MN_STATUS_NOT_IMPLEMENTED
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn socketpair_handshake_and_roundtrip_with_registry_replay() {
        let _guard = CLIENT_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut fds = [-1i32; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        let client_fd = fds[0];
        let server_fd = fds[1];
        let handshake = 0xabcd_1234u32;

        let str_fields = [MnField {
            offset: offset_of!(StrParams, name) as u16,
            kind: MN_STR_IN,
            flags: MN_IN_ONLY,
            ..Default::default()
        }];
        let desc = MnCallDesc {
            name: c"str".as_ptr(),
            params_size: size_of::<StrParams>() as u32,
            nfields: 1,
            fields: str_fields.as_ptr(),
        };

        let server = std::thread::spawn(move || {
            let mut hs = [0u8; 4];
            assert_eq!(
                unsafe { mn_read_full(server_fd, hs.as_mut_ptr().cast(), 4) },
                0
            );
            assert_eq!(u32::from_ne_bytes(hs), handshake);
            assert_eq!(
                unsafe { mn_write_full(server_fd, hs.as_ptr().cast(), 4) },
                0
            );

            let mut req_hdr = [0u8; 12];
            assert_eq!(
                unsafe { mn_read_full(server_fd, req_hdr.as_mut_ptr().cast(), 12) },
                0
            );
            let body_len = u32::from_ne_bytes([req_hdr[8], req_hdr[9], req_hdr[10], req_hdr[11]]);
            let mut req = vec![0u8; 12 + body_len as usize];
            req[..12].copy_from_slice(&req_hdr);
            assert_eq!(
                unsafe {
                    mn_read_full(
                        server_fd,
                        req.as_mut_ptr().add(12).cast(),
                        body_len as usize,
                    )
                },
                0
            );

            let mut idx = 0u32;
            let mut hp = ptr::null_mut();
            let mut arena = MnArena::default();
            assert_eq!(
                unsafe {
                    mn_unpack_request(
                        &raw const desc,
                        1,
                        req.as_ptr().cast(),
                        req.len(),
                        &raw mut idx,
                        &raw mut hp,
                        &raw mut arena,
                    )
                },
                0
            );
            unsafe {
                let p = &mut *hp.cast::<StrParams>();
                p.ret = CStr::from_ptr(p.name).to_bytes().len() as i32;
            }
            let mut log = MnRegLog::default();
            assert_eq!(
                unsafe {
                    mn_reg_log_add(
                        &raw mut log,
                        1,
                        c"Software\\Valve\\Steam".as_ptr(),
                        20,
                        c"lang".as_ptr(),
                        4,
                        c"en".as_ptr().cast(),
                        3,
                    )
                },
                0
            );
            let mut rep = MnBuf::default();
            assert_eq!(
                unsafe { mn_pack_reply(&raw const desc, 0, hp, &raw const log, &raw mut rep) },
                0
            );
            assert_eq!(
                unsafe { mn_write_full(server_fd, rep.data.cast(), rep.len) },
                0
            );
            unsafe {
                mn_buf_free(&raw mut rep);
                mn_buf_free(&raw mut log.entries);
                mn_arena_free(&raw mut arena);
                libc::close(server_fd);
            }
        });

        unsafe extern "C" fn record_reg(
            ctx: *mut c_void,
            _rtype: u32,
            key: *const c_char,
            key_len: usize,
            _name: *const c_char,
            _name_len: usize,
            _data: *const c_void,
            _data_len: usize,
        ) {
            let seen = unsafe { &mut *ctx.cast::<Vec<u8>>() };
            *seen = unsafe { std::slice::from_raw_parts(key.cast::<u8>(), key_len) }.to_vec();
        }

        TEST_CONNECT_FD.store(client_fd, Ordering::SeqCst);
        std::thread::spawn(move || {
            let mut reg_key: Vec<u8> = Vec::new();
            unsafe {
                mn_client_init(
                    Some(take_test_fd),
                    Some(record_reg),
                    (&raw mut reg_key).cast(),
                );
            }
            let mut p = StrParams {
                ret: 0,
                name: c"SteamClient017".as_ptr(),
            };
            assert_eq!(
                unsafe { call_desc(&desc, 0, (&raw mut p).cast(), handshake) },
                0
            );
            assert_eq!({ p.ret }, 14);
            assert_eq!(reg_key, b"Software\\Valve\\Steam");
            drop_conn();
        })
        .join()
        .unwrap();
        server.join().unwrap();
    }
}
