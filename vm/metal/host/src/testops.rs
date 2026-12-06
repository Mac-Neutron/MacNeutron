//! Pure-Rust port of `vm/metal/host/testops.c` (4a's test ops).
//!
//! `ring_state[7]` holds the ring's `SET` value (words 0 and 1 are used by the
//! winemetal dispatcher when running beside `--metal-test-ops`).

use crate::ring::{
    MnTestFill, MnTestHold, MnTestSum, MN_E2BIG, MN_EINVAL, MN_ENOSYS, MN_OP_TEST_DELAY,
    MN_OP_TEST_ECHO, MN_OP_TEST_ERRORS, MN_OP_TEST_FILL, MN_OP_TEST_GET, MN_OP_TEST_HOLD,
    MN_OP_TEST_SET, MN_OP_TEST_SUM,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

#[cfg(not(test))]
extern "C" {
    fn mn_executor_blob_hold(
        ctx_id: u32,
        blob_id: u64,
        offset: u64,
        len: u64,
        hold: *mut *mut c_void,
    ) -> *mut c_void;
    fn mn_executor_blob_release(hold: *mut c_void);
    fn mn_executor_async_failures() -> u64;
}

extern "C" {
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
}

#[inline]
unsafe fn hold_blob(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    #[cfg(not(test))]
    // SAFETY: Delegates to the C ABI `mn_executor_blob_hold` (either our executor or loopback.c).
    unsafe {
        mn_executor_blob_hold(ctx_id, blob_id, offset, len, hold)
    }
    #[cfg(test)]
    // SAFETY: In tests, calls `crate::executor::blob_hold` directly without linking `libkrun`.
    unsafe {
        crate::executor::blob_hold(ctx_id, blob_id, offset, len, hold)
    }
}

#[inline]
unsafe fn release_blob(hold: *mut c_void) {
    #[cfg(not(test))]
    // SAFETY: Delegates to `mn_executor_blob_release`.
    unsafe {
        mn_executor_blob_release(hold);
    }
    #[cfg(test)]
    // SAFETY: In tests, calls `crate::executor::blob_release` directly.
    unsafe {
        crate::executor::blob_release(hold);
    }
}

#[inline]
fn get_async_failures() -> u64 {
    #[cfg(not(test))]
    // SAFETY: Delegates to `mn_executor_async_failures`.
    unsafe {
        mn_executor_async_failures()
    }
    #[cfg(test)]
    {
        crate::executor::async_failures()
    }
}

/// # Safety
/// `ring_state` must point to at least 8 `u64` words (64 bytes), `p` must be valid for `len`
/// bytes when `len > 0`, `reply` must be valid for `cap` bytes when used, and `reply_len` must be
/// writable when writing reply lengths.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_testops(
    ctx_id: u32,
    ring_state: *mut c_void,
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    // SAFETY: `ring_state` is a 64-byte (`[u64; 8]`) per-ring state array; index 7 is within bounds.
    let state = unsafe { ring_state.cast::<u64>().add(7) };
    match op {
        MN_OP_TEST_ECHO => {
            if len > cap {
                return MN_E2BIG;
            }
            if len != 0 {
                // SAFETY: `p` and `reply` are valid for `len <= cap` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(p.cast::<u8>(), reply.cast::<u8>(), len as usize);
                }
            }
            // SAFETY: Synchronous reply length output pointer is valid for `MN_OP_TEST_ECHO`.
            unsafe {
                *reply_len = len;
            }
            0
        }
        MN_OP_TEST_SET => {
            if len as usize != size_of::<u64>() {
                return MN_EINVAL;
            }
            // SAFETY: `p` is valid for 8 bytes and `state` points to `ring_state[7]`.
            unsafe {
                ptr::copy_nonoverlapping(p.cast::<u8>(), state.cast::<u8>(), size_of::<u64>());
            }
            0
        }
        MN_OP_TEST_GET => {
            if (cap as usize) < size_of::<u64>() {
                return MN_E2BIG;
            }
            // SAFETY: `state` and `reply` are valid for 8 bytes and `reply_len` is writable.
            unsafe {
                ptr::copy_nonoverlapping(state.cast::<u8>(), reply.cast::<u8>(), size_of::<u64>());
                *reply_len = size_of::<u64>() as u32;
            }
            0
        }
        MN_OP_TEST_FILL => {
            if len as usize != size_of::<MnTestFill>() {
                return MN_EINVAL;
            }
            // SAFETY: `p` is valid for `size_of::<MnTestFill>()` bytes.
            let f = unsafe { ptr::read_unaligned(p.cast::<MnTestFill>()) };
            let mut hold = ptr::null_mut();
            // SAFETY: Holds `[f.offset, f.offset + f.len)` of blob `f.blob_id`.
            let dst = unsafe { hold_blob(ctx_id, f.blob_id, f.offset, f.len, &raw mut hold) };
            if dst.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `dst` is valid for `f.len` bytes until `release_blob(hold)`.
            unsafe {
                ptr::write_bytes(dst.cast::<u8>(), f.byte as u8, f.len as usize);
                release_blob(hold);
            }
            0
        }
        MN_OP_TEST_SUM => {
            if len as usize != size_of::<MnTestSum>() || (cap as usize) < size_of::<u64>() {
                return MN_EINVAL;
            }
            // SAFETY: `p` is valid for `size_of::<MnTestSum>()` bytes.
            let s = unsafe { ptr::read_unaligned(p.cast::<MnTestSum>()) };
            let mut hold = ptr::null_mut();
            // SAFETY: Holds `[s.offset, s.offset + s.len)` of blob `s.blob_id`.
            let src = unsafe { hold_blob(ctx_id, s.blob_id, s.offset, s.len, &raw mut hold) };
            if src.is_null() {
                return MN_EINVAL;
            }
            let mut sum: u64 = 0;
            // SAFETY: `src` is valid for `s.len` bytes until `release_blob(hold)`.
            unsafe {
                let bytes = src.cast::<u8>();
                for i in 0..s.len as usize {
                    sum = sum.wrapping_add(*bytes.add(i) as u64);
                }
                release_blob(hold);
                ptr::copy_nonoverlapping(
                    (&raw const sum).cast::<u8>(),
                    reply.cast::<u8>(),
                    size_of::<u64>(),
                );
                *reply_len = size_of::<u64>() as u32;
            }
            0
        }
        MN_OP_TEST_DELAY => {
            if len as usize != size_of::<u64>() {
                return MN_EINVAL;
            }
            // SAFETY: `p` is valid for 8 bytes.
            let ns = unsafe { ptr::read_unaligned(p.cast::<u64>()) };
            // SAFETY: `CLOCK_UPTIME_RAW` is a valid macOS clock id.
            unsafe {
                let until = clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW).wrapping_add(ns);
                while clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) < until {
                    std::hint::spin_loop();
                }
            }
            0
        }
        MN_OP_TEST_ERRORS => {
            let count = get_async_failures();
            if (cap as usize) < size_of::<u64>() {
                return MN_E2BIG;
            }
            // SAFETY: `reply` is valid for 8 bytes and `reply_len` is writable.
            unsafe {
                ptr::copy_nonoverlapping(
                    (&raw const count).cast::<u8>(),
                    reply.cast::<u8>(),
                    size_of::<u64>(),
                );
                *reply_len = size_of::<u64>() as u32;
            }
            0
        }
        MN_OP_TEST_HOLD => {
            if len as usize != size_of::<MnTestHold>() {
                return MN_EINVAL;
            }
            // SAFETY: `p` is valid for `size_of::<MnTestHold>()` bytes.
            let h = unsafe { ptr::read_unaligned(p.cast::<MnTestHold>()) };
            let mut hold = ptr::null_mut();
            // SAFETY: Holds byte 0 of `h.blob_id`.
            let b = unsafe { hold_blob(ctx_id, h.blob_id, 0, 1, &raw mut hold) }.cast::<u8>();
            if b.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `b` points to 1 valid byte of the held blob until `release_blob(hold)`.
            unsafe {
                let until = clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW).wrapping_add(h.ns);
                while clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) < until {
                    let v = ptr::read_volatile(b);
                    ptr::write_volatile(b, v.wrapping_add(1));
                }
                release_blob(hold);
            }
            0
        }
        _ => MN_ENOSYS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testops_echo_set_get_enosys() {
        let mut state = [0u64; 8];
        let mut reply = [0u8; 32];
        let mut reply_len = 0u32;

        // ECHO
        let msg = b"macneutron";
        // SAFETY: Valid buffers for `MN_OP_TEST_ECHO`.
        let rc = unsafe {
            mn_testops(
                1,
                state.as_mut_ptr().cast(),
                MN_OP_TEST_ECHO,
                msg.as_ptr().cast(),
                msg.len() as u32,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(reply_len as usize, msg.len());
        assert_eq!(&reply[..msg.len()], msg);

        // SET & GET
        let val = 0xdead_beef_cafe_1234u64;
        // SAFETY: Valid buffers for `MN_OP_TEST_SET` and `MN_OP_TEST_GET`.
        unsafe {
            assert_eq!(
                mn_testops(
                    1,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_SET,
                    (&raw const val).cast(),
                    8,
                    ptr::null_mut(),
                    0,
                    &raw mut reply_len,
                ),
                0
            );
            assert_eq!(state[7], val);
            assert_eq!(
                mn_testops(
                    1,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_GET,
                    ptr::null(),
                    0,
                    reply.as_mut_ptr().cast(),
                    8,
                    &raw mut reply_len,
                ),
                0
            );
            assert_eq!(reply_len, 8);
            assert_eq!(u64::from_ne_bytes(reply[..8].try_into().unwrap()), val);
        }

        // ENOSYS
        // SAFETY: Valid pointers for unknown op check.
        let rc = unsafe {
            mn_testops(
                1,
                state.as_mut_ptr().cast(),
                0x9999,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                &raw mut reply_len,
            )
        };
        assert_eq!(rc, MN_ENOSYS);
    }
}
