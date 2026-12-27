//! Executor handler and lifecycle hooks for winemetal ops (`vm/metal/wm/host/dispatch.m`).

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::executor::MnExecutorHooks;
use crate::ring::{MnMark, MN_ENOSYS};

use super::htable::{mn_ht_free, mn_ht_new, mn_ht_ring_end, mn_ht_set_encoder_closer, mn_ht_sweep};
use super::invoke::{mn_wm_end_encoder, mn_wm_release_object};
use super::marshal::{
    mn_wm_batch_pool_pop, mn_wm_batch_pool_push, mn_wm_host_call, mn_wm_ring_end,
};
use super::memory::mn_wm_ctx_end;
use super::present::{mn_wm_present_probe, probing};
use super::types::{MnHtRings, MnWmCtx, MN_OP_WM, MN_STATUS_UNSUCCESSFUL, MN_WM_NOTIFY_ATTACH};

#[cfg(not(test))]
extern "C" {
    fn mn_executor_snapshot(
        ctx_id: u32,
        except: *mut c_void,
        marks: *mut MnMark,
        cap: usize,
    ) -> usize;
    fn mn_executor_passed(ctx_id: u32, marks: *const MnMark, n: usize) -> c_int;
}

#[cfg(test)]
unsafe fn mn_executor_snapshot(
    ctx_id: u32,
    except: *mut c_void,
    marks: *mut MnMark,
    cap: usize,
) -> usize {
    // SAFETY: Unit tests delegate directly to `crate::executor::snapshot`.
    unsafe { crate::executor::snapshot(ctx_id, except, marks, cap) }
}

#[cfg(test)]
unsafe fn mn_executor_passed(ctx_id: u32, marks: *const MnMark, n: usize) -> c_int {
    // SAFETY: Unit tests delegate directly to `crate::executor::passed`.
    c_int::from(unsafe { crate::executor::passed(ctx_id, marks, n) })
}

struct Ctx {
    wm: MnWmCtx,
    rings: MnHtRings,
}

struct SendCtxPtr(*mut Ctx);
// SAFETY: `Ctx` synchronizes mutable access through `MnHt`'s internal mutex/atomics,
// `MnWmCtx`'s atomics, and `CTXS` mutex for context list membership.
unsafe impl Send for SendCtxPtr {}

static CTXS: Mutex<Vec<SendCtxPtr>> = Mutex::new(Vec::new());

#[inline]
fn lock_ctxs() -> MutexGuard<'static, Vec<SendCtxPtr>> {
    CTXS.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C" fn snapshot_cb(
    p: *mut c_void,
    except: *mut c_void,
    marks: *mut MnMark,
    cap: usize,
) -> usize {
    // SAFETY: `p` is the `Ctx` pointer stored in `rings.ctx`.
    let c = unsafe { &*p.cast::<Ctx>() };
    // SAFETY: `marks` has capacity `cap`.
    unsafe { mn_executor_snapshot(c.wm.ctx_id, except, marks, cap) }
}

unsafe extern "C" fn passed_cb(p: *mut c_void, marks: *const MnMark, n: usize) -> c_int {
    // SAFETY: `p` is the `Ctx` pointer stored in `rings.ctx`.
    let c = unsafe { &*p.cast::<Ctx>() };
    // SAFETY: `marks` has `n` elements.
    unsafe { mn_executor_passed(c.wm.ctx_id, marks, n) }
}

unsafe fn ctx_of(ctx_id: u32, ring_state: *mut c_void) -> *mut Ctx {
    if ring_state.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ring_state` word 0 caches this ring's `*mut Ctx`.
    let cached = ring_state.cast::<*mut Ctx>();
    // SAFETY: Single-owner access to this ring's `ring_state` word 0.
    let existing = unsafe { *cached };
    if !existing.is_null() {
        return existing;
    }

    let mut guard = lock_ctxs();
    let mut found = guard
        .iter()
        .find(|entry| {
            // SAFETY: Entries in `CTXS` are live until removed by `context_end`.
            unsafe { (*entry.0).wm.ctx_id == ctx_id }
        })
        .map_or(ptr::null_mut(), |entry| entry.0);

    if found.is_null() {
        let mut c = Box::new(Ctx {
            wm: MnWmCtx {
                ctx_id,
                ht: ptr::null_mut(),
                failures: AtomicU64::new(0),
                presented: AtomicU64::new(0),
                notify: AtomicPtr::new(ptr::null_mut()),
                d3d_removed: AtomicU32::new(0),
                refused_said: AtomicU32::new(0),
                nil_present_logs: AtomicU32::new(0),
            },
            rings: MnHtRings {
                ctx: ptr::null_mut(),
                snapshot: Some(snapshot_cb),
                passed: Some(passed_cb),
            },
        });
        let raw_c: *mut Ctx = &raw mut *c;
        c.rings.ctx = raw_c.cast::<c_void>();
        // SAFETY: `c.rings` points to valid callbacks and stays pinned in `Box` at `raw_c`.
        let ht = unsafe { mn_ht_new(&raw const c.rings, Some(mn_wm_release_object)) };
        if !ht.is_null() {
            // SAFETY: `ht` is valid.
            unsafe { mn_ht_set_encoder_closer(ht, Some(mn_wm_end_encoder)) };
            c.wm.ht = ht;
            let leaked = Box::into_raw(c);
            guard.push(SendCtxPtr(leaked));
            found = leaked;
        }
    }
    drop(guard);

    // SAFETY: `cached` is writable (`ring_state` word 0).
    unsafe { *cached = found };
    found
}

/// Returns (creating on first call) the winemetal context for `ctx_id`, cached in `ring_state[0]`.
///
/// # Safety
/// `ring_state` must point to an 8-word ring state buffer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_context(ctx_id: u32, ring_state: *mut c_void) -> *mut MnWmCtx {
    // SAFETY: `ring_state` is valid per caller.
    let c = unsafe { ctx_of(ctx_id, ring_state) };
    if c.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `c` is a live `Ctx`.
        unsafe { &raw mut (*c).wm }
    }
}

/// Dispatches winemetal ops (`MN_OP_WM ..= MN_OP_WM + MN_WM_NOTIFY_ATTACH`) to `mn_wm_host_call`.
///
/// # Safety
/// `ring_state`, `p`, `reply` (when non-null), and `reply_len` must satisfy the executor op ABI.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_dispatch(
    ctx_id: u32,
    ring_state: *mut c_void,
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    if !(MN_OP_WM..=MN_OP_WM + MN_WM_NOTIFY_ATTACH).contains(&op) {
        return MN_ENOSYS;
    }
    // SAFETY: `ring_state` is valid.
    let c = unsafe { ctx_of(ctx_id, ring_state) };
    if c.is_null() {
        return MN_STATUS_UNSUCCESSFUL as i32;
    }
    // SAFETY: `c` and buffers are valid.
    unsafe {
        mn_wm_host_call(
            &raw mut (*c).wm,
            ring_state,
            op - MN_OP_WM,
            p,
            len,
            reply,
            cap,
            reply_len,
        )
    }
}

/// Dispatches winemetal ops (`>= MN_OP_WM`) or 4a test ops (`< MN_OP_WM`).
///
/// # Safety
/// `ring_state`, `p`, `reply` (when non-null), and `reply_len` must satisfy the executor op ABI.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_dispatch_test(
    ctx_id: u32,
    ring_state: *mut c_void,
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    if op >= MN_OP_WM {
        // SAFETY: Delegates to `mn_wm_dispatch`.
        unsafe { mn_wm_dispatch(ctx_id, ring_state, op, p, len, reply, cap, reply_len) }
    } else {
        // SAFETY: Delegates to `crate::testops::mn_testops`.
        unsafe { crate::testops::mn_testops(ctx_id, ring_state, op, p, len, reply, cap, reply_len) }
    }
}

/// Probes a native DXMT present on `ctx_id` while holding the contexts lock.
///
/// # Safety
/// `cmdbuf` and `drawable` must be null or valid Metal objects.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_present_probe_of(
    ctx_id: u32,
    cmdbuf: *mut c_void,
    drawable: *mut c_void,
) {
    // H3: probing off (the common case) or a null object makes `mn_wm_present_probe` a no-op;
    // bail before taking the global `CTXS` lock and scanning for `ctx_id`.
    if !probing() || cmdbuf.is_null() || drawable.is_null() {
        return;
    }
    let guard = lock_ctxs();
    let wm = guard
        .iter()
        .find(|entry| {
            // SAFETY: Entries in `CTXS` are live while `guard` is held.
            unsafe { (*entry.0).wm.ctx_id == ctx_id }
        })
        .map_or(ptr::null_mut(), |entry| {
            // SAFETY: `entry.0` is a live `Ctx`.
            unsafe { &raw mut (*entry.0).wm }
        });
    // SAFETY: `guard` keeps `wm` alive until `mn_wm_present_probe` returns.
    unsafe { mn_wm_present_probe(wm, cmdbuf, drawable) };
}

unsafe extern "C" fn progress(_ctx_id: u32, ring_state: *mut c_void) {
    if ring_state.is_null() {
        return;
    }
    // SAFETY: `ring_state` word 0 holds cached `*mut Ctx`.
    let c = unsafe { *ring_state.cast::<*mut Ctx>() };
    if !c.is_null() {
        // SAFETY: `(*c).wm.ht` is valid while the context is alive.
        unsafe { mn_ht_sweep((*c).wm.ht, ring_state) };
    }
}

unsafe extern "C" fn ring_end(_ctx_id: u32, ring_state: *mut c_void) {
    if ring_state.is_null() {
        return;
    }
    // SAFETY: `ring_state` word 0 holds cached `*mut Ctx`.
    let c = unsafe { *ring_state.cast::<*mut Ctx>() };
    if !c.is_null() {
        // SAFETY: `(*c).wm.ht` is valid.
        unsafe { mn_ht_ring_end((*c).wm.ht, ring_state) };
    }
    // SAFETY: Frees marshaller arena in `ring_state` word 1.
    unsafe { mn_wm_ring_end(ring_state) };
}

/// winemac's mn_window_hide(), resolved lazily via dlsym (NULL is not cached, so a late mn_wm_load resolves
/// cleanly). Matches the dlsym pattern in vm/d3d/host/src/window.rs and vm/host/src/input.rs.
static HIDE_FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Hides the VM window (winemac's mn_window_hide) when the guest's last GPU context ends, so it does not linger
/// frozen through the power-off tail. A no-op until winemac.so is loaded (the symbol resolves then).
fn hide_window_if_loaded() {
    let mut hide = HIDE_FN.load(Ordering::Acquire);
    if hide.is_null() {
        // SAFETY: RTLD_DEFAULT and a static NUL-terminated symbol name are valid for dlsym.
        hide = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mn_window_hide".as_ptr()) };
        if !hide.is_null() {
            HIDE_FN.store(hide, Ordering::Release);
        }
    }
    if !hide.is_null() {
        // SAFETY: mn_window_hide has the C signature void (*)(void).
        let f: unsafe extern "C" fn() = unsafe { core::mem::transmute(hide) };
        // SAFETY: calling the resolved mn_window_hide, a non-blocking dispatch onto the main queue.
        unsafe { f() };
    }
}

unsafe extern "C" fn context_end(ctx_id: u32) {
    let removed = {
        let mut guard = lock_ctxs();
        let pos = guard.iter().position(|entry| {
            // SAFETY: Entries in `CTXS` are live while `guard` is held.
            unsafe { (*entry.0).wm.ctx_id == ctx_id }
        });
        pos.map(|idx| guard.swap_remove(idx).0)
    };
    let Some(c) = removed else {
        return;
    };
    // SAFETY: `c` was removed from `CTXS` and all rings of `ctx_id` have stopped.
    unsafe {
        let presented = (*c).wm.presented.load(Ordering::SeqCst);
        if presented != 0 {
            eprintln!("mn-present: context {ctx_id}: {presented} drawables presented");
        }
        mn_ht_free((*c).wm.ht);
        mn_wm_ctx_end(&raw mut (*c).wm);
        drop(Box::from_raw(c));
    }
    // The guest's last GPU context ended (the game exited or crashed): hide the VM window so it does not linger
    // frozen through the power-off tail. A secondary context ending while another is live leaves CTXS non-empty,
    // and winemac's SHOW_EPOCH guards a hide already in flight against a new context attaching meanwhile.
    if lock_ctxs().is_empty() {
        hide_window_if_loaded();
    }
}

#[allow(non_upper_case_globals)]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static mn_wm_hooks: MnExecutorHooks = MnExecutorHooks {
    progress: Some(progress),
    context_end: Some(context_end),
    ring_end: Some(ring_end),
    pool_push: Some(mn_wm_batch_pool_push),
    pool_pop: Some(mn_wm_batch_pool_pop),
    is_queue_op: None,
    needs_drain_others: None,
};

#[cfg(test)]
mod tests {
    use super::super::types::{MnWmStats, MN_WM_STATS};
    use super::*;
    use crate::ring::MN_OP_TEST_ECHO;
    use core::mem::size_of;

    #[test]
    fn context_cache_stats_and_testops_dispatch() {
        let _guard = super::super::tests::test_lock();
        let mut ring_state = [0u64; 8];
        let mut reply = [0u8; 64];
        let mut reply_len = 0u32;

        // Op below MN_OP_WM in mn_wm_dispatch returns MN_ENOSYS.
        // SAFETY: Valid buffers.
        assert_eq!(
            unsafe {
                mn_wm_dispatch(
                    777,
                    ring_state.as_mut_ptr().cast(),
                    MN_OP_TEST_ECHO,
                    ptr::null(),
                    0,
                    reply.as_mut_ptr().cast(),
                    reply.len() as u32,
                    &raw mut reply_len,
                )
            },
            MN_ENOSYS
        );

        // mn_wm_dispatch_test routes < MN_OP_WM to mn_testops.
        let msg = b"ping";
        // SAFETY: Valid buffers for `MN_OP_TEST_ECHO`.
        assert_eq!(
            unsafe {
                mn_wm_dispatch_test(
                    777,
                    ring_state.as_mut_ptr().cast(),
                    MN_OP_TEST_ECHO,
                    msg.as_ptr().cast(),
                    msg.len() as u32,
                    reply.as_mut_ptr().cast(),
                    reply.len() as u32,
                    &raw mut reply_len,
                )
            },
            0
        );
        assert_eq!(reply_len as usize, msg.len());
        assert_eq!(&reply[..msg.len()], msg);

        // MN_WM_STATS creates and caches context in ring_state[0].
        // SAFETY: Valid buffers for `MN_WM_STATS`.
        assert_eq!(
            unsafe {
                mn_wm_dispatch(
                    777,
                    ring_state.as_mut_ptr().cast(),
                    MN_OP_WM + MN_WM_STATS,
                    ptr::null(),
                    0,
                    reply.as_mut_ptr().cast(),
                    reply.len() as u32,
                    &raw mut reply_len,
                )
            },
            0
        );
        assert_eq!(reply_len as usize, size_of::<MnWmStats>());
        assert_ne!(ring_state[0], 0);
        // SAFETY: `mn_wm_context` returns cached context.
        let ctx_ptr = unsafe { mn_wm_context(777, ring_state.as_mut_ptr().cast()) };
        assert!(!ctx_ptr.is_null());
        assert_eq!(unsafe { (*ctx_ptr).ctx_id }, 777);

        // Cleanup ring & context via hooks.
        // SAFETY: Hooks called with valid `ctx_id` and `ring_state`.
        unsafe {
            mn_wm_hooks.ring_end.unwrap()(777, ring_state.as_mut_ptr().cast());
            mn_wm_hooks.context_end.unwrap()(777);
        }
    }

    static HIDE_CALLS: AtomicU32 = AtomicU32::new(0);

    /// Stands in for winemac's mn_window_hide so the test observes the hide without the dylib loaded.
    unsafe extern "C" fn mock_mn_window_hide() {
        HIDE_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn hide_window_only_when_the_last_context_ends() {
        let _guard = super::super::tests::test_lock();
        // A counting mock stands in for winemac's mn_window_hide (the real slot is restored afterward).
        let prev = HIDE_FN.swap(mock_mn_window_hide as *mut c_void, Ordering::SeqCst);
        HIDE_CALLS.store(0, Ordering::SeqCst);
        let mut ring_a = [0u64; 8];
        let mut ring_b = [0u64; 8];
        // Two live contexts (ctx 801, ctx 802), each cached in its own ring_state.
        // SAFETY: valid 8-word ring_state buffers.
        unsafe {
            assert!(!mn_wm_context(801, ring_a.as_mut_ptr().cast()).is_null());
            assert!(!mn_wm_context(802, ring_b.as_mut_ptr().cast()).is_null());
        }
        // Ending one while the other is live must not hide the window.
        // SAFETY: context_end with a live ctx_id while another context is still live.
        unsafe { mn_wm_hooks.context_end.unwrap()(801) };
        assert_eq!(
            HIDE_CALLS.load(Ordering::SeqCst),
            0,
            "hid while ctx 802 was still live"
        );
        // An unknown context must not hide.
        // SAFETY: context_end with an ctx_id that was never created.
        unsafe { mn_wm_hooks.context_end.unwrap()(999) };
        assert_eq!(
            HIDE_CALLS.load(Ordering::SeqCst),
            0,
            "hid on an unknown context"
        );
        // Ending the last context hides exactly once.
        // SAFETY: context_end with the last live ctx_id.
        unsafe { mn_wm_hooks.context_end.unwrap()(802) };
        assert_eq!(
            HIDE_CALLS.load(Ordering::SeqCst),
            1,
            "did not hide when the last context ended"
        );
        // Restore the real (initially null) slot so later runs dlsym cleanly.
        HIDE_FN.store(prev, Ordering::SeqCst);
    }
}
