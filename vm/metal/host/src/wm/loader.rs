//! Dynamic loader for the host-side `ntdll.so` stand-in and `winemetal.so`
//! (`vm/metal/wm/host/loader.c`).

use core::ffi::{c_char, c_int, c_void, CStr};
use core::mem::transmute;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, Ordering};
use std::ffi::CString;

use super::types::{WmUnixFn, MN_WM_SLOTS};

pub type EventHookFn = unsafe extern "C" fn(nt_event: u64);
type SetHookFn = unsafe extern "C" fn(hook: Option<EventHookFn>);

#[allow(non_upper_case_globals)]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static mn_wm_funcs: AtomicPtr<Option<WmUnixFn>> = AtomicPtr::new(ptr::null_mut());

#[allow(non_upper_case_globals)]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static mn_wm_is_real: AtomicI32 = AtomicI32::new(0);

static SET_HOOK: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

fn dlerror_string() -> String {
    // SAFETY: `dlerror()` returns null or a thread-local C string describing the last dlopen/dlsym error.
    let err = unsafe { libc::dlerror() };
    if err.is_null() {
        "unknown dlopen error".to_owned()
    } else {
        // SAFETY: `err` is non-null and NUL-terminated per POSIX `dlerror`.
        unsafe { CStr::from_ptr(err) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Returns the loaded `winemetal.so` Unix-call slot function, if present and within bounds.
pub(crate) fn wm_func(slot: usize) -> Option<WmUnixFn> {
    if slot >= MN_WM_SLOTS {
        return None;
    }
    let base = mn_wm_funcs.load(Ordering::Acquire);
    if base.is_null() {
        return None;
    }
    // SAFETY: `base` points to the `__wine_unix_call_funcs[MN_WM_SLOTS]` table; `slot < MN_WM_SLOTS`.
    unsafe { *base.add(slot) }
}

/// Loads `dir/ntdll.so` and `dir/winemetal.so` and binds `mn_wm_funcs` and `mn_ntdll_set_hook`.
///
/// Returns `0` on success or `-1` with the error printed to `stderr`.
///
/// # Safety
/// `dir` must be a valid NUL-terminated C string path.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_load(dir: *const c_char) -> c_int {
    if dir.is_null() {
        eprintln!("mn_wm_load: null directory");
        return -1;
    }
    // SAFETY: Caller guarantees `dir` is a valid NUL-terminated C string.
    let dir_str = unsafe { CStr::from_ptr(dir) }.to_string_lossy();
    let Ok(nt_path) = CString::new(format!("{dir_str}/ntdll.so")) else {
        eprintln!("mn_wm_load: invalid path");
        return -1;
    };
    let Ok(wm_path) = CString::new(format!("{dir_str}/winemetal.so")) else {
        eprintln!("mn_wm_load: invalid path");
        return -1;
    };

    // SAFETY: `nt_path` is a valid NUL-terminated path; `RTLD_NOW | RTLD_LOCAL` loads symbols locally.
    let nt = unsafe { libc::dlopen(nt_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if nt.is_null() {
        eprintln!("mn_wm_load: {}", dlerror_string());
        return -1;
    }

    // SAFETY: `wm_path` is a valid NUL-terminated path; `ntdll.so` is already loaded first for `@rpath`.
    let wm = unsafe { libc::dlopen(wm_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if wm.is_null() {
        eprintln!("mn_wm_load: {}", dlerror_string());
        return -1;
    }

    // SAFETY: `nt` and `wm` are valid `dlopen` handles and symbol names are static C strings.
    let set_hook = unsafe { libc::dlsym(nt, c"mn_ntdll_set_hook".as_ptr()) };
    // SAFETY: `wm` is a valid `dlopen` handle and symbol name is a static C string.
    let funcs = unsafe { libc::dlsym(wm, c"__wine_unix_call_funcs".as_ptr()) };
    if !set_hook.is_null() && !funcs.is_null() {
        SET_HOOK.store(set_hook, Ordering::Release);
        mn_wm_funcs.store(funcs.cast::<Option<WmUnixFn>>(), Ordering::Release);
        mn_wm_is_real.store(1, Ordering::Release);
        return 0;
    }

    eprintln!("mn_wm_load: {dir_str} lacks mn_ntdll_set_hook or __wine_unix_call_funcs");
    -1
}

/// Registers `hook` as the stand-in `NtSetEvent` callback if `ntdll.so` was loaded.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_wm_set_event_hook(hook: Option<EventHookFn>) {
    let ptr = SET_HOOK.load(Ordering::Acquire);
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ptr` was resolved from `mn_ntdll_set_hook` with signature `SetHookFn`.
    let f: SetHookFn = unsafe { transmute(ptr) };
    // SAFETY: Calling `mn_ntdll_set_hook` with `hook`.
    unsafe { f(hook) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_rejects_null_and_missing_dir() {
        let _guard = super::super::tests::test_lock();
        // SAFETY: Null pointer is explicitly handled.
        assert_eq!(unsafe { mn_wm_load(ptr::null()) }, -1);
        let missing = c"/nonexistent/macneutron/winemetal/dir";
        // SAFETY: Valid static C string.
        assert_eq!(unsafe { mn_wm_load(missing.as_ptr()) }, -1);
        // Safe to call when no `ntdll.so` is loaded.
        mn_wm_set_event_hook(None);
    }

    #[test]
    fn wm_func_table_lookup_and_bounds() {
        let _guard = super::super::tests::test_lock();

        unsafe extern "C-unwind" fn dummy_slot(
            _params: *mut c_void,
        ) -> super::super::types::NtStatus {
            42
        }

        let prev_funcs = mn_wm_funcs.load(Ordering::Acquire);
        let mut table: [Option<WmUnixFn>; MN_WM_SLOTS] = [None; MN_WM_SLOTS];
        table[5] = Some(dummy_slot);
        mn_wm_funcs.store(table.as_mut_ptr(), Ordering::Release);

        assert!(wm_func(0).is_none());
        let f = wm_func(5).expect("slot 5 should be present");
        // SAFETY: `dummy_slot` ignores null params.
        assert_eq!(unsafe { f(ptr::null_mut()) }, 42);
        assert!(wm_func(MN_WM_SLOTS).is_none());

        mn_wm_funcs.store(prev_funcs, Ordering::Release);
    }
}
