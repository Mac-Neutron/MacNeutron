//! Linux guest vsock transport connecting to `mn-steam-host`.

use std::ffi::c_int;
use std::mem::size_of;

/// Host vsock port listened on by `mn-steam-host` (mapped by libkrun).
pub const MN_STEAM_VSOCK_PORT: u32 = 5101;

/// Connects a blocking stream socket to host vsock port [`MN_STEAM_VSOCK_PORT`].
///
/// The connect itself is bounded to 2 seconds so a missing host fails rather than hanging.
/// Returns a connected file descriptor, or `-1` on error.
#[unsafe(no_mangle)]
pub extern "C" fn mn_vsock_connect() -> c_int {
    // SAFETY: Standard Linux `socket(2)` syscall with constant flags.
    let s = unsafe {
        libc::socket(
            libc::AF_VSOCK,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if s < 0 {
        return -1;
    }

    let Ok(family) = libc::sa_family_t::try_from(libc::AF_VSOCK) else {
        // SAFETY: `s` is an open file descriptor owned by this function.
        unsafe { libc::close(s) };
        return -1;
    };
    let addr = libc::sockaddr_vm {
        svm_family: family,
        svm_reserved1: 0,
        svm_port: MN_STEAM_VSOCK_PORT,
        svm_cid: libc::VMADDR_CID_HOST,
        svm_zero: [0; 4],
    };
    let Ok(addr_len) = libc::socklen_t::try_from(size_of::<libc::sockaddr_vm>()) else {
        // SAFETY: `s` is an open file descriptor owned by this function.
        unsafe { libc::close(s) };
        return -1;
    };

    // SAFETY: `s` is an open vsock fd; `addr` is a valid `sockaddr_vm` of `addr_len` bytes.
    let mut r = unsafe { libc::connect(s, (&raw const addr).cast::<libc::sockaddr>(), addr_len) };
    if r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINPROGRESS) {
        let mut pfd = libc::pollfd {
            fd: s,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` points to 1 valid `pollfd` entry.
        let polled = unsafe { libc::poll(&raw mut pfd, 1, 2000) };
        let mut err: c_int = 0;
        let Ok(mut err_len) = libc::socklen_t::try_from(size_of::<c_int>()) else {
            // SAFETY: `s` is an open file descriptor owned by this function.
            unsafe { libc::close(s) };
            return -1;
        };
        // SAFETY: `s` is an open socket; `err` and `err_len` are valid stack outputs.
        let sockopt_ok = unsafe {
            libc::getsockopt(
                s,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut err).cast(),
                &raw mut err_len,
            )
        } == 0;
        r = if polled == 1 && sockopt_ok && err == 0 {
            0
        } else {
            -1
        };
    }

    if r != 0 {
        // SAFETY: `s` is an open file descriptor owned by this function.
        unsafe { libc::close(s) };
        return -1;
    }

    // SAFETY: `s` is a valid open file descriptor.
    let flags = unsafe { libc::fcntl(s, libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: `s` is a valid open file descriptor; clearing `O_NONBLOCK` restores blocking I/O.
        let _ = unsafe { libc::fcntl(s, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
    }
    s
}
