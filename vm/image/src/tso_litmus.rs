use core::ffi::{c_char, c_int, c_void, CStr};
use core::sync::atomic::{compiler_fence, AtomicI32, AtomicIsize, Ordering};

#[repr(C, align(128))]
struct AlignedAtomic(AtomicIsize);

static DATA: AlignedAtomic = AlignedAtomic(AtomicIsize::new(0));
static FLAG: AlignedAtomic = AlignedAtomic(AtomicIsize::new(0));
static STOP: AtomicI32 = AtomicI32::new(0);

extern "C" fn writer(_arg: *mut c_void) -> *mut c_void {
    let mut i: isize = 1;
    loop {
        if STOP.load(Ordering::Relaxed) != 0 {
            break;
        }
        DATA.0.store(i, Ordering::Relaxed);
        compiler_fence(Ordering::Release);
        FLAG.0.store(i, Ordering::Relaxed);
        compiler_fence(Ordering::SeqCst);
        i = i.wrapping_add(1);
    }
    core::ptr::null_mut()
}

/// Parses a millisecond duration matching C `atol(argv[1])` semantics.
pub fn parse_ms(s: &str) -> i64 {
    let bytes = s.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let mut neg = false;
    if idx < bytes.len() {
        if bytes[idx] == b'-' {
            neg = true;
            idx += 1;
        } else if bytes[idx] == b'+' {
            idx += 1;
        }
    }
    let mut acc: i64 = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        let d = i64::from(bytes[idx] - b'0');
        acc = if neg {
            acc.saturating_mul(10).saturating_sub(d)
        } else {
            acc.saturating_mul(10).saturating_add(d)
        };
        idx += 1;
    }
    acc
}

#[allow(clippy::useless_conversion)]
fn elapsed_ms(start: &libc::timespec) -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid mutable `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    (i64::from(now.tv_sec) - i64::from(start.tv_sec)) * 1000
        + (i64::from(now.tv_nsec) - i64::from(start.tv_nsec)) / 1_000_000
}

pub unsafe fn mn_tso_litmus_main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    let ms = if argc > 1 && !argv.is_null() {
        // SAFETY: `argc > 1` guarantees `argv.add(1)` is within `argv`; caller guarantees NUL-terminated C string.
        let arg = unsafe { *argv.add(1) };
        if arg.is_null() {
            200
        } else {
            // SAFETY: `arg` is non-null and NUL-terminated.
            let s = unsafe { CStr::from_ptr(arg) }.to_string_lossy();
            parse_ms(&s)
        }
    } else {
        200
    };

    DATA.0.store(0, Ordering::Relaxed);
    FLAG.0.store(0, Ordering::Relaxed);
    STOP.store(0, Ordering::Relaxed);

    let mut t: libc::pthread_t = unsafe { core::mem::zeroed() };
    // SAFETY: `writer` matches `pthread_create` start_routine ABI; `t` is valid output storage.
    let rc = unsafe {
        libc::pthread_create(&raw mut t, core::ptr::null(), writer, core::ptr::null_mut())
    };
    if rc != 0 {
        eprintln!("tso-litmus: pthread_create failed: {rc}");
        return 1;
    }

    let mut start = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `start` is a valid mutable `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut start) };

    let mut bad: i64 = 0;
    let mut n: i64 = 0;
    loop {
        for _ in 0..4096 {
            let f = FLAG.0.load(Ordering::Relaxed);
            compiler_fence(Ordering::Acquire);
            let d = DATA.0.load(Ordering::Relaxed);
            compiler_fence(Ordering::Acquire);
            if d < f {
                bad += 1;
            }
            n += 1;
        }
        if elapsed_ms(&start) >= ms {
            break;
        }
    }

    STOP.store(1, Ordering::SeqCst);
    // SAFETY: `t` was created by `pthread_create` above and has not yet been joined.
    unsafe { libc::pthread_join(t, core::ptr::null_mut()) };
    println!("violations {bad} of {n}");
    if bad == 0 && n >= 1_000_000 {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ms_matches_atol() {
        assert_eq!(parse_ms("200"), 200);
        assert_eq!(parse_ms("  +500ms"), 500);
        assert_eq!(parse_ms(" -42"), -42);
        assert_eq!(parse_ms("0"), 0);
        assert_eq!(parse_ms("abc"), 0);
        assert_eq!(parse_ms(""), 0);
        assert_eq!(parse_ms("1000"), 1000);
    }
}
