//! Stand-in `ntdll.so` for plain-Linux test programs (`vm/metal/wm/guest/stub-ntdll.c`).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_uint, c_void};
use core::ptr;

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: Guarded by `LOCK`.
unsafe impl<T> Sync for SyncCell<T> {}
impl<T> SyncCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }
    #[inline]
    fn get(&self) -> *mut T {
        self.0.get()
    }
}

struct EventList {
    events: [u64; 64],
    nevents: usize,
}

static LOCK: SyncCell<libc::pthread_mutex_t> = SyncCell::new(libc::PTHREAD_MUTEX_INITIALIZER);
static COND: SyncCell<libc::pthread_cond_t> = SyncCell::new(libc::PTHREAD_COND_INITIALIZER);
static EVENTS: SyncCell<EventList> = SyncCell::new(EventList {
    events: [0; 64],
    nevents: 0,
});

/// Records `handle` as signalled and wakes any [`mn_stub_signalled`] waiters.
///
/// # Safety
/// `prev_state` must be null or valid for writes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtSetEvent(handle: *mut c_void, prev_state: *mut c_int) -> c_uint {
    // SAFETY: Caller guarantees `prev_state` validity; `LOCK` guards `EVENTS`.
    unsafe {
        if !prev_state.is_null() {
            *prev_state = 0;
        }
        libc::pthread_mutex_lock(LOCK.get());
        let ev = &mut *EVENTS.get();
        if ev.nevents < ev.events.len() {
            ev.events[ev.nevents] = handle as usize as u64;
            ev.nevents += 1;
        }
        libc::pthread_cond_broadcast(COND.get());
        libc::pthread_mutex_unlock(LOCK.get());
    }
    0
}

/// No-op `NtClose` stub for plain-Linux test programs.
#[unsafe(no_mangle)]
pub extern "C" fn NtClose(_handle: *mut c_void) -> c_uint {
    0
}

/// Waits up to `timeout_ms` for `nt_event` to be signalled by [`NtSetEvent`].
#[unsafe(no_mangle)]
pub extern "C" fn mn_stub_signalled(nt_event: u64, timeout_ms: c_int) -> c_int {
    let mut end = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: Standard POSIX realtime clock and mutex/condvar wait.
    unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut end);
        end.tv_sec += (timeout_ms / 1000) as libc::time_t;
        end.tv_nsec += ((timeout_ms % 1000) as libc::c_long) * 1_000_000;
        if end.tv_nsec >= 1_000_000_000 {
            end.tv_sec += 1;
            end.tv_nsec -= 1_000_000_000;
        }
        libc::pthread_mutex_lock(LOCK.get());
        let mut found = 0;
        loop {
            let ev = &*EVENTS.get();
            for &val in &ev.events[..ev.nevents] {
                if val == nt_event {
                    found = 1;
                }
            }
            if found != 0
                || libc::pthread_cond_timedwait(COND.get(), LOCK.get(), &raw const end) != 0
            {
                break;
            }
        }
        libc::pthread_mutex_unlock(LOCK.get());
        found
    }
}

/// Allocates anonymous pages for `galloc`'s low-address test path.
///
/// # Safety
/// `addr` and `size` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtAllocateVirtualMemory(
    _process: *mut c_void,
    addr: *mut *mut c_void,
    _zero_bits: usize,
    size: *mut usize,
    _alloc_type: u32,
    _protect: u32,
) -> i32 {
    // SAFETY: Caller guarantees `addr` and `size` are valid.
    unsafe {
        let p = libc::mmap(
            ptr::null_mut(),
            *size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if p == libc::MAP_FAILED {
            return 0xC000_0017u32 as i32;
        }
        *addr = p;
        0
    }
}
