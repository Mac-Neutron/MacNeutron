//! Direct3D host dispatcher and executor hooks (`vm/d3d/host/dispatch.c`).

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void, CStr};
use core::mem::{size_of, transmute};
use core::ptr;
use core::slice;
#[cfg(test)]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{Mutex, Once};

use mn_metal_host::executor::MnExecutorHooks;
use mn_metal_host::ring::{MN_EINVAL, MN_ENOSYS};
#[cfg(not(test))]
use mn_metal_host::wm::dispatch::mn_wm_present_probe_of;
use mn_metal_host::wm::present::ShownHandler;
use mn_metal_host::wm::dispatch::{
    mn_wm_context, mn_wm_dispatch, mn_wm_dispatch_test, mn_wm_hooks,
};
use mn_metal_host::wm::htable::{mn_ht_bind, mn_ht_get, mn_ht_release};
use mn_metal_host::wm::invoke::{
    mark_metal_device_active, mn_wm_autorelease_pop, mn_wm_autorelease_push,
};
use mn_metal_host::wm::marshal::{
    mn_wm_batch_pool_pop, mn_wm_batch_pool_push, mn_wm_host_call_table, mn_wm_in_batch_pool,
};
use mn_metal_host::wm::present::mn_wm_present_count;
#[cfg(not(test))]
use mn_metal_host::wm::present::mn_wm_present_native;
use mn_metal_host::wm::types::{
    MnHandle, MnWmCall, MnWmCtx, MN_HK_D3D, MN_OWN_PLUS1, MN_STATUS_INVALID_HANDLE, WMF_HANDLE_IN,
    WMF_HANDLE_OUT,
};

#[cfg(not(test))]
use crate::events::mn_d3d_drawable;
use crate::events::{
    mn_d3d_events_attach, mn_d3d_events_end, mn_d3d_fence_gone, mn_d3d_shown_event,
};
use crate::memory::{mn_d3d_arena_add, mn_d3d_arenas_end, mn_d3d_memory_begin, mn_d3d_memory_end};
use crate::types::{
    MnD3dArena, MnD3dBlob, MnD3dNotify, MnD3dQuery, MnD3dQueryReply, MnD3dWindow,
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_RESET, MN_D3D_DEVICE_REMOVED, MN_D3D_E_FAIL,
    MN_D3D_E_NOTIMPL, MN_D3D_FIRST, MN_D3D_MASK_WORDS, MN_D3D_NEED_ARENA, MN_D3D_OP_ACTIONS,
    MN_D3D_OP_ARENA, MN_D3D_OP_BLOB, MN_D3D_OP_DISPLAYS, MN_D3D_OP_NOTIFY, MN_D3D_OP_QUERY,
    MN_D3D_OP_RELEASE, MN_D3D_OP_SHOWN, MN_D3D_OP_WINDOW, MN_OP_D3D,
};
use crate::window::{
    mn_d3d_actions_take, mn_d3d_displays_set, mn_d3d_window_set, mn_d3d_windows_end,
};

pub(crate) mod tables;
#[cfg(not(test))]
use tables::mn_d3d_iface_of;
use tables::{calls_slice, cstr_opt, ensure_tables, lock_mu, stubs_ptr, D3D11_WAIT_IDLE, DIR_PATH};
pub use tables::{mn_d3d_load, mn_d3d_set_dir, mn_not_impl};

const SLOW_US: u64 = 4000;

extern "C" {
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
}

#[cfg(not(test))]
extern "C" {
    fn mn_d3d_native_release(obj: *mut c_void);
    fn mn_d3d_native_query(obj: *mut c_void, iid: *const u8, out: *mut *mut c_void) -> i32;
    fn mn_d3d_native_blob(obj: *mut c_void, size: *mut u64) -> *const c_void;
    fn mn_d3d_identity_add(ctx_id: u32, obj: *mut c_void, handle: u64);
    fn mn_d3d_identity_drop(obj: *mut c_void);
    fn mn_d3d_identity_of(ctx_id: u32, obj: *mut c_void) -> u64;
    fn mn_d3d_answers(obj: *mut c_void, iface: c_int, out: *mut u64);
}

#[derive(Clone, Copy)]
struct CurCall {
    c: *mut MnWmCtx,
    call: *const MnWmCall,
    #[cfg_attr(test, expect(dead_code))]
    id: u32,
    sync: bool,
}

thread_local! {
    static CUR: Cell<CurCall> = const {
        Cell::new(CurCall {
            c: ptr::null_mut(),
            call: ptr::null(),
            id: 0,
            sync: false,
        })
    };
    static HOOKED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(not(test))]
#[inline]
pub(crate) fn current_call_id() -> u32 {
    CUR.with(|cur| cur.get().id)
}

static PRESENTER: AtomicU32 = AtomicU32::new(0);
static LOAD_ONCE: Once = Once::new();
static LOADED: AtomicBool = AtomicBool::new(false);
static SLOW_LOG: AtomicBool = AtomicBool::new(false);
static TRACE_ENABLED: AtomicBool = AtomicBool::new(false);
static TRACE_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
/// H2: per-context presented-handler blocks — one `RcBlock` per context (cloned per present
/// with an atomic refcount bump) instead of a fresh heap block allocation per native present.
/// The mutex is held only for the brief lookup/insert; `addPresentedHandler:` runs outside it.
/// Entries are evicted by `context_end`; drawables presented before eviction keep their own
/// block reference, exactly as with the previous per-present allocation.
static SHOWN_HANDLERS: Mutex<Vec<(u32, ShownHandler)>> = Mutex::new(Vec::new());

/// Returns the cached presented-handler block for `ctx_id`, creating and inserting it on
/// first use. Only one `(fn_ptr, ctx)` pair is ever expected per `ctx_id` (production
/// registers `shown` with the `ctx_id` integer); concurrent creators race harmlessly —
/// the loser's block is dropped via its refcount.
fn shown_handler_for(
    ctx_id: u32,
    fn_ptr: unsafe extern "C" fn(ctx: *mut c_void),
    ctx: *mut c_void,
) -> ShownHandler {
    if let Some(h) = lock_mu(&SHOWN_HANDLERS)
        .iter()
        .find(|(id, _)| *id == ctx_id)
        .map(|(_, h)| h.clone())
    {
        return h;
    }
    // SAFETY: `fn_ptr`/`ctx` must stay valid for as long as any drawable retains the handler;
    // callers pass a context-lifetime callback and a plain `ctx_id` integer reinterpreted as
    // an opaque pointer (see `present`/`shown`).
    let h = unsafe { ShownHandler::new(fn_ptr, ctx) };
    let mut handlers = lock_mu(&SHOWN_HANDLERS);
    if let Some((_, existing)) = handlers.iter().find(|(id, _)| *id == ctx_id) {
        return existing.clone();
    }
    handlers.push((ctx_id, h.clone()));
    h
}

/// Drops the cached presented-handler block for `ctx_id` (called from `context_end`).
fn evict_shown_handler(ctx_id: u32) {
    lock_mu(&SHOWN_HANDLERS).retain(|(id, _)| *id != ctx_id);
}

#[repr(C, align(8))]
struct AlignedBuf([u8; 64]);

#[inline]
fn now_us() -> u64 {
    // SAFETY: `CLOCK_UPTIME_RAW` is a valid macOS clock identifier.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) / 1000 }
}

fn record_slow(id: usize, us: u64) {
    if us <= SLOW_US {
        return;
    }
    let t = ensure_tables();
    t.slow[id].fetch_add(1, Ordering::SeqCst);
    let mut top = t.slowest_us[id].load(Ordering::SeqCst);
    while us > top {
        match t.slowest_us[id].compare_exchange_weak(top, us, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => top = actual,
        }
    }
}

fn slow_out() {
    let t = ensure_tables();
    let calls = calls_slice();
    for (i, call) in calls.iter().enumerate() {
        let n = t.slow[i].swap(0, Ordering::SeqCst);
        let us = t.slowest_us[i].swap(0, Ordering::SeqCst);
        if n != 0 {
            // SAFETY: `call.name` is static C string or null.
            let name = unsafe { cstr_opt(call.name) }.unwrap_or("<unknown>");
            eprintln!(
                "mn-d3d: slow: {name}: {n} calls over {} ms, the longest {:.1} ms",
                SLOW_US / 1000,
                us as f64 / 1000.0
            );
        }
    }
}

fn trace_out(ctx_id: u32) {
    let path = lock_mu(&TRACE_PATH).clone();
    let Some(path) = path else {
        return;
    };
    let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let t = ensure_tables();
    let calls = calls_slice();
    let _ = writeln!(f, "# context {ctx_id}");
    for (i, call) in calls.iter().enumerate() {
        let n = t.counts[i].swap(0, Ordering::SeqCst);
        if n != 0 {
            // SAFETY: `call.name` is static C string or null.
            let name = unsafe { cstr_opt(call.name) }.unwrap_or("<unknown>");
            let _ = writeln!(f, "{i} {name} {n}");
        }
    }
}

/// Sets the per-context D3D call trace output file (`MACNEUTRON_VM_D3D_TRACE=1`).
///
/// # Safety
/// `path` must be null or a valid NUL-terminated C string path.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_set_trace(path: *const c_char) {
    let next = if path.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `path` is a valid NUL-terminated C string.
        let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    };
    TRACE_ENABLED.store(next.is_some(), Ordering::Release);
    *lock_mu(&TRACE_PATH) = next;
}

/// Flushes accumulated D3D call counts for `ctx_id` to the configured trace file.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_trace_flush(ctx_id: u32) {
    trace_out(ctx_id);
}

pub(crate) unsafe extern "C" fn release(obj: *mut c_void) {
    // SAFETY: `obj` is a native DXMT COM object released from the handle table.
    unsafe {
        mn_d3d_identity_drop(obj);
        mn_d3d_fence_gone(obj);
        mn_d3d_native_release(obj);
    }
}

/// Returns the guest context ID executing a D3D call on the current thread, or `0`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_current_ctx() -> u32 {
    let c = CUR.get().c;
    if c.is_null() {
        0
    } else {
        // SAFETY: `CUR.c` points to a live `MnWmCtx` while a call is active on this thread.
        unsafe { (*c).ctx_id }
    }
}

#[cfg(not(test))]
unsafe extern "C" fn shown(ctx: *mut c_void) {
    mn_d3d_drawable(ctx.addr() as u32, 1);
}

#[cfg(not(test))]
pub(crate) unsafe extern "C" fn present(cmdbuf: *mut c_void, drawable: *mut c_void) {
    let cur = CUR.get();
    let ctx_id = if !cur.c.is_null() {
        // SAFETY: `cur.c` is live on this thread.
        let id = unsafe { (*cur.c).ctx_id };
        // SAFETY: `cur.c`, `cmdbuf`, and `drawable` are valid per native present hook.
        unsafe { mn_wm_present_native(cur.c, cmdbuf, drawable) };
        HOOKED.set(true);
        id
    } else {
        let id = PRESENTER.load(Ordering::SeqCst);
        // SAFETY: `cmdbuf` and `drawable` are valid per native present hook.
        unsafe { mn_wm_present_probe_of(id, cmdbuf, drawable) };
        id
    };
    if ctx_id == 0 || drawable.is_null() {
        return;
    }
    mn_d3d_drawable(ctx_id, 0);
    // H2: reuse one cached block per context instead of allocating a fresh `RcBlock` per
    // present; the block calls `shown` with the `ctx_id` integer reinterpreted as a pointer.
    let handler = shown_handler_for(ctx_id, shown, ptr::without_provenance_mut(ctx_id as usize));
    // SAFETY: `drawable` is a valid `MTLDrawable` per the native present hook.
    unsafe { handler.attach(drawable) };
}

fn load_once() {
    LOAD_ONCE.call_once(|| {
        let _ = ensure_tables();
        let dir = lock_mu(&DIR_PATH).clone();
        let ok = match dir {
            Some(ref d) => {
                // SAFETY: `d` is a valid NUL-terminated `CString`.
                unsafe { mn_d3d_load(d.as_ptr()) == 0 }
            }
            None => {
                eprintln!("mn-d3d: error: native DXMT: no directory set");
                false
            }
        };
        LOADED.store(ok, Ordering::Release);
        SLOW_LOG.store(
            std::env::var_os("MN_D3D_SLOW_LOG").is_some(),
            Ordering::Release,
        );
    });
}

/// Records a stub's `HRESULT` for device-removal tracking and async failure logging.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_result(hr: i32) {
    if hr >= 0 {
        return;
    }
    let cur = CUR.get();
    if cur.c.is_null() {
        return;
    }
    let u = hr as u32;
    if matches!(
        u,
        x if x == MN_D3D_DEVICE_REMOVED as u32 || x == DXGI_ERROR_DEVICE_HUNG || x == DXGI_ERROR_DEVICE_RESET
    ) {
        // SAFETY: `cur.c` is valid for the duration of this call.
        let prev = unsafe {
            (*cur.c)
                .d3d_removed
                .compare_exchange(0, u, Ordering::SeqCst, Ordering::SeqCst)
        };
        if prev.is_ok() {
            // SAFETY: `cur.call` is live while a call is active on this thread.
            let call_name = unsafe { cstr_opt((*cur.call).name) }.unwrap_or("<unknown>");
            eprintln!("mn-d3d: error: the device was removed (0x{u:08x}), first by {call_name}");
        }
    } else if !cur.sync {
        // SAFETY: `cur.call` is live while a call is active on this thread.
        let call_name = unsafe { cstr_opt((*cur.call).name) }.unwrap_or("<unknown>");
        eprintln!("mn-d3d: error: {call_name} 0x{u:08x}");
    }
}

/// Logs an unimplemented DXMT path once per call ID and writes `E_NOTIMPL` to `*ret`.
///
/// # Safety
/// `ret` must be null or point to a writable `u64`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_not_in_dxmt(id: u32, ret: *mut u64) -> u32 {
    let t = ensure_tables();
    let calls = calls_slice();
    let idx = id as usize;
    if idx < calls.len() {
        let bit = 1u64 << (id % 64);
        if (t.told[idx / 64].fetch_or(bit, Ordering::SeqCst) & bit) == 0 {
            // SAFETY: `calls[idx].name` is static C string or null.
            let name = unsafe { cstr_opt(calls[idx].name) }.unwrap_or("<unknown>");
            eprintln!("mn-d3d: error: {name}: not in DXMT");
        }
    }
    if !ret.is_null() {
        // SAFETY: Caller guarantees `ret` is writable.
        unsafe { *ret = u64::from(MN_D3D_E_NOTIMPL as u32) };
    }
    0
}

struct CallIo {
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    n: *mut u32,
}

/// # Safety
/// `c`, `ring`, and `io` fields must match the dispatcher ABI contract.
unsafe fn family(c: *mut MnWmCtx, ring: *mut c_void, id: u32, io: CallIo) -> i32 {
    let CallIo {
        p,
        len,
        reply,
        cap,
        n,
    } = io;
    match id {
        MN_D3D_OP_RELEASE => {
            if (len as usize) < size_of::<MnHandle>() || p.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `len >= size_of::<MnHandle>()` and `p` is non-null.
            let h = unsafe { ptr::read_unaligned(p.cast::<MnHandle>()) };
            // SAFETY: `(*c).ht` is valid for this context.
            if unsafe { mn_ht_release((*c).ht, ring, h) } == 0 {
                return 0;
            }
            eprintln!("mn-d3d: error: release of a handle not bound (0x{h:x})");
            MN_EINVAL
        }
        MN_D3D_OP_QUERY => {
            if (len as usize) < size_of::<MnD3dQuery>()
                || p.is_null()
                || reply.is_null()
                || (cap as usize) < size_of::<MnD3dQueryReply>()
            {
                return MN_EINVAL;
            }
            // SAFETY: `p` holds at least `size_of::<MnD3dQuery>()` bytes.
            let q = unsafe { ptr::read_unaligned(p.cast::<MnD3dQuery>()) };
            let mut ok: c_int = 0;
            // SAFETY: `(*c).ht` is valid.
            let obj = unsafe { mn_ht_get((*c).ht, q.handle, MN_HK_D3D, &raw mut ok) };
            if ok == 0 || obj.is_null() {
                return MN_STATUS_INVALID_HANDLE as i32;
            }
            let mut r = MnD3dQueryReply::default();
            let mut out = ptr::null_mut();
            // SAFETY: `obj` is live in `(*c).ht`, `q.iid` is 16 bytes, `out` is writable.
            r.hr = unsafe { mn_d3d_native_query(obj, q.iid.as_ptr(), &raw mut out) };
            if r.hr >= 0 {
                // SAFETY: `out` is a valid queried COM interface; `r.ifaces` has 9 u64 entries.
                unsafe {
                    mn_d3d_answers(
                        out,
                        mn_d3d_iface_of(q.iid.as_ptr().cast::<c_void>()),
                        r.ifaces.as_mut_ptr(),
                    );
                    r.ifaces[2 * MN_D3D_MASK_WORDS] = mn_d3d_identity_of((*c).ctx_id, out);
                    if mn_ht_bind((*c).ht, ring, q.out, MN_HK_D3D, out, MN_OWN_PLUS1) != 0 {
                        mn_d3d_native_release(out);
                        r.hr = MN_D3D_E_FAIL;
                    } else {
                        mn_d3d_identity_add((*c).ctx_id, out, q.out);
                    }
                }
            }
            // SAFETY: `cap >= size_of::<MnD3dQueryReply>()` and `reply` is non-null.
            unsafe { ptr::write_unaligned(reply.cast::<MnD3dQueryReply>(), r) };
            // SAFETY: `n` is valid per caller.
            unsafe { *n = size_of::<MnD3dQueryReply>() as u32 };
            0
        }
        MN_D3D_OP_NOTIFY => {
            if (len as usize) < size_of::<MnD3dNotify>() || p.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `p` holds `MnD3dNotify`.
            let a = unsafe { ptr::read_unaligned(p.cast::<MnD3dNotify>()) };
            // SAFETY: `c` is valid.
            if unsafe { mn_d3d_events_attach(c, a.queue_blob, a.mirror_blob, a.mirror_len) } == 0 {
                return 0;
            }
            eprintln!("mn-d3d: error: a notify queue or mirror that isn't guest memory");
            MN_EINVAL
        }
        MN_D3D_OP_ARENA => {
            if (len as usize) < size_of::<MnD3dArena>() || p.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `p` holds `MnD3dArena` and `c` is valid.
            let (a, ctx_id) = unsafe { (ptr::read_unaligned(p.cast::<MnD3dArena>()), (*c).ctx_id) };
            if mn_d3d_arena_add(ctx_id, a.blob_id, a.offset, a.len) == 0 {
                return 0;
            }
            eprintln!(
                "mn-d3d: error: an arena that isn't guest memory ({}, {}, {})",
                a.blob_id, a.offset, a.len
            );
            MN_EINVAL
        }
        MN_D3D_OP_BLOB => {
            if (len as usize) < size_of::<MnD3dBlob>() || p.is_null() || reply.is_null() || cap < 8
            {
                return MN_EINVAL;
            }
            // SAFETY: `p` holds `MnD3dBlob`.
            let b = unsafe { ptr::read_unaligned(p.cast::<MnD3dBlob>()) };
            let mut ok: c_int = 0;
            // SAFETY: `(*c).ht` is valid.
            let obj = unsafe { mn_ht_get((*c).ht, b.handle, MN_HK_D3D, &raw mut ok) };
            if ok == 0 || obj.is_null() {
                return MN_STATUS_INVALID_HANDLE as i32;
            }
            let mut size = 0u64;
            // SAFETY: `obj` is live in `(*c).ht`.
            let bytes = unsafe { mn_d3d_native_blob(obj, &raw mut size) }.cast::<u8>();
            if bytes.is_null() {
                eprintln!("mn-d3d: error: a blob's bytes asked of an object that isn't one");
                return MN_STATUS_INVALID_HANDLE as i32;
            }
            let take = size
                .saturating_sub(b.offset)
                .min(b.len)
                .min(u64::from(cap - 8));
            // SAFETY: `cap >= 8` and `8 + take <= cap`; `bytes + b.offset .. + take` is inside blob.
            unsafe {
                ptr::copy_nonoverlapping((&raw const size).cast::<u8>(), reply.cast::<u8>(), 8);
                if take > 0 {
                    ptr::copy_nonoverlapping(
                        bytes.add(b.offset as usize),
                        reply.cast::<u8>().add(8),
                        take as usize,
                    );
                }
                *n = (8 + take) as u32;
            }
            0
        }
        MN_D3D_OP_WINDOW => {
            if (len as usize) < size_of::<MnD3dWindow>() || p.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `p` holds `MnD3dWindow` and `c` is valid.
            let w = unsafe { ptr::read_unaligned(p.cast::<MnD3dWindow>()) };
            // SAFETY: `w` is a valid local `MnD3dWindow`.
            if unsafe { mn_d3d_window_set((*c).ctx_id, &raw const w) } != 0 {
                MN_D3D_E_FAIL
            } else {
                0
            }
        }
        MN_D3D_OP_SHOWN => {
            if (len as usize) < size_of::<u64>() || p.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `p` holds `u64` and `c` is valid.
            let ev = unsafe { ptr::read_unaligned(p.cast::<u64>()) };
            if mn_d3d_shown_event(unsafe { (*c).ctx_id }, ev) != 0 {
                MN_EINVAL
            } else {
                0
            }
        }
        MN_D3D_OP_ACTIONS => {
            if reply.is_null() {
                return MN_EINVAL;
            }
            // SAFETY: `c` is valid and `reply` has capacity `cap`.
            unsafe { *n = mn_d3d_actions_take((*c).ctx_id, reply, cap) };
            0
        }
        MN_D3D_OP_DISPLAYS => {
            // SAFETY: `c` and `p` (`len` bytes) are valid per caller.
            if unsafe { mn_d3d_displays_set((*c).ctx_id, p, len) } == 0 {
                return 0;
            }
            eprintln!("mn-d3d: error: displays that don't fit their record ({len} bytes)");
            MN_EINVAL
        }
        _ => MN_ENOSYS,
    }
}

/// # Safety
/// `ring` and `io` fields must match the executor dispatch ABI.
unsafe fn d3d(ctx_id: u32, ring: *mut c_void, id: u32, io: CallIo) -> i32 {
    let CallIo {
        p,
        len,
        reply,
        cap,
        n,
    } = io;
    // SAFETY: `ring` is valid per executor ABI.
    let c = unsafe { mn_wm_context(ctx_id, ring) };
    if c.is_null() {
        return MN_D3D_E_FAIL;
    }
    if n.is_null() {
        return MN_EINVAL;
    }
    if id < MN_D3D_FIRST {
        // SAFETY: Valid pointers and lengths forwarded to `family`.
        return unsafe { family(c, ring, id, io) };
    }
    let calls = calls_slice();
    let idx = id as usize;
    if idx >= calls.len() || calls[idx].name.is_null() {
        eprintln!("mn-d3d: error: no method {id}");
        return MN_EINVAL;
    }
    let call = &calls[idx];
    let t = ensure_tables();
    if TRACE_ENABLED.load(Ordering::Relaxed) {
        t.counts[idx].fetch_add(1, Ordering::Relaxed);
    }
    if len < call.params_size || (call.params_size > 0 && p.is_null()) {
        // SAFETY: `call.name` is non-null static C string (checked above).
        let call_name = unsafe { cstr_opt(call.name) }.unwrap_or("<unknown>");
        eprintln!(
            "mn-d3d: error: {call_name}: a record of {len} bytes, its params {}",
            call.params_size
        );
        return MN_EINVAL;
    }
    if !LOADED.load(Ordering::Acquire) {
        load_once();
        if !LOADED.load(Ordering::Acquire) {
            return MN_D3D_E_FAIL;
        }
    }
    // SAFETY: `c` is valid for this context.
    if unsafe { (*c).d3d_removed.load(Ordering::Relaxed) } != 0 {
        return MN_D3D_DEVICE_REMOVED;
    }
    let fc = t.fast_d3d[idx];
    let psz = (call.params_size + 7) & !7;
    if fc.ok && len >= psz && (reply.is_null() || cap >= psz) {
        // SAFETY: `idx < calls.len()`.
        if let Some(stub) = unsafe { *stubs_ptr().add(idx) } {
            let mut buf = AlignedBuf([0u8; 64]);
            if call.params_size > 0 {
                // SAFETY: `call.params_size <= 64` and `p` has at least `len >= call.params_size` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        p.cast::<u8>(),
                        buf.0.as_mut_ptr(),
                        call.params_size as usize,
                    );
                }
            }
            let mut fast_ok = true;
            for (j, &off) in fc.offs[..fc.nfields as usize].iter().enumerate() {
                // SAFETY: `off` is within `buf` (64 bytes).
                let h = unsafe {
                    ptr::read_unaligned(buf.0.as_ptr().add(off as usize).cast::<MnHandle>())
                };
                if h == 0 {
                    // `fc.ok` excludes `::Export`s, so `fc.offs[0]` is always the COM `self` handle.
                    if j == 0 {
                        return MN_STATUS_INVALID_HANDLE as i32;
                    }
                    continue;
                }
                let mut ok: c_int = 0;
                // SAFETY: `(*c).ht` is valid.
                let obj = unsafe { mn_ht_get((*c).ht, h, MN_HK_D3D, &raw mut ok) };
                if ok == 0 {
                    fast_ok = false;
                    break;
                }
                // SAFETY: `off + size_of::<*mut c_void>() <= 64`.
                unsafe {
                    ptr::write_unaligned(
                        buf.0.as_mut_ptr().add(off as usize).cast::<*mut c_void>(),
                        obj,
                    )
                };
            }
            if fast_ok {
                // SAFETY: `n` is non-null.
                unsafe { *n = 0 };
                let need_pool = mn_wm_in_batch_pool() == 0;
                let pool = if need_pool {
                    mn_wm_autorelease_push()
                } else {
                    ptr::null_mut()
                };
                let outer = CUR.get();
                CUR.set(CurCall {
                    c,
                    call: call as *const MnWmCall,
                    id,
                    sync: !reply.is_null(),
                });
                let slow_on = SLOW_LOG.load(Ordering::Relaxed);
                let t0 = if slow_on { now_us() } else { 0 };
                // SAFETY: `buf.0` contains translated params matching `call.params_size`.
                let s = unsafe { stub(buf.0.as_mut_ptr().cast::<c_void>()) } as i32;
                mark_metal_device_active();
                if slow_on {
                    record_slow(idx, now_us().wrapping_sub(t0));
                }
                CUR.set(outer);
                if need_pool {
                    // SAFETY: `pool` was just pushed on this thread.
                    unsafe { mn_wm_autorelease_pop(pool) };
                }
                if s != 0 {
                    if reply.is_null() {
                        // SAFETY: `c` is valid.
                        unsafe { (*c).failures.fetch_add(1, Ordering::SeqCst) };
                    }
                    return s;
                }
                if !reply.is_null() {
                    // SAFETY: `cap >= psz >= call.params_size` and `reply` is non-null.
                    unsafe {
                        if call.params_size > 0 {
                            ptr::copy_nonoverlapping(
                                buf.0.as_ptr(),
                                reply.cast::<u8>(),
                                call.params_size as usize,
                            );
                        }
                        for &off in &fc.offs[..fc.nfields as usize] {
                            ptr::copy_nonoverlapping(
                                p.cast::<u8>().add(off as usize),
                                reply.cast::<u8>().add(off as usize),
                                size_of::<MnHandle>(),
                            );
                        }
                        *n = psz;
                    }
                }
                return 0;
            }
        }
    }

    // SAFETY: `call.name` was verified non-null above and points to a valid NUL-terminated static C string.
    if unsafe { *call.name.cast::<u8>() != b':' } && call.nfields > 0 && !call.fields.is_null() {
        // SAFETY: `call.fields` has at least 1 entry when `call.nfields > 0`.
        let f0 = unsafe { &*call.fields };
        if f0.kind == WMF_HANDLE_IN {
            // SAFETY: `f0.offset` lies within `call.params_size <= len`.
            let self_h = unsafe {
                ptr::read_unaligned(p.cast::<u8>().add(f0.offset as usize).cast::<MnHandle>())
            };
            if self_h == 0 {
                return MN_STATUS_INVALID_HANDLE as i32;
            }
        }
    }
    // SAFETY: `idx < calls.len()`.
    let Some(stub) = (unsafe { *stubs_ptr().add(idx) }) else {
        let bit = 1u64 << (id % 64);
        if (t.said[idx / 64].fetch_or(bit, Ordering::SeqCst) & bit) == 0 {
            // SAFETY: `call.name` is non-null static C string (checked above).
            let call_name = unsafe { cstr_opt(call.name) }.unwrap_or("<unknown>");
            eprintln!("mn-d3d: error: {call_name} has no host code");
        }
        return MN_D3D_E_NOTIMPL;
    };

    let handle_out = t.has_handle_out[idx];
    let arena_backed = t.arena_create[idx];
    let outer = CUR.get();
    CUR.set(CurCall {
        c,
        call: call as *const MnWmCall,
        id,
        sync: !reply.is_null(),
    });
    let presenting = id == t.present_ids[0] || id == t.present_ids[1];
    if presenting {
        // SAFETY: `c` is valid.
        PRESENTER.store(unsafe { (*c).ctx_id }, Ordering::SeqCst);
        HOOKED.set(false);
    }
    // H8: skip the TLS memory-tracking churn when nothing can allocate from an arena
    // (`!arena_backed`) or the call is async (no reply to size arenas for). Untracked calls
    // leave `CALL` at its baseline (`creation == false`, `need == 0`), which
    // `mn_d3d_memory_end` restores after every tracked call, so the arena hooks never observe
    // stale state; `mn_d3d_memory_largest`/`_want` are only reachable from arena-rule methods.
    let track_mem = arena_backed && !reply.is_null();
    if track_mem {
        // SAFETY: `c` is valid.
        mn_d3d_memory_begin(unsafe { (*c).ctx_id }, 1);
    }
    let time_call = presenting || SLOW_LOG.load(Ordering::Relaxed);
    let t0 = if time_call { now_us() } else { 0 };
    // SAFETY: All pointers/lengths match `mn_wm_host_call_table` contract.
    let s = unsafe { mn_wm_host_call_table(c, ring, call, Some(stub), p, len, reply, cap, n) };
    mark_metal_device_active();
    if time_call {
        let us = now_us().wrapping_sub(t0);
        if us > SLOW_US {
            record_slow(idx, us);
            if presenting {
                // SAFETY: `c` is valid.
                let (cid, frames) = unsafe { ((*c).ctx_id, (*c).presented.load(Ordering::SeqCst)) };
                eprintln!(
                    "mn-d3d: slow present: ctx {cid} frame {frames} {:.1} ms",
                    us as f64 / 1000.0
                );
            }
        }
    }
    let need = if track_mem { mn_d3d_memory_end() } else { 0 };
    if presenting && s == 0 && !HOOKED.get() {
        // SAFETY: `c` is valid.
        unsafe { mn_wm_present_count(c) };
    }
    CUR.set(outer);

    let fields = if call.nfields > 0 && !call.fields.is_null() {
        // SAFETY: `call.fields` has `call.nfields` entries.
        unsafe { slice::from_raw_parts(call.fields, call.nfields as usize) }
    } else {
        &[]
    };
    if s == 0 && need == 0 && !reply.is_null() && handle_out {
        for f in fields {
            if f.kind != WMF_HANDLE_OUT {
                continue;
            }
            // SAFETY: `f.offset` lies within `reply` (`*n >= call.params_size`).
            let h = unsafe {
                ptr::read_unaligned(reply.cast::<u8>().add(f.offset as usize).cast::<MnHandle>())
            };
            if h != 0 {
                let mut ok: c_int = 0;
                // SAFETY: `(*c).ht` is valid.
                let obj = unsafe { mn_ht_get((*c).ht, h, MN_HK_D3D, &raw mut ok) };
                if !obj.is_null() {
                    // SAFETY: `obj` is live in `(*c).ht`.
                    unsafe { mn_d3d_identity_add((*c).ctx_id, obj, h) };
                }
            }
        }
    }
    if need != 0 && s == 0 && (cap as usize) >= size_of::<u64>() {
        for f in fields {
            if f.kind != WMF_HANDLE_OUT {
                continue;
            }
            // SAFETY: `f.offset` lies within `reply`.
            let h = unsafe {
                ptr::read_unaligned(reply.cast::<u8>().add(f.offset as usize).cast::<MnHandle>())
            };
            if h != 0 {
                // SAFETY: `(*c).ht` and `ring` are valid.
                let _ = unsafe { mn_ht_release((*c).ht, ring, h) };
            }
        }
        // SAFETY: `reply` has `cap >= size_of::<u64>()` and `n` is valid.
        unsafe {
            ptr::write_unaligned(reply.cast::<u64>(), need);
            *n = size_of::<u64>() as u32;
        }
        return MN_D3D_NEED_ARENA;
    }
    s
}

/// Top-level VM executor dispatcher routing `< MN_OP_D3D` to winemetal and `>= MN_OP_D3D` to D3D.
///
/// # Safety
/// `ring_state`, `p`, `reply`, and `reply_len` must satisfy the executor op ABI.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_vm_dispatch(
    ctx_id: u32,
    ring_state: *mut c_void,
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    #[cfg(all(not(test), feature = "d3d-loopback"))]
    {
        static KEEP: Once = Once::new();
        KEEP.call_once(crate::keep_ffi_exports);
    }
    if op < MN_OP_D3D {
        // SAFETY: Delegates to `mn_wm_dispatch`.
        unsafe { mn_wm_dispatch(ctx_id, ring_state, op, p, len, reply, cap, reply_len) }
    } else {
        // SAFETY: Delegates to `d3d`.
        unsafe {
            d3d(
                ctx_id,
                ring_state,
                op - MN_OP_D3D,
                CallIo {
                    p,
                    len,
                    reply,
                    cap,
                    n: reply_len,
                },
            )
        }
    }
}

/// Top-level VM executor dispatcher with 4a test ops enabled.
///
/// # Safety
/// `ring_state`, `p`, `reply`, and `reply_len` must satisfy the executor op ABI.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_vm_dispatch_test(
    ctx_id: u32,
    ring_state: *mut c_void,
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    if op < MN_OP_D3D {
        // SAFETY: Delegates to `mn_wm_dispatch_test`.
        unsafe { mn_wm_dispatch_test(ctx_id, ring_state, op, p, len, reply, cap, reply_len) }
    } else {
        // SAFETY: Delegates to `d3d`.
        unsafe {
            d3d(
                ctx_id,
                ring_state,
                op - MN_OP_D3D,
                CallIo {
                    p,
                    len,
                    reply,
                    cap,
                    n: reply_len,
                },
            )
        }
    }
}

unsafe extern "C" fn progress(ctx_id: u32, ring_state: *mut c_void) {
    if let Some(f) = mn_wm_hooks.progress {
        // SAFETY: Forwards to `mn_wm_hooks.progress`.
        unsafe { f(ctx_id, ring_state) };
    }
}

unsafe extern "C" fn ring_end(ctx_id: u32, ring_state: *mut c_void) {
    if let Some(f) = mn_wm_hooks.ring_end {
        // SAFETY: Forwards to `mn_wm_hooks.ring_end`.
        unsafe { f(ctx_id, ring_state) };
    }
}

unsafe extern "C" fn context_end(ctx_id: u32) {
    if LOADED.load(Ordering::Acquire) {
        let idle = D3D11_WAIT_IDLE.load(Ordering::Acquire);
        if !idle.is_null() {
            // SAFETY: `MTLD3D11WaitIdle` has C signature `fn() -> c_int`.
            let f: unsafe extern "C" fn() -> c_int = unsafe { transmute(idle) };
            // SAFETY: Calling `MTLD3D11WaitIdle` before releasing context objects.
            if unsafe { f() } == 0 {
                eprintln!(
                    "mn-d3d: error: native DXMT's D3D11 compiles still ran 10 s after a context's end"
                );
            }
        }
    }
    if let Some(f) = mn_wm_hooks.context_end {
        // SAFETY: Forwards to `mn_wm_hooks.context_end`.
        unsafe { f(ctx_id) };
    }
    mn_d3d_arenas_end(ctx_id);
    mn_d3d_events_end(ctx_id);
    mn_d3d_windows_end(ctx_id);
    evict_shown_handler(ctx_id);
    slow_out();
    trace_out(ctx_id);
}

unsafe extern "C" fn is_queue_op(op: u32) -> c_int {
    if op < MN_OP_D3D {
        return 1;
    }
    let id = (op - MN_OP_D3D) as usize;
    let t = ensure_tables();
    if id >= t.queue_op_table.len() {
        return 1;
    }
    c_int::from(t.queue_op_table[id])
}

unsafe extern "C" fn mn_d3d_needs_drain_others(op: u32) -> c_int {
    if op < MN_OP_D3D {
        return 1;
    }
    let id = (op - MN_OP_D3D) as usize;
    let t = ensure_tables();
    if id >= t.no_drain_others.len() {
        return 1;
    }
    c_int::from(!t.no_drain_others[id])
}

/// Executor hooks for the combined winemetal + Direct3D host dispatcher.
#[cfg_attr(
    test,
    expect(non_upper_case_globals, reason = "C ABI exported symbol name")
)]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static mn_vm_hooks: MnExecutorHooks = MnExecutorHooks {
    progress: Some(progress),
    context_end: Some(context_end),
    ring_end: Some(ring_end),
    pool_push: Some(mn_wm_batch_pool_push),
    pool_pop: Some(mn_wm_batch_pool_pop),
    is_queue_op: Some(is_queue_op),
    needs_drain_others: Some(mn_d3d_needs_drain_others),
};

#[cfg(test)]
pub(crate) fn with_test_ctx<R>(ctx_id: u32, f: impl FnOnce() -> R) -> R {
    let mut ctx = MnWmCtx {
        ctx_id,
        ht: ptr::null_mut(),
        failures: AtomicU64::new(0),
        presented: AtomicU64::new(0),
        notify: core::sync::atomic::AtomicPtr::new(ptr::null_mut()),
        d3d_removed: AtomicU32::new(0),
        refused_said: AtomicU32::new(0),
        nil_present_logs: AtomicU32::new(0),
    };
    let outer = CUR.get();
    CUR.set(CurCall {
        c: &raw mut ctx,
        call: ptr::null(),
        id: 0,
        sync: true,
    });
    let r = f();
    CUR.set(outer);
    r
}

#[cfg(test)]
mod tests;

#[cfg(test)]
unsafe fn mn_d3d_native_release(_obj: *mut c_void) {}

#[cfg(test)]
unsafe fn mn_d3d_native_query(_obj: *mut c_void, _iid: *const u8, _out: *mut *mut c_void) -> i32 {
    MN_D3D_E_FAIL
}

#[cfg(test)]
unsafe fn mn_d3d_native_blob(_obj: *mut c_void, _size: *mut u64) -> *const c_void {
    ptr::null()
}

#[cfg(test)]
unsafe fn mn_d3d_identity_add(_ctx_id: u32, _obj: *mut c_void, _handle: u64) {}

#[cfg(test)]
unsafe fn mn_d3d_identity_drop(_obj: *mut c_void) {}

#[cfg(test)]
unsafe fn mn_d3d_identity_of(_ctx_id: u32, _obj: *mut c_void) -> u64 {
    0
}

#[cfg(test)]
unsafe fn mn_d3d_answers(_obj: *mut c_void, _iface: c_int, _out: *mut u64) {}

#[cfg(test)]
unsafe fn mn_d3d_iface_of(_iid: *const c_void) -> c_int {
    -1
}
