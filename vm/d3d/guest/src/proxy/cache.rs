//! Cached D3D12/DXGI answers, fence mirrors, and swapchain/WSI state.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::wsi::DxmtWindowState;

use super::registry::MnObj;
use super::{
    cb_com_addref, cb_com_release, cb_d3d_call, now_us, MnD3dAction, MnD3dActionsArgs,
    MnD3dDisplaysArgs, MnD3dWindow, MnProxy, SendPtr, DXGI_MAX_SWAP_CHAIN_BUFFERS,
    DXGI_PRESENT_TEST, DXGI_STATUS_OCCLUDED, E_INVALIDARG, E_POINTER, MN_D3D_OP_ACTIONS,
    MN_D3D_OP_DISPLAYS, MN_D3D_OP_WINDOW, MN_PROXY_MAGIC, S_OK,
};

static PRESENTS: AtomicU64 = AtomicU64::new(0);

const D3D12_SLOW_PRESENT_US: u64 = 4_000;
const D3D12_FAST_PRESENT_US: u64 = 3_500;
const D3D12_FLOOD_APP_GAP_US: u64 = 2_500;
const D3D12_WAITABLE_FLOOD_GAP_US: u64 = 1_000;
const D3D12_THROTTLE_STREAK: u32 = 2;
const D3D12_RECOVER_STREAK: u32 = 60;
const D3D12_MAX_BACKOFF: u64 = 1;

static D3D12_SLOW_STREAK: AtomicU32 = AtomicU32::new(0);
static D3D12_FAST_STREAK: AtomicU32 = AtomicU32::new(0);
static D3D12_BACKOFF: AtomicU64 = AtomicU64::new(0);
static D3D12_PRESENT_ENTER_US: AtomicU64 = AtomicU64::new(0);
static D3D12_PRESENT_EXIT_US: AtomicU64 = AtomicU64::new(0);
static D3D12_HAD_QUEUE_WORK: AtomicU32 = AtomicU32::new(0);
static D3D12_GAMEPLAY_CADENCE: AtomicU32 = AtomicU32::new(0);

fn reset_present_backoff() {
    D3D12_SLOW_STREAK.store(0, Ordering::Release);
    D3D12_FAST_STREAK.store(0, Ordering::Release);
    D3D12_BACKOFF.store(0, Ordering::Release);
}

fn reset_swapchain_pacing_state() {
    reset_present_backoff();
    D3D12_PRESENT_ENTER_US.store(0, Ordering::Release);
    D3D12_PRESENT_EXIT_US.store(0, Ordering::Release);
    D3D12_HAD_QUEUE_WORK.store(0, Ordering::Release);
    D3D12_GAMEPLAY_CADENCE.store(0, Ordering::Release);
}

fn current_app_gap_us() -> u64 {
    let prev_exit = D3D12_PRESENT_EXIT_US.load(Ordering::Acquire);
    let enter = D3D12_PRESENT_ENTER_US.load(Ordering::Acquire);
    if prev_exit != 0 && enter > prev_exit {
        enter - prev_exit
    } else {
        0
    }
}

/// Returns the global non-test present counter used for dynamic piece refill pacing.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_presents_count() -> u64 {
    PRESENTS.load(Ordering::Acquire)
}

/// Increments the global present counter unless `DXGI_PRESENT_TEST` is set.
/// Also records guest `Present()` entry timestamp, resets latched `D3D12_BACKOFF` and arms
/// `D3D12_GAMEPLAY_CADENCE = 2` when the inter-present application gap matches gameplay
/// cadence (`>= 2.5 ms`), or decrements `D3D12_GAMEPLAY_CADENCE` by 1 on `< 2.5 ms` re-entry.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_note_present(flags: u32) {
    if (flags & DXGI_PRESENT_TEST) == 0 {
        PRESENTS.fetch_add(1, Ordering::Release);
        let now = now_us();
        D3D12_PRESENT_ENTER_US.store(now, Ordering::Release);
        let prev_exit = D3D12_PRESENT_EXIT_US.load(Ordering::Acquire);
        if prev_exit != 0 {
            if now.saturating_sub(prev_exit) >= D3D12_FLOOD_APP_GAP_US {
                reset_present_backoff();
                D3D12_GAMEPLAY_CADENCE.store(2, Ordering::Release);
            } else {
                let _ = D3D12_GAMEPLAY_CADENCE
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |c| Some(c.saturating_sub(1)));
            }
        }
    }
}

/// Marks that D3D12 GPU work (`ID3D12CommandQueue::ExecuteCommandLists`) was submitted
/// prior to the next swapchain `Present()`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_note_queue_execute() {
    D3D12_HAD_QUEUE_WORK.store(1, Ordering::Release);
}

/// Returns the maximum unshown drawables permitted ahead of a guest present.
///
/// Gameplay (`waitable_paced` with queue work or `>= 1.0 ms` inter-present gap, or active
/// `D3D12_GAMEPLAY_CADENCE != 0`) uses the full drawable budget (`max_unshown = 2` on a
/// 3-drawable `CAMetalLayer`). Cold-start or synthetic tight-loop floods (`< 2.5 ms`
/// non-waitable or `< 1.0 ms` zero-work waitable) start at `default_max_unshown - 1` (`1` when
/// `default_max_unshown >= 2`), step `D3D12_BACKOFF` to `D3D12_MAX_BACKOFF` (`1`, throttling
/// `max_unshown` down to `0`) on 2 consecutive slow presents, and recover `1 -> 0` after 60
/// consecutive fast presents (or clear immediately at gameplay cadence).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_max_unshown_drawables(
    default_max_unshown: u64,
    is_d3d12: u8,
    waitable_paced: u8,
) -> u64 {
    if is_d3d12 == 0 {
        default_max_unshown
    } else if (waitable_paced != 0 && D3D12_HAD_QUEUE_WORK.load(Ordering::Acquire) != 0)
        || (waitable_paced != 0 && current_app_gap_us() >= D3D12_WAITABLE_FLOOD_GAP_US)
        || D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire) != 0
    {
        default_max_unshown
    } else {
        let flood_base = if default_max_unshown >= 2 {
            default_max_unshown - 1
        } else {
            default_max_unshown
        };
        flood_base.saturating_sub(D3D12_BACKOFF.load(Ordering::Acquire).min(1))
    }
}

/// Tracks host-side D3D12 present latency and adjusts adaptive drawable backoff, stepping
/// backoff up on consecutive slow queued presents and recovering on sustained fast presents.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_record_present_latency(
    host_us: u64,
    had_unshown: u8,
    is_d3d12: u8,
    waitable_paced: u8,
    minimised: u8,
    flags: u32,
) {
    record_present_latency_at(
        host_us,
        now_us(),
        had_unshown,
        is_d3d12,
        waitable_paced,
        minimised,
        flags,
    )
}

/// G8: internal variant taking the caller-supplied `now` — the present path reads the clock
/// once and reuses it for both `host_us` and the exit timestamp (the ns-level difference is
/// immaterial to the µs-granularity gap math). Also makes the cadence/gap logic deterministically
/// testable, which the internal clock read prevented.
pub(crate) fn record_present_latency_at(
    host_us: u64,
    now: u64,
    had_unshown: u8,
    is_d3d12: u8,
    waitable_paced: u8,
    minimised: u8,
    flags: u32,
) {
    if is_d3d12 == 0 || minimised != 0 || (flags & DXGI_PRESENT_TEST) != 0 {
        return;
    }
    let had_queue_work = D3D12_HAD_QUEUE_WORK.swap(0, Ordering::AcqRel) != 0;
    let prev_exit = D3D12_PRESENT_EXIT_US.swap(now, Ordering::AcqRel);
    let enter = D3D12_PRESENT_ENTER_US.load(Ordering::Acquire);
    let app_gap_us = if prev_exit != 0 && enter > prev_exit {
        enter - prev_exit
    } else {
        0
    };
    let flood_gap_us = if waitable_paced != 0 {
        D3D12_WAITABLE_FLOOD_GAP_US
    } else {
        D3D12_FLOOD_APP_GAP_US
    };
    if (waitable_paced != 0 && had_queue_work) || app_gap_us >= flood_gap_us {
        reset_present_backoff();
        D3D12_GAMEPLAY_CADENCE.store(2, Ordering::Release);
        return;
    }
    if host_us > D3D12_SLOW_PRESENT_US {
        if had_unshown == 0 {
            return;
        }
        D3D12_FAST_STREAK.store(0, Ordering::Release);
        let streak = D3D12_SLOW_STREAK.fetch_add(1, Ordering::AcqRel) + 1;
        if streak >= D3D12_THROTTLE_STREAK {
            D3D12_SLOW_STREAK.store(0, Ordering::Release);
            D3D12_BACKOFF.store(D3D12_MAX_BACKOFF, Ordering::Release);
        }
    } else {
        D3D12_SLOW_STREAK.store(0, Ordering::Release);
        if host_us <= D3D12_FAST_PRESENT_US && D3D12_BACKOFF.load(Ordering::Acquire) > 0 {
            let fast = D3D12_FAST_STREAK.fetch_add(1, Ordering::AcqRel) + 1;
            if fast >= D3D12_RECOVER_STREAK {
                D3D12_FAST_STREAK.store(0, Ordering::Release);
                let _ = D3D12_BACKOFF.try_update(Ordering::AcqRel, Ordering::Acquire, |b| {
                    Some(b.saturating_sub(1))
                });
            }
        } else if host_us > D3D12_FAST_PRESENT_US {
            let _ = D3D12_FAST_STREAK.try_update(Ordering::AcqRel, Ordering::Acquire, |s| {
                Some(s.saturating_sub(1))
            });
        }
    }
}

/// Returns `1` and writes cached timestamp frequency into `*out` if known.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_frequency_get(proxy: *mut MnProxy, out: *mut u64) -> u8 {
    if proxy.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: lock-free write-once cache; `Acquire` pairs with the `Release` store in `_set`.
    let freq = o.frequency.load(Ordering::Acquire);
    if freq != 0 {
        // SAFETY: [Category 3/6 — Dereference] `out` is non-null and writable.
        unsafe { *out = freq };
        1
    } else {
        0
    }
}

/// Caches timestamp frequency on `proxy`'s `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_frequency_set(proxy: *mut MnProxy, freq: u64) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: last-write-wins, same semantics as the old mutex-protected store.
    o.frequency.store(freq, Ordering::Release);
}

/// Returns `1` and copies the cached 56-byte `D3D12_RESOURCE_DESC` into `out_desc` if known.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_desc` must be writable for 56 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_resource_desc_get(
    proxy: *mut MnProxy,
    out_desc: *mut c_void,
) -> u8 {
    if proxy.is_null() || out_desc.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: `OnceLock::get` yields a reference valid for `obj`'s lifetime — no lock needed.
    if let Some(d) = o.desc12.get() {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `out_desc` is writable for 56 bytes.
        unsafe {
            ptr::copy_nonoverlapping(d.as_ptr(), out_desc.cast::<u8>(), 56);
        }
        1
    } else {
        0
    }
}

/// Caches a 56-byte `D3D12_RESOURCE_DESC` on `proxy`'s `MnObj` (from a `GetDesc` miss).
/// Leaves `desc12_1_known` untouched because `D3D12_RESOURCE_DESC` lacks `SamplerFeedbackMipRegion`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `desc` must be readable for 56 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_resource_desc_set(proxy: *mut MnProxy, desc: *const c_void) {
    if proxy.is_null() || desc.is_null() {
        return;
    }
    let mut buf = [0u8; 56];
    // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 56 bytes.
    unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf.as_mut_ptr(), 56) };
    let dim = u32::from_ne_bytes(buf[0..4].try_into().unwrap());
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    if dim != 1 {
        o.gpu_va.store(u64::MAX, Ordering::Release);
    }
    // G10: write-once — first `set` wins; later sets carry the same immutable desc.
    let _ = o.desc12.set(buf);
}

/// Returns `1` and copies the cached 64-byte `D3D12_RESOURCE_DESC1` into `out_desc` if known.
///
/// Layout (verified against `d3d12.h`): bytes `0..52` match `D3D12_RESOURCE_DESC`, and
/// `SamplerFeedbackMipRegion` (`D3D12_MIP_REGION`, 12 bytes, align 4) sits at bytes `52..64`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_desc` must be writable for 64 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_resource_desc1_get(
    proxy: *mut MnProxy,
    out_desc: *mut c_void,
) -> u8 {
    if proxy.is_null() || out_desc.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: `OnceLock::get` yields a reference valid for `obj`'s lifetime — no lock needed.
    if let Some(d) = o.desc12_1.get() {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `out_desc` is writable for 64 bytes.
        unsafe {
            ptr::copy_nonoverlapping(d.as_ptr(), out_desc.cast::<u8>(), 64);
        }
        1
    } else {
        0
    }
}

/// Caches a 64-byte `D3D12_RESOURCE_DESC1` on `proxy`'s `MnObj` (from a `GetDesc1` miss)
/// and unconditionally populates the 56-byte `desc12` prefix (`0..52`, zeroing tail padding `52..56`).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `desc` must be readable for 64 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_resource_desc1_set(proxy: *mut MnProxy, desc: *const c_void) {
    if proxy.is_null() || desc.is_null() {
        return;
    }
    let mut buf64 = [0u8; 64];
    // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 64 bytes.
    unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf64.as_mut_ptr(), 64) };
    let mut buf56 = [0u8; 56];
    buf56[..52].copy_from_slice(&buf64[..52]);
    let dim = u32::from_ne_bytes(buf56[0..4].try_into().unwrap());
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    if dim != 1 {
        o.gpu_va.store(u64::MAX, Ordering::Release);
    }
    // G10: write-once; a concurrent `resource_desc_set` may already hold an identical
    // `desc12` (padding bytes 52..56 are never read), so a failed `set` is harmless.
    let _ = o.desc12_1.set(buf64);
    let _ = o.desc12.set(buf56);
}

fn normalize_resource_desc_prefix(buf: &mut [u8]) {
    // D3D12_RESOURCE_DESC / D3D12_RESOURCE_DESC1 share identical field offsets across 0..52:
    //   0..4:   Dimension (u32)
    //   8..16:  Alignment (u64)
    //   16..24: Width (u64)
    //   24..28: Height (u32)
    //   28..30: DepthOrArraySize (u16)
    //   30..32: MipLevels (u16)
    //   36..40: SampleDesc.Count (u32)
    let dim = u32::from_ne_bytes(buf[0..4].try_into().unwrap());
    let alignment = u64::from_ne_bytes(buf[8..16].try_into().unwrap());
    let width = u64::from_ne_bytes(buf[16..24].try_into().unwrap());
    let height = u32::from_ne_bytes(buf[24..28].try_into().unwrap());
    let depth_or_array = u16::from_ne_bytes(buf[28..30].try_into().unwrap());
    let mip_levels = u16::from_ne_bytes(buf[30..32].try_into().unwrap());
    let sample_count = u32::from_ne_bytes(buf[36..40].try_into().unwrap());

    if alignment == 0 {
        let resolved_align: u64 = if dim != 1 && sample_count > 1 {
            4 * 1024 * 1024 // D3D12_DEFAULT_MSAA_RESOURCE_PLACEMENT_ALIGNMENT
        } else {
            65_536 // D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT
        };
        buf[8..16].copy_from_slice(&resolved_align.to_ne_bytes());
    }
    if mip_levels == 0 && dim != 1 {
        let max_dim = match dim {
            2 => width,
            3 => width.max(u64::from(height)),
            4 => width.max(u64::from(height)).max(u64::from(depth_or_array)),
            _ => 1,
        };
        let resolved_mips = (64 - max_dim.max(1).leading_zeros()) as u16;
        buf[30..32].copy_from_slice(&resolved_mips.to_ne_bytes());
    }
}

/// Caches both `desc12` and `desc12_1` on `proxy`'s `MnObj` from a `Create*Resource*` call.
///
/// When `is_desc1 == 0`, reads a 56-byte `D3D12_RESOURCE_DESC` and zeroes `SamplerFeedbackMipRegion`
/// (`52..64`) in `desc12_1`. When `is_desc1 != 0`, reads a 64-byte `D3D12_RESOURCE_DESC1` and
/// preserves `SamplerFeedbackMipRegion` (`52..64`) while copying `0..52` into `desc12`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `desc` must be readable for 56 (or 64 when `is_desc1 != 0`) bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_resource_desc_set_from_create(
    proxy: *mut MnProxy,
    desc: *const c_void,
    is_desc1: u8,
) {
    if proxy.is_null() || desc.is_null() {
        return;
    }
    let mut buf64 = [0u8; 64];
    if is_desc1 != 0 {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 64 bytes.
        unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf64.as_mut_ptr(), 64) };
    } else {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 56 bytes.
        unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf64.as_mut_ptr(), 52) };
    }
    normalize_resource_desc_prefix(&mut buf64[..52]);
    let mut buf56 = [0u8; 56];
    buf56[..52].copy_from_slice(&buf64[..52]);
    let dim = u32::from_ne_bytes(buf56[0..4].try_into().unwrap());
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    if dim != 1 {
        o.gpu_va.store(u64::MAX, Ordering::Release);
    }
    // G10: write-once — creation-time descs are immutable, first `set` wins.
    let _ = o.desc12.set(buf56);
    let _ = o.desc12_1.set(buf64);
}

/// Copies the cached 16-byte `D3D12_DESCRIPTOR_HEAP_DESC` into `out_desc` if known (`1`), else `0`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_desc` must be writable for 16 bytes.
#[allow(dead_code)]
pub(crate) unsafe fn mn_proxy_heap_desc_get(proxy: *mut MnProxy, out_desc: *mut c_void) -> u8 {
    if proxy.is_null() || out_desc.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: `OnceLock::get` yields a reference valid for `obj`'s lifetime — no lock needed.
    if let Some(d) = o.heap_desc12.get() {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `out_desc` is writable for 16 bytes.
        unsafe {
            ptr::copy_nonoverlapping(d.as_ptr(), out_desc.cast::<u8>(), 16);
        }
        1
    } else {
        0
    }
}

/// Caches a 16-byte `D3D12_DESCRIPTOR_HEAP_DESC` on `proxy`'s `MnObj`, zeroing `NodeMask` (`12..16`).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `desc` must be readable for 16 bytes.
#[allow(dead_code)]
pub(crate) unsafe fn mn_proxy_heap_desc_set(proxy: *mut MnProxy, desc: *const c_void) {
    if proxy.is_null() || desc.is_null() {
        return;
    }
    let mut buf = [0u8; 16];
    // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 16 bytes.
    unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf.as_mut_ptr(), 16) };
    buf[12..16].fill(0);
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: write-once — first `set` wins.
    let _ = o.heap_desc12.set(buf);
}

/// Copies the cached 56-byte `MTL_TEMPORAL_SCALER_D3D12_DESC` into `out_desc` if known (`1`), else `0`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_desc` must be writable for 56 bytes.
#[allow(dead_code)]
pub(crate) unsafe fn mn_proxy_scaler_desc_get(proxy: *mut MnProxy, out_desc: *mut c_void) -> u8 {
    if proxy.is_null() || out_desc.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: `OnceLock::get` yields a reference valid for `obj`'s lifetime — no lock needed.
    if let Some(d) = o.scaler_desc.get() {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `out_desc` is writable for 56 bytes.
        unsafe {
            ptr::copy_nonoverlapping(d.as_ptr(), out_desc.cast::<u8>(), 56);
        }
        1
    } else {
        0
    }
}

/// Caches a 56-byte `MTL_TEMPORAL_SCALER_D3D12_DESC` on `proxy`'s `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `desc` must be readable for 56 bytes.
#[allow(dead_code)]
pub(crate) unsafe fn mn_proxy_scaler_desc_set(proxy: *mut MnProxy, desc: *const c_void) {
    if proxy.is_null() || desc.is_null() {
        return;
    }
    let mut buf = [0u8; 56];
    // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 56 bytes.
    unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf.as_mut_ptr(), 56) };
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: write-once — first `set` wins.
    let _ = o.scaler_desc.set(buf);
}

/// Returns `1` and copies the cached 16-byte `D3D12_COMMAND_QUEUE_DESC` into `out_desc` if known.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_desc` must be writable for 16 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_queue_desc_get(proxy: *mut MnProxy, out_desc: *mut c_void) -> u8 {
    if proxy.is_null() || out_desc.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: `OnceLock::get` yields a reference valid for `obj`'s lifetime — no lock needed.
    if let Some(d) = o.queue_desc12.get() {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `out_desc` is writable for 16 bytes.
        unsafe {
            ptr::copy_nonoverlapping(d.as_ptr(), out_desc.cast::<u8>(), 16);
        }
        1
    } else {
        0
    }
}

/// Caches a 16-byte `D3D12_COMMAND_QUEUE_DESC` on `proxy`'s `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `desc` must be readable for 16 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_queue_desc_set(proxy: *mut MnProxy, desc: *const c_void) {
    if proxy.is_null() || desc.is_null() {
        return;
    }
    let mut buf = [0u8; 16];
    // SAFETY: [Category 3/10 — Copy] Caller guarantees `desc` is readable for 16 bytes.
    unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf.as_mut_ptr(), 16) };
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // G10: write-once — first `set` wins.
    let _ = o.queue_desc12.set(buf);
}

/// Checks the 100ms-cached `DXGI_QUERY_VIDEO_MEMORY_INFO` (32 bytes) for `node == 0` and `group < 2`.
/// Always writes current timestamp to `*out_now` if non-null.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_info` must be writable for 32 bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_video_memory_get(
    proxy: *mut MnProxy,
    node: u32,
    group: u32,
    out_info: *mut c_void,
    out_now: *mut u64,
) -> u8 {
    if proxy.is_null() || node != 0 || out_info.is_null() || group >= 2 {
        if !out_now.is_null() {
            // SAFETY: [Category 3/6 — Dereference] `out_now` is writable.
            unsafe { *out_now = 0 };
        }
        return 0;
    }
    let now = now_us();
    if !out_now.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `out_now` is writable.
        unsafe { *out_now = now };
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    let g = group as usize;
    if guard.memory_at[g] != 0 && now.saturating_sub(guard.memory_at[g]) < 100_000 {
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `out_info` is writable for 32 bytes.
        unsafe {
            ptr::copy_nonoverlapping(guard.memory[g].as_ptr(), out_info.cast::<u8>(), 32);
        }
        1
    } else {
        0
    }
}

/// Stores a 32-byte `DXGI_QUERY_VIDEO_MEMORY_INFO` sample at timestamp `now_val`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `info` must be readable for 32 bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_video_memory_set(
    proxy: *mut MnProxy,
    group: u32,
    info: *const c_void,
    now_val: u64,
) {
    if proxy.is_null() || group >= 2 || info.is_null() {
        return;
    }
    let mut buf = [0u8; 32];
    // SAFETY: [Category 3/10 — Copy] Caller guarantees `info` is readable for 32 bytes.
    unsafe { ptr::copy_nonoverlapping(info.cast::<u8>(), buf.as_mut_ptr(), 32) };
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.memory[group as usize] = buf;
    guard.memory_at[group as usize] = now_val;
}

/// Invalidates cached adapter video memory timestamps (`SetVideoMemoryReservation`).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_video_memory_invalidate(proxy: *mut MnProxy) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.memory_at = [0, 0];
}

/// Binds a shared fence mirror slot pointer onto `proxy`'s `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`. `mirror` must outlive `MnObj` (or be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_mirror(proxy: *mut MnProxy, mirror: *mut u64) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    o.mirror.store(mirror, Ordering::Release);
}

/// Loads the fence mirror's current value if bound, returning `1` on hit or `0` if unbound.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_value` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_mirror_load(proxy: *mut MnProxy, out_value: *mut u64) -> u8 {
    if proxy.is_null() || out_value.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let p = o.mirror.load(Ordering::Acquire);
    if p.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `p` is an aligned `AtomicU64` slot in the shared mirror.
    let atomic_slot = unsafe { &*p.cast::<AtomicU64>() };
    // SAFETY: [Category 3/6 — Dereference] `out_value` is writable.
    unsafe { *out_value = atomic_slot.load(Ordering::Acquire) };
    1
}

/// Stores `value` into the fence mirror if bound (`ID3D12Fence::Signal`).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_mirror_store(proxy: *mut MnProxy, value: u64) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let p = o.mirror.load(Ordering::Acquire);
    if !p.is_null() {
        // SAFETY: [Category 3/4 — Dereference] `p` is an aligned `AtomicU64` slot in the shared mirror.
        let atomic_slot = unsafe { &*p.cast::<AtomicU64>() };
        atomic_slot.store(value, Ordering::Release);
    }
}

/// Stores `IDXGIDevice1::SetMaximumFrameLatency` on `proxy`'s `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_latency(proxy: *mut MnProxy, latency: u32) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    o.latency.store(latency, Ordering::Release);
}

/// Reads cached device frame latency (`0` means DXGI default 3).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_latency(proxy: *mut MnProxy) -> u32 {
    if proxy.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    o.latency.load(Ordering::Acquire)
}

/// Attaches a pacing state pointer onto a swapchain `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_pace(proxy: *mut MnProxy, pace: *mut c_void) {
    if proxy.is_null() {
        return;
    }
    if !pace.is_null() {
        reset_swapchain_pacing_state();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    o.pace.store(pace, Ordering::Release);
}

/// Returns the swapchain's pacing state pointer, or null.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_pace(proxy: *mut MnProxy) -> *mut c_void {
    if proxy.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    o.pace.load(Ordering::Acquire)
}

/// Atomically takes and clears the swapchain's pacing state pointer, returning the prior pointer.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_take_pace(proxy: *mut MnProxy) -> *mut c_void {
    if proxy.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    o.pace.swap(ptr::null_mut(), Ordering::AcqRel)
}

/// Binds an `HWND` onto a swapchain `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_bind_window(proxy: *mut MnProxy, hwnd: *mut c_void) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.window = SendPtr(hwnd);
}

/// Returns the `HWND` bound to a swapchain `MnObj`, or null.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_window_of(proxy: *mut MnProxy) -> *mut c_void {
    if proxy.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.window.0
}

/// Pushes `w` via `MN_D3D_OP_WINDOW` (skipping if `only_if_changed != 0` and identical to
/// `proxy`'s last pushed state). Returns `1` if the window is minimized (`flags & 1 != 0`).
///
/// # Safety
/// `w` must point to an initialized `MnD3dWindow`. `proxy` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_push_window(
    proxy: *mut MnProxy,
    w: *const MnD3dWindow,
    only_if_changed: u8,
) -> u8 {
    if w.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `w` points to a valid `MnD3dWindow`.
    let mut win = unsafe { *w };
    let minimized = u8::from((win.flags & 1) != 0);
    if !proxy.is_null() {
        // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
        let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
        let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        if only_if_changed != 0 && guard.pushed == win {
            return minimized;
        }
        guard.pushed = win;
    }
    cb_d3d_call(MN_D3D_OP_WINDOW, 0, (&raw mut win).cast());
    minimized
}

/// Forwards a packed displays buffer (`MN_D3D_OP_DISPLAYS`) to the host.
///
/// # Safety
/// `data` must be readable for `len` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_push_displays(data: *const u8, len: u32) -> i32 {
    if data.is_null() || len == 0 {
        return 0;
    }
    let mut args = MnD3dDisplaysArgs {
        data: data as usize as u64,
        len,
        pad: 0,
    };
    cb_d3d_call(MN_D3D_OP_DISPLAYS, 0, (&raw mut args).cast())
}

/// Polls pending WSI actions from the host (`MN_D3D_OP_ACTIONS`), returning the action count.
///
/// # Safety
/// `out_actions` must be writable for `cap_count` `MnD3dAction` structs when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_take_actions(
    out_actions: *mut MnD3dAction,
    cap_count: u32,
) -> u32 {
    if out_actions.is_null() || cap_count == 0 {
        return 0;
    }
    let cap_bytes = cap_count.saturating_mul(size_of::<MnD3dAction>() as u32);
    let mut args = MnD3dActionsArgs {
        data: out_actions as usize as u64,
        cap: cap_bytes,
        len: 0,
    };
    if cb_d3d_call(MN_D3D_OP_ACTIONS, 0, (&raw mut args).cast()) != 0 {
        return 0;
    }
    args.len / (size_of::<MnD3dAction>() as u32)
}

/// Copies the swapchain's saved `DxmtWindowState` into `*out_state`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_state` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_wsi_saved(
    proxy: *mut MnProxy,
    out_state: *mut DxmtWindowState,
) {
    if proxy.is_null() || out_state.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: [Category 3/6 — Dereference] `out_state` is writable.
    unsafe { *out_state = guard.saved };
}

/// Updates the swapchain's saved `DxmtWindowState` from `*state`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `state` must be readable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_wsi_saved(
    proxy: *mut MnProxy,
    state: *const DxmtWindowState,
) {
    if proxy.is_null() || state.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: [Category 3/4 — Dereference] `state` is readable.
    guard.saved = unsafe { *state };
}

/// Stores an opaque `wsi_saved` pointer freed via `free_wsi_saved` callback on teardown.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_wsi_saved_ptr(proxy: *mut MnProxy, wsi_saved: *mut c_void) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.wsi_saved = SendPtr(wsi_saved);
}

/// Returns the opaque `wsi_saved` pointer stored on `proxy`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_wsi_saved_ptr(proxy: *mut MnProxy) -> *mut c_void {
    if proxy.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.wsi_saved.0
}

/// Implements `IDXGISwapChain1::SetBackgroundColor`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `rgba` must point to 4 `f32`s when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_background(
    proxy: *mut MnProxy,
    rgba: *const [f32; 4],
) -> i32 {
    if proxy.is_null() || rgba.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live; `rgba` is readable.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // SAFETY: [Category 3/4 — Dereference] `rgba` points to `[f32; 4]`.
    let color = unsafe { *rgba };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.background = color;
    S_OK
}

/// Implements `IDXGISwapChain1::GetBackgroundColor`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `rgba` must be writable for 4 `f32`s when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_background(proxy: *mut MnProxy, rgba: *mut [f32; 4]) -> i32 {
    if proxy.is_null() || rgba.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: [Category 3/6 — Dereference] `rgba` is writable.
    unsafe { *rgba = guard.background };
    S_OK
}

/// Validates and stores swapchain source size (`IDXGISwapChain2::SetSourceSize`).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_source_size(
    proxy: *mut MnProxy,
    width: u32,
    height: u32,
    desc_width: u32,
    desc_height: u32,
) -> i32 {
    if proxy.is_null() || width == 0 || height == 0 || width > desc_width || height > desc_height {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.source_width = width;
    guard.source_height = height;
    S_OK
}

/// Reads cached swapchain source size (`0, 0` if unset).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `width` and `height` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_source_size(
    proxy: *mut MnProxy,
    width: *mut u32,
    height: *mut u32,
) -> i32 {
    if proxy.is_null() || width.is_null() || height.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: [Category 3/6 — Dereference] `width` and `height` are writable.
    unsafe {
        *width = guard.source_width;
        *height = guard.source_height;
    }
    S_OK
}

/// Stores the swapchain's buffer count.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_buffer_count(proxy: *mut MnProxy, count: u32) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.sc_buffer_count = count;
}

/// Returns the swapchain's cached buffer count (`0` if unknown).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_buffer_count(proxy: *mut MnProxy) -> u32 {
    if proxy.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.sc_buffer_count
}

/// Resets cached source size on `ResizeBuffers*` and updates buffer count if non-zero.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_resized(proxy: *mut MnProxy, count: u32) {
    if proxy.is_null() {
        return;
    }
    reset_swapchain_pacing_state();
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.source_width = 0;
    guard.source_height = 0;
    if count != 0 {
        guard.sc_buffer_count = count;
    }
}

/// Updates `sc_present_count` after a successful non-test present.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_swapchain_presented(
    proxy: *mut MnProxy,
    hr: i32,
    flags: u32,
    is_d3d12: u8,
) {
    if proxy.is_null() || hr < 0 || (flags & DXGI_PRESENT_TEST) != 0 {
        return;
    }
    if is_d3d12 == 0 && hr == DXGI_STATUS_OCCLUDED {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.sc_present_count = guard.sc_present_count.wrapping_add(1);
}

/// Implements `IDXGISwapChain::GetLastPresentCount`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `count` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_last_present_count(proxy: *mut MnProxy, count: *mut u32) -> i32 {
    if count.is_null() {
        return E_POINTER;
    }
    if proxy.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: [Category 3/6 — Dereference] `count` is writable.
    unsafe { *count = guard.sc_present_count };
    S_OK
}

/// Computes `IDXGISwapChain3::GetCurrentBackBufferIndex` if buffer count is known.
/// Returns `1` if answered (into `*out_index`), or `0` if the caller must query `GetDesc`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out_index` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_current_back_buffer_index(
    proxy: *mut MnProxy,
    is_d3d12: u8,
    out_index: *mut u32,
) -> u8 {
    if out_index.is_null() {
        return 0;
    }
    if is_d3d12 == 0 {
        // SAFETY: [Category 3/6 — Dereference] `out_index` is writable.
        unsafe { *out_index = 0 };
        return 1;
    }
    if proxy.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard.sc_buffer_count == 0 {
        return 0;
    }
    // SAFETY: [Category 3/6 — Dereference] `out_index` is writable.
    unsafe { *out_index = guard.sc_present_count % guard.sc_buffer_count };
    1
}

/// Releases and clears all cached swapchain back buffers outside all locks.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_clear_swapchain_buffers(proxy: *mut MnProxy) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let old = {
        let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        core::mem::take(&mut guard.sc_buffers)
    };
    for buf in old {
        cb_com_release(buf.0);
    }
}

/// Returns an AddRef'd cached swapchain buffer at `index`, or null if not cached.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_take_cached_buffer(
    proxy: *mut MnProxy,
    index: u32,
) -> *mut c_void {
    if proxy.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let (cached, addref_done) = {
        let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = index as usize;
        if idx >= guard.sc_buffers.len() || guard.sc_buffers[idx].0.is_null() {
            return ptr::null_mut();
        }
        let ptr_val = guard.sc_buffers[idx].0;
        // Fast path: if cached buffer is our own proxy, increment `refs` atomically while
        // protected by `o.inner` so a concurrent `clear_swapchain_buffers` cannot UAF it.
        // SAFETY: [Category 3/4 — Dereference] `ptr_val` is kept alive by `sc_buffers` under `o.inner`.
        let hdr = unsafe { &*ptr_val.cast::<MnProxy>() };
        if hdr.magic == MN_PROXY_MAGIC {
            // SAFETY: [Category 3/4 — Dereference] `hdr.obj` is a live `MnObj`.
            unsafe {
                (*hdr.obj.cast::<MnObj>())
                    .refs
                    .fetch_add(1, Ordering::AcqRel)
            };
            (ptr_val, true)
        } else {
            (ptr_val, false)
        }
    };
    if !addref_done {
        cb_com_addref(cached);
    }
    cached
}

/// Caches a swapchain buffer pointer at `index` (`< DXGI_MAX_SWAP_CHAIN_BUFFERS`).
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `buf` must be a valid `IUnknown*` when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_store_cached_buffer(
    proxy: *mut MnProxy,
    index: u32,
    buf: *mut c_void,
) {
    if proxy.is_null() || buf.is_null() || (index as usize) >= DXGI_MAX_SWAP_CHAIN_BUFFERS {
        return;
    }
    cb_com_addref(buf);
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let stored = {
        let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = index as usize;
        if guard.sc_buffers.len() <= idx {
            guard.sc_buffers.resize(idx + 1, SendPtr(ptr::null_mut()));
        }
        if guard.sc_buffers[idx].0.is_null() {
            guard.sc_buffers[idx] = SendPtr(buf);
            true
        } else {
            false
        }
    };
    if !stored {
        cb_com_release(buf);
    }
}

/// Invalidates the cached windowed fullscreen state on `proxy`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_invalidate_fullscreen(proxy: *mut MnProxy) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.sc_fullscreen_known = false;
}

/// Returns `1` if the swapchain is known to be windowed (`!sc_fullscreen`), else `0`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_cached_fullscreen(proxy: *mut MnProxy) -> u8 {
    if proxy.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    u8::from(guard.sc_fullscreen_known && !guard.sc_fullscreen)
}

/// Updates the fullscreen cache after a host `GetFullscreenState` call.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_update_fullscreen_cache(proxy: *mut MnProxy, is_fullscreen: u8) {
    if proxy.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    if is_fullscreen == 0 {
        guard.sc_fullscreen_known = true;
        guard.sc_fullscreen = false;
    } else {
        guard.sc_fullscreen_known = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::registry::{mn_proxy_out, mn_proxy_release, test_helpers::*};
    use crate::proxy::test_lock;

    #[test]
    fn caches_frequency_descs_memory_ttl_and_mirror() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let px = unsafe { mn_proxy_out(700, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        let mut freq = 0u64;
        assert_eq!(unsafe { mn_proxy_frequency_get(px, &raw mut freq) }, 0);
        unsafe { mn_proxy_frequency_set(px, 1_000_000) };
        assert_eq!(unsafe { mn_proxy_frequency_get(px, &raw mut freq) }, 1);
        assert_eq!(freq, 1_000_000);

        let desc56 = [0x42u8; 56];
        let mut out56 = [0u8; 56];
        assert_eq!(
            unsafe { mn_proxy_resource_desc_get(px, out56.as_mut_ptr().cast()) },
            0
        );
        unsafe { mn_proxy_resource_desc_set(px, desc56.as_ptr().cast()) };
        assert_eq!(
            unsafe { mn_proxy_resource_desc_get(px, out56.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(out56, desc56);

        let qdesc16 = [0x7Au8; 16];
        let mut out16 = [0u8; 16];
        assert_eq!(
            unsafe { mn_proxy_queue_desc_get(px, out16.as_mut_ptr().cast()) },
            0
        );
        unsafe { mn_proxy_queue_desc_set(px, qdesc16.as_ptr().cast()) };
        assert_eq!(
            unsafe { mn_proxy_queue_desc_get(px, out16.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(out16, qdesc16);

        // Video memory cache hits within 100ms, misses on node != 0, group >= 2, or invalidation.
        let mem_info = [0x99u8; 32];
        let mut mem_out = [0u8; 32];
        let mut t = 0u64;
        assert_eq!(
            unsafe { mn_proxy_video_memory_get(px, 0, 0, mem_out.as_mut_ptr().cast(), &raw mut t) },
            0
        );
        assert!(t > 0);
        unsafe { mn_proxy_video_memory_set(px, 0, mem_info.as_ptr().cast(), t) };
        assert_eq!(
            unsafe {
                mn_proxy_video_memory_get(px, 0, 0, mem_out.as_mut_ptr().cast(), ptr::null_mut())
            },
            1
        );
        assert_eq!(mem_out, mem_info);
        assert_eq!(
            unsafe {
                mn_proxy_video_memory_get(px, 1, 0, mem_out.as_mut_ptr().cast(), ptr::null_mut())
            },
            0
        );
        unsafe { mn_proxy_video_memory_invalidate(px) };
        assert_eq!(
            unsafe {
                mn_proxy_video_memory_get(px, 0, 0, mem_out.as_mut_ptr().cast(), ptr::null_mut())
            },
            0
        );

        // Fence mirror load/store.
        let slot = AtomicU64::new(11);
        unsafe { mn_proxy_set_mirror(px, slot.as_ptr()) };
        let mut val = 0u64;
        assert_eq!(unsafe { mn_proxy_mirror_load(px, &raw mut val) }, 1);
        assert_eq!(val, 11);
        unsafe { mn_proxy_mirror_store(px, 42) };
        assert_eq!(slot.load(Ordering::SeqCst), 42);

        unsafe {
            assert_eq!(mn_proxy_release(px), 0);
        }
    }

    #[test]
    fn swapchain_window_buffers_fullscreen_and_source_size_state() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let sc = unsafe { mn_proxy_out(800, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let buf0 = unsafe { mn_proxy_out(801, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        unsafe {
            mn_proxy_set_buffer_count(sc, 3);
            mn_proxy_swapchain_presented(sc, S_OK, 0, 1);
            mn_proxy_swapchain_presented(sc, S_OK, DXGI_PRESENT_TEST, 1);
            mn_proxy_swapchain_presented(sc, DXGI_STATUS_OCCLUDED, 0, 0);
        }
        let mut count = 0u32;
        assert_eq!(
            unsafe { mn_proxy_last_present_count(sc, &raw mut count) },
            S_OK
        );
        assert_eq!(count, 1);
        let mut idx = 0u32;
        assert_eq!(
            unsafe { mn_proxy_current_back_buffer_index(sc, 1, &raw mut idx) },
            1
        );
        assert_eq!(idx, 1);

        // Background color & source size validation.
        let color = [0.25f32, 0.5, 0.75, 1.0];
        let mut got_color = [0.0f32; 4];
        assert_eq!(
            unsafe { mn_proxy_set_background(sc, &raw const color) },
            S_OK
        );
        assert_eq!(
            unsafe { mn_proxy_get_background(sc, &raw mut got_color) },
            S_OK
        );
        assert_eq!(got_color, color);

        assert_eq!(
            unsafe { mn_proxy_set_source_size(sc, 0, 100, 1920, 1080) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { mn_proxy_set_source_size(sc, 2000, 100, 1920, 1080) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { mn_proxy_set_source_size(sc, 1280, 720, 1920, 1080) },
            S_OK
        );
        let (mut sw, mut sh) = (0u32, 0u32);
        assert_eq!(
            unsafe { mn_proxy_get_source_size(sc, &raw mut sw, &raw mut sh) },
            S_OK
        );
        assert_eq!((sw, sh), (1280, 720));

        // Window push deduplication when only_if_changed == 1.
        let w = MnD3dWindow {
            hwnd: 0x1111,
            width: 800,
            height: 600,
            flags: 4 | 1,
            ..MnD3dWindow::default()
        };
        let calls_before = CALL_COUNT.load(Ordering::Relaxed);
        assert_eq!(unsafe { mn_proxy_push_window(sc, &raw const w, 1) }, 1);
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), calls_before + 1);
        assert_eq!(unsafe { mn_proxy_push_window(sc, &raw const w, 1) }, 1);
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), calls_before + 1);
        assert_eq!(unsafe { mn_proxy_push_window(sc, &raw const w, 0) }, 1);
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), calls_before + 2);

        // Fullscreen cache transitions.
        assert_eq!(unsafe { mn_proxy_get_cached_fullscreen(sc) }, 0);
        unsafe { mn_proxy_update_fullscreen_cache(sc, 0) };
        assert_eq!(unsafe { mn_proxy_get_cached_fullscreen(sc) }, 1);
        unsafe { mn_proxy_invalidate_fullscreen(sc) };
        assert_eq!(unsafe { mn_proxy_get_cached_fullscreen(sc) }, 0);

        // Store & take cached buffer, then resize & clear outside locks.
        unsafe { mn_proxy_store_cached_buffer(sc, 0, buf0.cast()) };
        let taken = unsafe { mn_proxy_take_cached_buffer(sc, 0) }.cast::<MnProxy>();
        assert_eq!(taken, buf0);
        unsafe {
            mn_proxy_release(taken);
            mn_proxy_resized(sc, 2);
            mn_proxy_clear_swapchain_buffers(sc);
        }
        assert_eq!(unsafe { mn_proxy_get_buffer_count(sc) }, 2);
        assert_eq!(
            unsafe { mn_proxy_get_source_size(sc, &raw mut sw, &raw mut sh) },
            S_OK
        );
        assert_eq!((sw, sh), (0, 0));

        unsafe {
            assert_eq!(mn_proxy_release(buf0), 0);
            assert_eq!(mn_proxy_release(sc), 0);
        }
        assert_eq!(LOCK_CHECK_FAILED.load(Ordering::Relaxed), 0);
    }

    struct ThrottleStateGuard {
        prev_slow_streak: u32,
        prev_fast_streak: u32,
        prev_backoff: u64,
        prev_enter_us: u64,
        prev_exit_us: u64,
        prev_gameplay_cadence: u32,
    }

    impl ThrottleStateGuard {
        fn new() -> Self {
            D3D12_HAD_QUEUE_WORK.store(0, Ordering::Release);
            Self {
                prev_slow_streak: D3D12_SLOW_STREAK.swap(0, Ordering::AcqRel),
                prev_fast_streak: D3D12_FAST_STREAK.swap(0, Ordering::AcqRel),
                prev_backoff: D3D12_BACKOFF.swap(0, Ordering::AcqRel),
                prev_enter_us: D3D12_PRESENT_ENTER_US.swap(0, Ordering::AcqRel),
                prev_exit_us: D3D12_PRESENT_EXIT_US.swap(0, Ordering::AcqRel),
                prev_gameplay_cadence: D3D12_GAMEPLAY_CADENCE.swap(0, Ordering::AcqRel),
            }
        }
    }

    impl Drop for ThrottleStateGuard {
        fn drop(&mut self) {
            D3D12_HAD_QUEUE_WORK.store(0, Ordering::Release);
            D3D12_SLOW_STREAK.store(self.prev_slow_streak, Ordering::Release);
            D3D12_FAST_STREAK.store(self.prev_fast_streak, Ordering::Release);
            D3D12_BACKOFF.store(self.prev_backoff, Ordering::Release);
            D3D12_PRESENT_ENTER_US.store(self.prev_enter_us, Ordering::Release);
            D3D12_PRESENT_EXIT_US.store(self.prev_exit_us, Ordering::Release);
            D3D12_GAMEPLAY_CADENCE.store(self.prev_gameplay_cadence, Ordering::Release);
        }
    }

    #[test]
    fn d3d12_drawable_unthrottled_uses_full_drawable_budget_and_flood_base_on_cold_start() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        // Cold-start / flood state (D3D12_GAMEPLAY_CADENCE == 0) starts at flood_base (1).
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(1, 1, 0), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 0, 0), 2);

        // Active gameplay cadence grants the full drawable budget.
        D3D12_GAMEPLAY_CADENCE.store(2, Ordering::Release);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 2);
        assert_eq!(mn_proxy_max_unshown_drawables(1, 1, 0), 1);
    }

    #[test]
    fn d3d12_drawable_throttling_ignores_d3d11_no_unshown_minimised_and_test_presents() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        for _ in 0..4 {
            mn_proxy_record_present_latency(10_000, 1, 0, 0, 0, 0);
            mn_proxy_record_present_latency(10_000, 0, 1, 0, 0, 0);
            mn_proxy_record_present_latency(10_000, 1, 1, 0, 1, 0);
            mn_proxy_record_present_latency(10_000, 1, 1, 0, 0, DXGI_PRESENT_TEST);
        }

        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(1, 1, 0), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 0, 0), 2);
    }

    #[test]
    fn record_present_latency_at_matches_wrapper_and_drives_cadence() {
        let _guard = test_lock();

        // G8: `_at` reproduces the wrapper's step-up transitions (the wrapper is now just
        // `_at` with a fresh clock read).
        {
            let _state = ThrottleStateGuard::new();
            for _ in 0..D3D12_THROTTLE_STREAK {
                record_present_latency_at(D3D12_SLOW_PRESENT_US + 1, now_us(), 1, 1, 0, 0, 0);
            }
            assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), D3D12_MAX_BACKOFF);
        }
        {
            let _state = ThrottleStateGuard::new();
            for _ in 0..D3D12_THROTTLE_STREAK {
                mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
            }
            assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), D3D12_MAX_BACKOFF);
        }

        // The supplied `now` deterministically drives the gameplay-cadence reset (previously
        // untestable because the clock was read internally).
        let _state = ThrottleStateGuard::new();
        let t1 = now_us();
        record_present_latency_at(D3D12_SLOW_PRESENT_US + 1, t1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 1);
        D3D12_PRESENT_ENTER_US.store(t1 + D3D12_FLOOD_APP_GAP_US * 2, Ordering::Release);
        record_present_latency_at(D3D12_FAST_PRESENT_US, t1 + 1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
    }

    #[test]
    fn d3d12_drawable_throttling_resets_streak_on_fast_present() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 1);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);

        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);

        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 500, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 1);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);
    }

    #[test]
    fn d3d12_drawable_backoff_steps_up_on_consecutive_slow_presents() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);

        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);

        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), D3D12_MAX_BACKOFF);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 0, 0), 2);

        // Remains saturated at D3D12_MAX_BACKOFF == 1 on further consecutive slow presents.
        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), D3D12_MAX_BACKOFF);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 0, 0), 2);
    }

    #[test]
    fn d3d12_drawable_backoff_recovers_after_fast_streak_and_decays_on_mid_latency() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        // Engage full backoff (1) on cold-start flood (1 -> 0).
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);
        for _ in 0..2 {
            mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        }
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 0);

        // Intermediate 3_800 us present decays fast recovery streak by 1 (saturating_sub(1)).
        for _ in 0..(D3D12_RECOVER_STREAK - 1) {
            mn_proxy_record_present_latency(D3D12_FAST_PRESENT_US, 0, 1, 0, 0, 0);
        }
        assert_eq!(
            D3D12_FAST_STREAK.load(Ordering::Acquire),
            D3D12_RECOVER_STREAK - 1
        );
        mn_proxy_record_present_latency(3_800, 0, 1, 0, 0, 0);
        assert_eq!(
            D3D12_FAST_STREAK.load(Ordering::Acquire),
            D3D12_RECOVER_STREAK - 2
        );
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);

        // Slow queued present resets fast recovery streak to 0.
        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 1, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_FAST_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);

        // 60 consecutive <= 3_500 us presents (even with had_unshown == 0) recover backoff 1 -> 0
        // and restore max_unshown 0 -> 1.
        for _ in 0..D3D12_RECOVER_STREAK {
            mn_proxy_record_present_latency(D3D12_FAST_PRESENT_US, 0, 1, 0, 0, 0);
        }
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_FAST_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);

        // reset_present_backoff() clears ONLY D3D12_BACKOFF, D3D12_SLOW_STREAK, and D3D12_FAST_STREAK.
        D3D12_BACKOFF.store(1, Ordering::Release);
        D3D12_SLOW_STREAK.store(1, Ordering::Release);
        D3D12_FAST_STREAK.store(12, Ordering::Release);
        D3D12_GAMEPLAY_CADENCE.store(2, Ordering::Release);
        reset_present_backoff();
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_FAST_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);
    }

    #[test]
    fn d3d12_drawable_backoff_never_latches_and_clears_at_gameplay_cadence() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let sc = unsafe { mn_proxy_out(880, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        // Latch backoff via consecutive slow flood presents (app_gap_us == 0).
        D3D12_BACKOFF.store(1, Ordering::Release);
        D3D12_SLOW_STREAK.store(1, Ordering::Release);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 0);

        // Ensure prev_exit != 0 and elapsed >= D3D12_FLOOD_APP_GAP_US deterministically.
        D3D12_PRESENT_EXIT_US.store(now_us().max(1), Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(4));

        // Entering Present() after >= 2.5 ms of guest app work clears latched backoff immediately
        // and arms D3D12_GAMEPLAY_CADENCE = 2, granting max_unshown == 2.
        mn_proxy_note_present(0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 2);

        // Complete that frame and run additional slow presents at gameplay cadence (>= 2.5 ms gap).
        mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 5_000, 1, 1, 0, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);

        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(4));
            mn_proxy_note_present(0);
            mn_proxy_record_present_latency(D3D12_SLOW_PRESENT_US + 5_000, 1, 1, 0, 0, 0);
        }
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 2);

        // Single transient < 2.5 ms RHI catch-up frame decrements D3D12_GAMEPLAY_CADENCE 2 -> 1
        // and keeps max_unshown == 2.
        mn_proxy_note_present(0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 2);
        mn_proxy_record_present_latency(D3D12_FAST_PRESENT_US, 1, 1, 0, 0, 0);

        // 2nd consecutive < 2.5 ms flood frame decrements D3D12_GAMEPLAY_CADENCE 1 -> 0 and
        // drops back to max_unshown == 1.
        mn_proxy_note_present(0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);

        // Re-arm gameplay cadence, then verify mn_proxy_set_pace (non-null) and mn_proxy_resized
        // reset all swapchain pacing state (including D3D12_GAMEPLAY_CADENCE -> 0).
        D3D12_GAMEPLAY_CADENCE.store(2, Ordering::Release);
        D3D12_BACKOFF.store(1, Ordering::Release);
        D3D12_HAD_QUEUE_WORK.store(1, Ordering::Release);
        unsafe { mn_proxy_set_pace(sc, ptr::null_mut()) };
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);
        unsafe { mn_proxy_set_pace(sc, 0x1000_usize as *mut c_void) };
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_HAD_QUEUE_WORK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_PRESENT_ENTER_US.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_PRESENT_EXIT_US.load(Ordering::Acquire), 0);

        D3D12_GAMEPLAY_CADENCE.store(2, Ordering::Release);
        D3D12_BACKOFF.store(1, Ordering::Release);
        D3D12_HAD_QUEUE_WORK.store(1, Ordering::Release);
        D3D12_PRESENT_ENTER_US.store(123, Ordering::Release);
        D3D12_PRESENT_EXIT_US.store(100, Ordering::Release);
        unsafe { mn_proxy_resized(sc, 3) };
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_HAD_QUEUE_WORK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_PRESENT_ENTER_US.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_PRESENT_EXIT_US.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 0), 1);

        unsafe {
            assert_eq!(mn_proxy_release(sc), 0);
        }
    }

    #[test]
    fn d3d12_drawable_backoff_waitable_caps_sub_ms_flood_and_clears_at_gameplay_cadence() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        // Cold-start zero-queue-work waitable flood starts at flood_base (1), and 2 consecutive
        // slow queued sub-millisecond flood presents (< 1.0 ms inter-present gap) step
        // D3D12_BACKOFF to 1 (max_unshown 1 -> 0).
        mn_proxy_note_present(0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 1);
        mn_proxy_record_present_latency(9_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 1);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 1);

        mn_proxy_note_present(0);
        mn_proxy_record_present_latency(9_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 0);

        // One more slow sub-ms flood present leaves D3D12_SLOW_STREAK == 1 while backoff remains 1.
        mn_proxy_note_present(0);
        mn_proxy_record_present_latency(9_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 1);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);

        // Once app_gap_us >= D3D12_WAITABLE_FLOOD_GAP_US (>= 1.0 ms, even below the 2.5 ms
        // non-waitable threshold), waitable max_unshown immediately grants 2 and latency recording
        // clears backoff/streaks and arms D3D12_GAMEPLAY_CADENCE = 2.
        D3D12_PRESENT_EXIT_US.store(now_us().max(1), Ordering::Release);
        std::thread::sleep(std::time::Duration::from_micros(1_500));
        mn_proxy_note_present(0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 2);
        mn_proxy_record_present_latency(9_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_FAST_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 2);

        // Sustained >= 1.0 ms waitable gameplay frames never latch backoff.
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_micros(1_500));
            mn_proxy_note_present(0);
            mn_proxy_record_present_latency(9_000, 1, 1, 1, 0, 0);
        }
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 2);
    }

    #[test]
    fn d3d12_waitable_with_queue_work_never_latches_backoff_even_at_sub_ms_reentry() {
        let _guard = test_lock();
        let _state = ThrottleStateGuard::new();

        // 1. Pre-latched D3D12_BACKOFF = 1 is immediately bypassed and cleared on the very first
        // waitable frame that executed queue work.
        D3D12_BACKOFF.store(1, Ordering::Release);
        D3D12_SLOW_STREAK.store(1, Ordering::Release);
        D3D12_FAST_STREAK.store(5, Ordering::Release);
        mn_proxy_note_queue_execute();
        mn_proxy_note_present(0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 2);
        mn_proxy_record_present_latency(12_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_FAST_STREAK.load(Ordering::Acquire), 0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 2);

        // 2. 10 consecutive slow waitable frames with queue work and sub-ms re-entry never
        // increment D3D12_SLOW_STREAK or D3D12_BACKOFF.
        for _ in 0..10 {
            mn_proxy_note_queue_execute();
            mn_proxy_note_present(0);
            assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 2);
            mn_proxy_record_present_latency(12_000, 1, 1, 1, 0, 0);
            assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 0);
            assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);
        }

        // 3. Zero-queue-work waitable floods (no mn_proxy_note_queue_execute()) drain
        // D3D12_GAMEPLAY_CADENCE (2 -> 1 -> 0) and latch D3D12_BACKOFF = 1 on the 2nd slow present.
        mn_proxy_note_present(0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 2);
        mn_proxy_record_present_latency(12_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_SLOW_STREAK.load(Ordering::Acquire), 1);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 0);

        mn_proxy_note_present(0);
        assert_eq!(D3D12_GAMEPLAY_CADENCE.load(Ordering::Acquire), 0);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 1);
        mn_proxy_record_present_latency(12_000, 1, 1, 1, 0, 0);
        assert_eq!(D3D12_BACKOFF.load(Ordering::Acquire), 1);
        assert_eq!(mn_proxy_max_unshown_drawables(2, 1, 1), 0);
    }

    #[test]
    fn pace_accessors_read_write_and_take_lock_free() {
        let _guard = test_lock();
        install_mock_callbacks();
        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let sc = unsafe { mn_proxy_out(777, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let fake_pace = 0x1234_usize as *mut c_void;
        unsafe {
            assert!(mn_proxy_get_pace(sc).is_null());
            mn_proxy_set_pace(sc, fake_pace);
            assert_eq!(mn_proxy_get_pace(sc), fake_pace);
            assert_eq!(mn_proxy_take_pace(sc), fake_pace);
            assert!(mn_proxy_get_pace(sc).is_null());
            assert_eq!(mn_proxy_release(sc), 0);
        }
    }

    #[test]
    fn resource_desc_and_desc1_cache_consistency_and_feedback_preservation() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;

        // 1. GetDesc miss populates desc12 ONLY and leaves desc12_1_known = false (strict correctness).
        let res_a = unsafe { mn_proxy_out(900, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let mut desc56 = [0u8; 56];
        desc56[0..4].copy_from_slice(&3u32.to_ne_bytes()); // TEXTURE2D
        desc56[8..16].copy_from_slice(&65_536u64.to_ne_bytes());
        desc56[16..24].copy_from_slice(&128u64.to_ne_bytes());
        desc56[24..28].copy_from_slice(&64u32.to_ne_bytes());
        desc56[28..30].copy_from_slice(&1u16.to_ne_bytes());
        desc56[30..32].copy_from_slice(&1u16.to_ne_bytes());
        desc56[36..40].copy_from_slice(&1u32.to_ne_bytes());
        unsafe { mn_proxy_resource_desc_set(res_a, desc56.as_ptr().cast()) };

        let mut out56 = [0u8; 56];
        let mut out64 = [0xAAu8; 64];
        assert_eq!(
            unsafe { mn_proxy_resource_desc_get(res_a, out56.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(out56, desc56);
        assert_eq!(
            unsafe { mn_proxy_resource_desc1_get(res_a, out64.as_mut_ptr().cast()) },
            0
        );

        // GetDesc1 miss populates BOTH desc12_1 (preserving SamplerFeedbackMipRegion at 52..64) and desc12.
        let mut desc64 = [0u8; 64];
        desc64[..52].copy_from_slice(&desc56[..52]);
        desc64[52..56].copy_from_slice(&4u32.to_ne_bytes()); // Width
        desc64[56..60].copy_from_slice(&8u32.to_ne_bytes()); // Height
        desc64[60..64].copy_from_slice(&1u32.to_ne_bytes()); // Depth
        unsafe { mn_proxy_resource_desc1_set(res_a, desc64.as_ptr().cast()) };

        assert_eq!(
            unsafe { mn_proxy_resource_desc1_get(res_a, out64.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(out64, desc64);
        assert_eq!(
            unsafe { mn_proxy_resource_desc_get(res_a, out56.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(&out56[..52], &desc64[..52]);
        assert_eq!(&out56[52..56], &[0u8; 4]);

        // 2. CreateCommittedResource (is_desc1 = 0) normalizes Alignment=0 / MipLevels=0 and zeroes SamplerFeedbackMipRegion.
        let res_b = unsafe { mn_proxy_out(901, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let mut create56 = [0u8; 56];
        create56[0..4].copy_from_slice(&3u32.to_ne_bytes()); // TEXTURE2D
        create56[16..24].copy_from_slice(&32u64.to_ne_bytes()); // Width = 32
        create56[24..28].copy_from_slice(&16u32.to_ne_bytes()); // Height = 16
        create56[28..30].copy_from_slice(&1u16.to_ne_bytes()); // DepthOrArraySize = 1
        create56[36..40].copy_from_slice(&1u32.to_ne_bytes()); // SampleDesc.Count = 1
        create56[52..56].copy_from_slice(&0xDEAD_BEEFu32.to_ne_bytes()); // caller tail padding garbage
        unsafe { mn_proxy_resource_desc_set_from_create(res_b, create56.as_ptr().cast(), 0) };

        assert_eq!(
            unsafe { mn_proxy_resource_desc1_get(res_b, out64.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(u64::from_ne_bytes(out64[8..16].try_into().unwrap()), 65_536);
        assert_eq!(u16::from_ne_bytes(out64[30..32].try_into().unwrap()), 6); // log2(32) + 1
        assert_eq!(&out64[52..64], &[0u8; 12]);
        assert_eq!(
            unsafe { mn_proxy_resource_desc_get(res_b, out56.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(&out56[..52], &out64[..52]);

        // 3. CreateCommittedResource2 (is_desc1 = 1) preserves SamplerFeedbackMipRegion and populates desc12.
        let res_c = unsafe { mn_proxy_out(902, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let mut create64 = [0u8; 64];
        create64[0..4].copy_from_slice(&3u32.to_ne_bytes()); // TEXTURE2D
        create64[16..24].copy_from_slice(&64u64.to_ne_bytes());
        create64[24..28].copy_from_slice(&64u32.to_ne_bytes());
        create64[28..30].copy_from_slice(&1u16.to_ne_bytes());
        create64[30..32].copy_from_slice(&1u16.to_ne_bytes());
        create64[36..40].copy_from_slice(&4u32.to_ne_bytes()); // MSAA 4x -> 4 MiB alignment
        create64[52..56].copy_from_slice(&16u32.to_ne_bytes());
        create64[56..60].copy_from_slice(&16u32.to_ne_bytes());
        create64[60..64].copy_from_slice(&2u32.to_ne_bytes());
        unsafe { mn_proxy_resource_desc_set_from_create(res_c, create64.as_ptr().cast(), 1) };

        assert_eq!(
            unsafe { mn_proxy_resource_desc1_get(res_c, out64.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(
            u64::from_ne_bytes(out64[8..16].try_into().unwrap()),
            4 * 1024 * 1024
        );
        assert_eq!(&out64[52..64], &create64[52..64]);
        assert_eq!(
            unsafe { mn_proxy_resource_desc_get(res_c, out56.as_mut_ptr().cast()) },
            1
        );
        assert_eq!(&out56[..52], &out64[..52]);

        unsafe {
            assert_eq!(mn_proxy_release(res_a), 0);
            assert_eq!(mn_proxy_release(res_b), 0);
            assert_eq!(mn_proxy_release(res_c), 0);
        }
    }

    #[test]
    fn desc_caches_concurrent_set_get_stress() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let sc = unsafe { mn_proxy_out(910, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        // One immutable desc shared by every writer thread (padding 52..56 stays zero so
        // `resource_desc_set` and `resource_desc1_set` produce identical `desc12` values).
        let mut desc56 = [0u8; 56];
        desc56[0..4].copy_from_slice(&3u32.to_ne_bytes()); // TEXTURE2D
        desc56[16..24].copy_from_slice(&128u64.to_ne_bytes());
        desc56[24..28].copy_from_slice(&64u32.to_ne_bytes());
        desc56[28..30].copy_from_slice(&1u16.to_ne_bytes());
        desc56[30..32].copy_from_slice(&1u16.to_ne_bytes());
        desc56[36..40].copy_from_slice(&1u32.to_ne_bytes());
        let mut desc64 = [0u8; 64];
        desc64[..52].copy_from_slice(&desc56[..52]);
        desc64[52..60].copy_from_slice(&7u64.to_ne_bytes());
        desc64[60..64].copy_from_slice(&9u32.to_ne_bytes());
        let freq: u64 = 0x0000_0123_4567_89AB;

        struct SendProxy(*mut MnProxy);
        // SAFETY: The main thread holds the only `mn_proxy_release` until every worker
        // joins; the G10 accessors synchronize their own state (atomics / `OnceLock`).
        unsafe impl Send for SendProxy {}

        let mut handles = Vec::new();
        for t in 0..4u64 {
            let p = SendProxy(sc);
            handles.push(std::thread::spawn(move || {
                // Bind the whole wrapper (precise capture would otherwise grab the
                // non-`Send` raw-pointer field directly).
                let p = p;
                // SAFETY: Per above; `p.0` stays live until join.
                unsafe {
                    for _ in 0..200 {
                        match t {
                            0 => mn_proxy_resource_desc_set(p.0, desc56.as_ptr().cast()),
                            1 => mn_proxy_resource_desc1_set(p.0, desc64.as_ptr().cast()),
                            2 => mn_proxy_frequency_set(p.0, freq),
                            _ => {
                                let mut out56 = [0xAAu8; 56];
                                let mut out64 = [0xAAu8; 64];
                                let mut outf = 0u64;
                                if mn_proxy_resource_desc_get(p.0, out56.as_mut_ptr().cast()) == 1
                                {
                                    assert_eq!(out56, desc56);
                                }
                                if mn_proxy_resource_desc1_get(p.0, out64.as_mut_ptr().cast()) == 1
                                {
                                    assert_eq!(out64, desc64);
                                }
                                if mn_proxy_frequency_get(p.0, &raw mut outf) == 1 {
                                    assert_eq!(outf, freq);
                                }
                            }
                        }
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        // Final state: every cache holds the immutable value.
        let mut out56 = [0u8; 56];
        let mut out64 = [0u8; 64];
        let mut outf = 0u64;
        unsafe {
            assert_eq!(mn_proxy_resource_desc_get(sc, out56.as_mut_ptr().cast()), 1);
            assert_eq!(out56, desc56);
            assert_eq!(mn_proxy_resource_desc1_get(sc, out64.as_mut_ptr().cast()), 1);
            assert_eq!(out64, desc64);
            assert_eq!(mn_proxy_frequency_get(sc, &raw mut outf), 1);
            assert_eq!(outf, freq);
            assert_eq!(mn_proxy_release(sc), 0);
        }
    }
}
