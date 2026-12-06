#![allow(non_snake_case)]

use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use libc::{c_int, c_void};

static HOOK: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[unsafe(no_mangle)]
pub extern "C" fn mn_ntdll_set_hook(h: Option<unsafe extern "C" fn(u64)>) {
    let ptr = match h {
        Some(f) => f as *mut c_void,
        None => ptr::null_mut(),
    };
    HOOK.store(ptr, Ordering::SeqCst);
}

/// # Safety
/// `prev_state` must be null or point to a valid writable `c_int`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NtSetEvent(handle: *mut c_void, prev_state: *mut c_int) -> u32 {
    let ptr = HOOK.load(Ordering::SeqCst);
    if !prev_state.is_null() {
        // SAFETY: Caller guarantees `prev_state` is valid for writes when non-null.
        unsafe {
            *prev_state = 0;
        }
    }
    if !ptr.is_null() {
        // SAFETY: `ptr` was stored from a valid `unsafe extern "C" fn(u64)` in `mn_ntdll_set_hook`.
        let h: unsafe extern "C" fn(u64) = unsafe { std::mem::transmute(ptr) };
        // SAFETY: `h` is a registered hook accepting `handle as usize as u64`.
        unsafe {
            h(handle as usize as u64);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static LAST_HANDLE: AtomicU64 = AtomicU64::new(0);
    static CALL_COUNT: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" fn record_hook(nt_event: u64) {
        LAST_HANDLE.store(nt_event, Ordering::SeqCst);
        CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn nt_set_event_hook_and_prev_state() {
        let _guard = TEST_LOCK.lock().unwrap();
        LAST_HANDLE.store(0, Ordering::SeqCst);
        CALL_COUNT.store(0, Ordering::SeqCst);

        mn_ntdll_set_hook(Some(record_hook));

        let mut prev: c_int = 42;
        let handle = 0x1234_5678_9abc_def0usize as *mut c_void;
        // SAFETY: `prev` is a valid stack `c_int`.
        let status = unsafe { NtSetEvent(handle, &mut prev) };
        assert_eq!(status, 0);
        assert_eq!(prev, 0);
        assert_eq!(LAST_HANDLE.load(Ordering::SeqCst), 0x1234_5678_9abc_def0);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);

        // Null `prev_state` must still succeed and invoke the hook.
        let handle2 = 0xfeed_faceusize as *mut c_void;
        // SAFETY: Null `prev_state` is explicitly supported.
        let status2 = unsafe { NtSetEvent(handle2, ptr::null_mut()) };
        assert_eq!(status2, 0);
        assert_eq!(LAST_HANDLE.load(Ordering::SeqCst), 0xfeed_face);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);

        // Clearing the hook stops invoking it while still zeroing `prev_state`.
        mn_ntdll_set_hook(None);
        prev = 99;
        // SAFETY: `prev` is a valid stack `c_int`.
        let status3 = unsafe { NtSetEvent(handle, &mut prev) };
        assert_eq!(status3, 0);
        assert_eq!(prev, 0);
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
    }
}
