//! Shared-event listener wrapper (`vm/metal/wm/host/events.m`).
//!
//! Each guest shared-event listener gets a dedicated host thread running
//! `winemetal`'s slot 109 run loop; callbacks on that thread trigger the stand-in
//! `NtSetEvent` hook, posting `MN_NOTIFY_EVENT` to the listener's notify queue.

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::htable::mn_ht_release;
use super::invoke::mn_wm_invoke;
use super::loader::mn_wm_set_event_hook;
use super::memory::{mn_notifyq_new, mn_notifyq_post, mn_notifyq_put};
use super::types::{
    MnHandle, MnNotifyq, MnWmState, NtStatus, ObjHandle, UnixcallGenericObjNoret,
    UnixcallGenericObjRet, UnixcallMtlSharedEventSetEvent, UnixcallMtlSharedEventSetEventAtValues,
    MN_NOTIFY_EVENT, MN_NOTIFY_STOP, MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_IMPLEMENTED,
    MN_STATUS_UNSUCCESSFUL,
};

struct Listener {
    real: AtomicPtr<c_void>,
    q: AtomicPtr<MnNotifyq>,
    thread: Mutex<Option<JoinHandle<()>>>,
    started: AtomicBool,
    stopped: AtomicBool,
}

// SAFETY: `Listener` shares `real` and `q` across the listener thread and control threads via atomics.
unsafe impl Send for Listener {}
// SAFETY: `Listener` synchronizes thread handle via `Mutex` and flags/pointers via atomics.
unsafe impl Sync for Listener {}

std::thread_local! {
    static THREAD_Q: Cell<*mut MnNotifyq> = const { Cell::new(ptr::null_mut()) };
}

unsafe extern "C" fn on_nt_event(nt_event: u64) {
    let q = THREAD_Q.with(Cell::get);
    if !q.is_null() {
        // SAFETY: `q` is retained by the listener running on this thread.
        unsafe { mn_notifyq_post(q, MN_NOTIFY_EVENT, nt_event) };
    }
}

fn stop_listener(w: &Listener) {
    if w.stopped.swap(true, Ordering::SeqCst) {
        return;
    }
    if w.started.load(Ordering::SeqCst) {
        let real = w.real.load(Ordering::Acquire);
        // `winemetal`'s listener stores its `CFRunLoopRef` in its first pointer-sized field once slot 109 starts it.
        let runloop = real.cast::<AtomicPtr<c_void>>();
        let mut i = 0;
        // SAFETY: `real` is a valid winemetal listener whose first field is an atomic `CFRunLoopRef` pointer.
        while !runloop.is_null()
            && unsafe { (*runloop).load(Ordering::SeqCst) }.is_null()
            && i < 5000
        {
            i += 1;
            thread::sleep(Duration::from_millis(1));
        }
        // SAFETY: `runloop` points to `real`'s first field when `real` is non-null.
        let has_runloop =
            !runloop.is_null() && !unsafe { (*runloop).load(Ordering::SeqCst) }.is_null();
        if has_runloop {
            let mut a = UnixcallGenericObjNoret {
                handle: real as usize as u64,
            };
            // SAFETY: Slot 110 stops `real`'s run loop.
            unsafe { mn_wm_invoke(110, (&raw mut a).cast::<c_void>()) };
            let jh = w.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(handle) = jh {
                let _ = handle.join();
            }
        } else {
            eprintln!("mn-winemetal: a listener never started its run loop: left running");
            // Dropping the `JoinHandle` detaches the thread, matching `pthread_detach`.
            let _ = w.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
    // SAFETY: `w.q` is null or a valid retained `MnNotifyq`.
    unsafe { mn_notifyq_post(w.q.load(Ordering::Acquire), MN_NOTIFY_STOP, 0) };
}

/// Stops and frees a listener wrapper (`MN_HK_LISTENER` release callback).
///
/// # Safety
/// `obj` must be null or a pointer previously allocated by slot 108 in `mn_wm_listener_special`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_listener_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    // SAFETY: `obj` was created with `Box::into_raw` in slot 108.
    let w = unsafe { Box::from_raw(obj.cast::<Listener>()) };
    stop_listener(&w);
    // SAFETY: `w.q` is a valid retained `MnNotifyq`.
    unsafe { mn_notifyq_put(w.q.load(Ordering::Acquire)) };
}

/// Handles shared-event listener special slots (`104`, `108`, `109`, `110`, `146`).
///
/// # Safety
/// `k` must point to a valid `MnWmState` for one of the listener slots.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_listener_special(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` points to a valid `MnWmState`.
    let state = unsafe { &*k };
    match state.slot {
        108 => {
            static HOOKED: AtomicBool = AtomicBool::new(false);
            if !HOOKED.swap(true, Ordering::SeqCst) {
                mn_wm_set_event_hook(Some(on_nt_event));
            }
            if state.data.is_null()
                || state.data_len as usize != size_of::<u64>()
                || state.p.is_null()
            {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.data` has `size_of::<u64>()` readable bytes.
            let blob = unsafe { ptr::read_unaligned(state.data.cast::<u64>()) };
            // SAFETY: `state.c` is valid.
            let q = unsafe { mn_notifyq_new(state.c, blob) };
            if q.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is `UnixcallGenericObjRet`.
            let a = unsafe { &mut *(state.p.cast::<UnixcallGenericObjRet>()) };
            // SAFETY: Invoking slot 108 (`SharedEventListener_create`).
            let s = unsafe { mn_wm_invoke(108, state.p.cast::<c_void>()) };
            if s != 0 || a.ret == 0 {
                // SAFETY: `q` was created by `mn_notifyq_new`.
                unsafe { mn_notifyq_put(q) };
                return s;
            }
            let w = Box::new(Listener {
                real: AtomicPtr::new(a.ret as usize as *mut c_void),
                q: AtomicPtr::new(q),
                thread: Mutex::new(None),
                started: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
            });
            a.ret = Box::into_raw(w) as usize as u64;
            0
        }
        109 => {
            if state.p.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is `UnixcallGenericObjNoret`.
            let w_ptr = unsafe { (*(state.p.cast::<UnixcallGenericObjNoret>())).handle } as usize
                as *const Listener;
            if w_ptr.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `w_ptr` is a live `Listener` translated from the handle table.
            let w = unsafe { &*w_ptr };
            if w.started.swap(true, Ordering::SeqCst) {
                return 0;
            }
            let real_addr = w.real.load(Ordering::Acquire) as usize;
            let q_addr = w.q.load(Ordering::Acquire) as usize;
            match thread::Builder::new().spawn(move || {
                THREAD_Q.with(|c| c.set(q_addr as *mut MnNotifyq));
                let mut a = UnixcallGenericObjNoret {
                    handle: real_addr as u64,
                };
                // SAFETY: Slot 109 (`SharedEventListener_start`) runs until slot 110 stops the run loop.
                unsafe { mn_wm_invoke(109, (&raw mut a).cast::<c_void>()) };
                THREAD_Q.with(|c| c.set(ptr::null_mut()));
            }) {
                Ok(handle) => {
                    *w.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    0
                }
                Err(_) => {
                    w.started.store(false, Ordering::SeqCst);
                    MN_STATUS_UNSUCCESSFUL
                }
            }
        }
        110 => {
            if state.p.is_null() || state.rec.is_null() || state.c.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is `UnixcallGenericObjNoret`.
            let w_ptr = unsafe { (*(state.p.cast::<UnixcallGenericObjNoret>())).handle } as usize
                as *const Listener;
            if w_ptr.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `w_ptr` is a live `Listener` translated from the handle table.
            stop_listener(unsafe { &*w_ptr });
            // SAFETY: `state.rec` begins with `MnHandle` and `state.c` is valid.
            let h = unsafe { ptr::read_unaligned(state.rec.cast::<MnHandle>()) };
            // SAFETY: Releasing the guest handle in `state.c`'s handle table.
            unsafe { mn_ht_release((*state.c).ht, state.ring, h) };
            0
        }
        104 => {
            if state.p.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is `UnixcallMtlSharedEventSetEvent`.
            let a = unsafe { &mut *(state.p.cast::<UnixcallMtlSharedEventSetEvent>()) };
            let w_ptr = a.shared_event_listener as usize as *const Listener;
            if w_ptr.is_null() || a.shared_event == 0 {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `w_ptr` is a live `Listener` wrapper.
            a.shared_event_listener =
                unsafe { (*w_ptr).real.load(Ordering::Acquire) } as usize as u64;
            // SAFETY: Invoking slot 104 (`MTLSharedEvent_setWin32EventAtValue`).
            unsafe { mn_wm_invoke(104, state.p.cast::<c_void>()) }
        }
        146 => {
            if state.p.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is `UnixcallMtlSharedEventSetEventAtValues`.
            let a = unsafe { &mut *(state.p.cast::<UnixcallMtlSharedEventSetEventAtValues>()) };
            let w_ptr = a.shared_event_listener as usize as *const Listener;
            let events = a.shared_events.ptr.cast::<ObjHandle>();
            if w_ptr.is_null() || (a.count != 0 && (events.is_null() || a.values.ptr.is_null())) {
                return MN_STATUS_INVALID_PARAMETER;
            }
            for i in 0..(a.count as usize) {
                // SAFETY: `events` points to `a.count` valid `ObjHandle` values.
                if unsafe { *events.add(i) } == 0 {
                    return MN_STATUS_INVALID_PARAMETER;
                }
            }
            // SAFETY: `w_ptr` is a live `Listener` wrapper.
            a.shared_event_listener =
                unsafe { (*w_ptr).real.load(Ordering::Acquire) } as usize as u64;
            // SAFETY: Invoking slot 146 (`MTLSharedEvent_setWin32EventAtValues`).
            unsafe { mn_wm_invoke(146, state.p.cast::<c_void>()) }
        }
        _ => MN_STATUS_NOT_IMPLEMENTED,
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::{MnNotify, MnWmCtx};
    use super::*;
    use crate::ring::MN_RING_BLOB_BYTES;
    use core::sync::atomic::{AtomicU32, AtomicU64};

    #[test]
    fn on_nt_event_posts_when_thread_q_set() {
        let _guard = super::super::tests::test_lock();

        // SAFETY: Anonymous shared mapping for test notify blob.
        let p = unsafe {
            libc::mmap(
                ptr::null_mut(),
                MN_RING_BLOB_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_SHARED,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);

        static TEST_OPS: AtomicPtr<crate::executor::MnDxmtOps> = AtomicPtr::new(ptr::null_mut());
        unsafe extern "C" fn set_ops(o: *const crate::executor::MnDxmtOps) {
            TEST_OPS.store(o.cast_mut(), Ordering::SeqCst);
        }
        unsafe extern "C" fn fence_done(_c: u32, _r: u32, _f: u64) {}

        // SAFETY: Register test blob with executor.
        unsafe {
            crate::executor::start_with_dxmt(None, ptr::null(), set_ops, fence_done);
            let ops = &*TEST_OPS.load(Ordering::SeqCst);
            ops.context_create.unwrap()(ops.ctx, 88);
            ops.blob_created.unwrap()(ops.ctx, 88, 701, p, MN_RING_BLOB_BYTES as u64);
        }

        let mut ctx = MnWmCtx {
            ctx_id: 88,
            ht: ptr::null_mut(),
            failures: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            notify: AtomicPtr::new(ptr::null_mut()),
            d3d_removed: AtomicU32::new(0),
            refused_said: AtomicU32::new(0),
            nil_present_logs: AtomicU32::new(0),
        };
        // SAFETY: `ctx` is valid and blob 701 is registered.
        let q = unsafe { mn_notifyq_new(&raw mut ctx, 701) };
        assert!(!q.is_null());

        // No TLS queue -> no-op.
        // SAFETY: Test hook call.
        unsafe { on_nt_event(0x1111) };
        // SAFETY: `p` holds `MnNotify`.
        let n = unsafe { &*p.cast::<MnNotify>() };
        assert_eq!(n.head.load(Ordering::Acquire), 0);

        // With TLS queue set -> posts MN_NOTIFY_EVENT.
        THREAD_Q.with(|c| c.set(q));
        // SAFETY: Test hook call.
        unsafe { on_nt_event(0x2222) };
        THREAD_Q.with(|c| c.set(ptr::null_mut()));
        assert_eq!(n.head.load(Ordering::Acquire), 1);
        assert_eq!(n.recs[0].msg_type, MN_NOTIFY_EVENT);
        assert_eq!(n.recs[0].value, 0x2222);

        // Listener release posts MN_NOTIFY_STOP and drops queue ref.
        let w = Box::new(Listener {
            real: AtomicPtr::new(ptr::null_mut()),
            q: AtomicPtr::new(q),
            thread: Mutex::new(None),
            started: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        });
        // SAFETY: `w` was allocated with `Box::into_raw`.
        unsafe { mn_wm_listener_release(Box::into_raw(w).cast::<c_void>()) };
        assert_eq!(n.head.load(Ordering::Acquire), 2);
        assert_eq!(n.recs[1].msg_type, MN_NOTIFY_STOP);

        // SAFETY: Cleanup executor context and blob.
        unsafe {
            let ops = &*TEST_OPS.load(Ordering::SeqCst);
            ops.context_destroy.unwrap()(ops.ctx, 88);
            ops.blob_destroyed.unwrap()(ops.ctx, 88, 701, p, MN_RING_BLOB_BYTES as u64);
        }
    }
}
