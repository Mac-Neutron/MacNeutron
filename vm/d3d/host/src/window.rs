//! Guest window/display state and WSI hooks (`vm/d3d/host/window.c`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, transmute};
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::dispatch::mn_d3d_current_ctx;
use crate::types::{
    MnD3dAction, MnD3dDisplay, MnD3dMode, MnD3dWindow, WmtWsiDisplay, WmtWsiHooks, WmtWsiMode,
    WmtWsiWindow,
};

struct Win {
    ctx_id: u32,
    w: MnD3dWindow,
    seq: u64,
}

struct Displays {
    ctx_id: u32,
    seq: u64,
    data: Vec<u8>,
}

struct Actions {
    ctx_id: u32,
    v: Vec<MnD3dAction>,
}

#[derive(Default)]
struct WindowState {
    wins: Vec<Win>,
    disps: Vec<Displays>,
    acts: Vec<Actions>,
    seq: u64,
}

static STATE: Mutex<WindowState> = Mutex::new(WindowState {
    wins: Vec::new(),
    disps: Vec::new(),
    acts: Vec::new(),
    seq: 0,
});

static PLACE_FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[inline]
fn lock_state() -> MutexGuard<'static, WindowState> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn valid_displays(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    let count = u32::from_ne_bytes([data[0], data[1], data[2], data[3]]);
    let mut at = 8usize;
    for _ in 0..count {
        if data.len() - at < size_of::<MnD3dDisplay>() {
            return false;
        }
        // SAFETY: `data.len() - at >= size_of::<MnD3dDisplay>()` checked above.
        let d = unsafe { ptr::read_unaligned(data.as_ptr().add(at).cast::<MnD3dDisplay>()) };
        at += size_of::<MnD3dDisplay>();
        if d.modes == 0 || (data.len() - at) / size_of::<MnD3dMode>() < d.modes as usize {
            return false;
        }
        at += (d.modes as usize) * size_of::<MnD3dMode>();
    }
    true
}

fn find_window(state: &WindowState, ctx_id: u32, hwnd: u64) -> Option<&Win> {
    state
        .wins
        .iter()
        .filter(|k| (hwnd == 0 || k.w.hwnd == hwnd) && (ctx_id == 0 || k.ctx_id == ctx_id))
        .max_by_key(|k| k.seq)
}

fn display_at(state: &WindowState, ctx_id: u32, index: u32) -> Option<(&[u8], MnD3dDisplay)> {
    let k = if ctx_id != 0 {
        state.disps.iter().find(|j| j.ctx_id == ctx_id)?
    } else {
        state.disps.iter().max_by_key(|j| j.seq)?
    };
    let count = u32::from_ne_bytes([k.data[0], k.data[1], k.data[2], k.data[3]]);
    let mut at = 8usize;
    for i in 0..count {
        // SAFETY: `k.data` was validated by `valid_displays`.
        let d = unsafe { ptr::read_unaligned(k.data.as_ptr().add(at).cast::<MnD3dDisplay>()) };
        if i == index {
            return Some((&k.data[at..], d));
        }
        at += size_of::<MnD3dDisplay>() + (d.modes as usize) * size_of::<MnD3dMode>();
    }
    None
}

/// Records the guest's latest state for `(ctx_id, w.hwnd)` and updates host window placement.
///
/// # Safety
/// `w` must point to a valid `MnD3dWindow`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_window_set(ctx_id: u32, w: *const MnD3dWindow) -> c_int {
    if w.is_null() {
        return -1;
    }
    // SAFETY: Caller guarantees `w` points to a readable `MnD3dWindow`.
    let w_val = unsafe { *w };
    {
        let mut state = lock_state();
        state.seq += 1;
        let seq = state.seq;
        if let Some(existing) = state
            .wins
            .iter_mut()
            .find(|k| k.ctx_id == ctx_id && k.w.hwnd == w_val.hwnd)
        {
            existing.w = w_val;
            existing.seq = seq;
        } else {
            state.wins.push(Win {
                ctx_id,
                w: w_val,
                seq,
            });
        }
    }

    let mut place = PLACE_FN.load(Ordering::Acquire);
    if place.is_null() {
        // SAFETY: `RTLD_DEFAULT` and static NUL-terminated symbol name are valid for `dlsym`.
        place = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mn_window_place".as_ptr()) };
        if !place.is_null() {
            PLACE_FN.store(place, Ordering::Release);
        }
    }
    if !place.is_null() && (w_val.flags & 1) == 0 {
        // SAFETY: `mn_window_place` matches `fn(u64, i32, i32, u32, u32, u32, u32)`.
        let f: unsafe extern "C" fn(u64, i32, i32, u32, u32, u32, u32) =
            unsafe { transmute(place) };
        // SAFETY: Calling resolved `mn_window_place` with `w_val` geometry.
        unsafe {
            f(
                w_val.hwnd,
                w_val.x,
                w_val.y,
                w_val.width,
                w_val.height,
                w_val.monitor_width,
                w_val.monitor_height,
            );
        }
    }
    0
}

/// Copies `ctx_id`'s latest window state for `hwnd` into `*out` (`1` if found, `0` otherwise).
///
/// # Safety
/// `out` must be null or point to a writable `MnD3dWindow`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_window_of(ctx_id: u32, hwnd: u64, out: *mut MnD3dWindow) -> c_int {
    if out.is_null() {
        return 0;
    }
    let state = lock_state();
    let Some(k) = find_window(&state, ctx_id, hwnd) else {
        return 0;
    };
    // SAFETY: Caller guarantees `out` is writable.
    unsafe { *out = k.w };
    1
}

/// Stores validated display/mode enumeration data for `ctx_id` (`0` on success, `-1` if malformed).
///
/// # Safety
/// `p` must be readable for `len` bytes when `len > 0`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_displays_set(ctx_id: u32, p: *const c_void, len: u32) -> c_int {
    if p.is_null() {
        return -1;
    }
    // SAFETY: Caller guarantees `p` is readable for `len` bytes.
    let data = unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) };
    if !valid_displays(data) {
        return -1;
    }
    let copy = data.to_vec();
    let mut state = lock_state();
    state.seq += 1;
    let seq = state.seq;
    if let Some(existing) = state.disps.iter_mut().find(|k| k.ctx_id == ctx_id) {
        existing.data = copy;
        existing.seq = seq;
    } else {
        state.disps.push(Displays {
            ctx_id,
            seq,
            data: copy,
        });
    }
    0
}

/// Drains queued WSI actions for `ctx_id` into `out` (up to `cap` bytes), returning bytes written.
///
/// # Safety
/// `out` must be writable for `cap` bytes when `cap >= size_of::<MnD3dAction>()`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_actions_take(ctx_id: u32, out: *mut c_void, cap: u32) -> u32 {
    if out.is_null() {
        return 0;
    }
    let mut state = lock_state();
    let max_n = (cap as usize) / size_of::<MnD3dAction>();
    let mut n = 0usize;
    for k in &mut state.acts {
        if k.ctx_id == ctx_id {
            n = k.v.len().min(max_n);
            if n > 0 {
                // SAFETY: `out` has room for `n * size_of::<MnD3dAction>() <= cap` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(k.v.as_ptr(), out.cast::<MnD3dAction>(), n);
                }
            }
            k.v.clear();
        }
    }
    (n * size_of::<MnD3dAction>()) as u32
}

/// Frees all window, display, and action state belonging to `ctx_id`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_windows_end(ctx_id: u32) {
    let mut state = lock_state();
    state.acts.retain(|k| k.ctx_id != ctx_id);
    state.wins.retain(|k| k.ctx_id != ctx_id);
    state.disps.retain(|k| k.ctx_id != ctx_id);
}

unsafe extern "C" fn hook_window(hwnd: u64, out: *mut WmtWsiWindow) -> c_int {
    if out.is_null() {
        return 0;
    }
    let mut w = MnD3dWindow::default();
    // SAFETY: `w` is a valid stack `MnD3dWindow`.
    if unsafe { mn_d3d_window_of(mn_d3d_current_ctx(), hwnd, &raw mut w) } == 0 {
        return 0;
    }
    // SAFETY: Caller guarantees `out` is writable.
    unsafe {
        *out = WmtWsiWindow {
            monitor: w.monitor,
            width: w.width,
            height: w.height,
            flags: w.flags,
        };
    }
    1
}

unsafe extern "C" fn hook_display(index: u32, out: *mut WmtWsiDisplay) -> c_int {
    if out.is_null() {
        return 0;
    }
    let ctx_id = mn_d3d_current_ctx();
    let state = lock_state();
    let Some((_, d)) = display_at(&state, ctx_id, index) else {
        return 0;
    };
    // SAFETY: Caller guarantees `out` is writable.
    unsafe {
        *out = WmtWsiDisplay {
            monitor: d.monitor,
            left: d.left,
            top: d.top,
            right: d.right,
            bottom: d.bottom,
            name: d.name,
        };
    }
    1
}

unsafe extern "C" fn hook_mode(monitor: u64, index: u32, out: *mut WmtWsiMode) -> c_int {
    if out.is_null() {
        return 0;
    }
    let ctx_id = mn_d3d_current_ctx();
    let state = lock_state();
    for i in 0.. {
        let Some((slice, d)) = display_at(&state, ctx_id, i) else {
            break;
        };
        if d.monitor == monitor {
            if index < d.modes {
                let off = size_of::<MnD3dDisplay>() + (index as usize) * size_of::<MnD3dMode>();
                // SAFETY: `slice` holds `MnD3dDisplay` followed by `d.modes` `MnD3dMode` entries.
                let m = unsafe { ptr::read_unaligned(slice.as_ptr().add(off).cast::<MnD3dMode>()) };
                // SAFETY: Caller guarantees `out` is writable.
                unsafe {
                    *out = WmtWsiMode {
                        width: m.width,
                        height: m.height,
                        refresh_num: m.refresh_num,
                        refresh_den: m.refresh_den,
                    };
                }
                return 1;
            }
            break;
        }
    }
    0
}

unsafe extern "C" fn hook_action(a: *const MnD3dAction) {
    if a.is_null() {
        return;
    }
    let ctx_id = mn_d3d_current_ctx();
    if ctx_id == 0 {
        return;
    }
    // SAFETY: Caller guarantees `a` is a valid `MnD3dAction`.
    let action = unsafe { *a };
    let mut state = lock_state();
    if let Some(existing) = state.acts.iter_mut().find(|k| k.ctx_id == ctx_id) {
        existing.v.push(action);
    } else {
        state.acts.push(Actions {
            ctx_id,
            v: vec![action],
        });
    }
}

static WSI_HOOKS: WmtWsiHooks = WmtWsiHooks {
    window: Some(hook_window),
    display: Some(hook_display),
    mode: Some(hook_mode),
    action: Some(hook_action),
};

/// Registers our WSI hooks table with native winemetal (`WMTSetWsiHooks`).
///
/// # Safety
/// `set` must be a valid function pointer accepting `*const WmtWsiHooks`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_wsi_hooks(set: Option<unsafe extern "C" fn(*const c_void)>) {
    if let Some(f) = set {
        // SAFETY: `WSI_HOOKS` is static and lives for the process lifetime.
        unsafe { f((&raw const WSI_HOOKS).cast::<c_void>()) };
    }
}

#[cfg(test)]
mod tests;
