//! Direct3D notify queues, fence mirror slots, and Win32 relay events (`vm/d3d/host/events.c`).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use mn_metal_host::wm::types::{MnNotifyq, MnWmCtx, MN_NOTIFY_EVENT, MN_NOTIFY_SET};

use crate::types::{
    MnWin32Handle, MN_D3D_MIRROR_DRAWABLES, MN_WIN32_EVENT, MN_WIN32_FILE, MN_WIN32_RELAY,
    MN_WIN32_SEMAPHORE, MN_WIN32_THREAD,
};

#[cfg(not(test))]
use mn_metal_host::wm::memory::{mn_notifyq_new, mn_notifyq_post, mn_notifyq_put};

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
    fn mn_d3d_fence_completed(obj: *mut c_void) -> u64;
}

struct Events {
    refs: AtomicI32,
    ctx_id: u32,
    q: *mut MnNotifyq,
    mirror: *mut AtomicU64,
    shown_event: AtomicU64,
    hold: *mut c_void,
    slots: u64,
    next: u64,
    relays: *mut Relay,
}

#[derive(Clone, Copy)]
struct RelayTarget {
    obj: *mut c_void,
    slot: *mut AtomicU64,
    value: u64,
}

struct Relay {
    e: AtomicPtr<Events>,
    guest_event: u64,
    any: bool,
    prev: UnsafeCell<*mut Relay>,
    next: UnsafeCell<*mut Relay>,
    targets: Vec<RelayTarget>,
}

// SAFETY: `Relay.prev` and `Relay.next` are mutated exclusively under `STATE` mutex; `targets` is
// immutable after arming under `STATE` mutex; `e` is atomic.
unsafe impl Sync for Relay {}
// SAFETY: `Relay` pointers are transferred across threads via `MnWin32Handle` and `STATE`.
unsafe impl Send for Relay {}

struct Fence {
    obj: *mut c_void,
    e: *mut Events,
    slot: u64,
}

struct EventsState {
    all: Vec<*mut Events>,
    fence_table: [Vec<Fence>; 256],
}

// SAFETY: All raw pointers in `EventsState` (`Events`, `Fence.obj`) are synchronized by `STATE`.
unsafe impl Send for EventsState {}

static STATE: Mutex<EventsState> = Mutex::new(EventsState {
    all: Vec::new(),
    fence_table: [const { Vec::new() }; 256],
});
static LIVE: AtomicI32 = AtomicI32::new(0);
static FENCE_BUCKETS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

#[inline]
fn lock_state() -> MutexGuard<'static, EventsState> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn fence_bucket(obj: *mut c_void) -> usize {
    let x = obj.addr();
    ((x >> 4) ^ (x >> 12)) & 255
}

fn mn_win32_is_handle(h: *mut c_void) -> bool {
    if h.is_null() || h.addr() == usize::MAX || h.addr() == usize::MAX - 1 {
        return false;
    }
    // SAFETY: Caller passes a valid Win32 handle pointer or sentinel; `kind` is at offset 0.
    let kind = unsafe { (*h.cast::<MnWin32Handle>()).kind };
    matches!(
        kind,
        MN_WIN32_EVENT | MN_WIN32_SEMAPHORE | MN_WIN32_FILE | MN_WIN32_THREAD | MN_WIN32_RELAY
    )
}

fn mn_win32_relay_event(
    fn_ptr: unsafe extern "C" fn(*mut c_void),
    end_ptr: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
) -> *mut c_void {
    // SAFETY: Native DXMT calls C `free()` on final unref, so allocation MUST use `libc::calloc`.
    let o = unsafe { libc::calloc(1, size_of::<MnWin32Handle>()) }.cast::<MnWin32Handle>();
    if o.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `o` is zero-initialized and uniquely owned before returning.
    unsafe {
        (*o).kind = MN_WIN32_RELAY;
        (*o).refs = AtomicI32::new(1);
        (*o).fd = -1;
        (*o).relay = Some(fn_ptr);
        (*o).relay_end = Some(end_ptr);
        (*o).relay_ctx = ctx;
    }
    o.cast::<c_void>()
}

pub(crate) fn mn_win32_unref(h: *mut c_void) -> c_int {
    if !mn_win32_is_handle(h) {
        return 0;
    }
    let o = h.cast::<MnWin32Handle>();
    // SAFETY: `o` is a live `MnWin32Handle`; `AcqRel` synchronizes prior handle writes before last drop.
    if unsafe { (*o).refs.fetch_sub(1, Ordering::AcqRel) } != 1 {
        return 1;
    }
    // SAFETY: Reference count reached 0; this thread has exclusive ownership of `o`.
    unsafe {
        match (*o).kind {
            MN_WIN32_FILE => {
                libc::close((*o).fd);
            }
            MN_WIN32_RELAY => {
                if let Some(end_fn) = (*o).relay_end {
                    end_fn((*o).relay_ctx);
                }
            }
            MN_WIN32_THREAD => {}
            _ => {
                libc::pthread_mutex_destroy(&raw mut (*o).m);
                libc::pthread_cond_destroy(&raw mut (*o).c);
            }
        }
        (*o).kind = 0;
        libc::free(o.cast::<c_void>());
    }
    1
}

/// # Safety
/// `e` must be a valid `*mut Events` owning one reference to release.
unsafe fn put(e: *mut Events) {
    // SAFETY: `e` is valid while its reference count > 0.
    if unsafe { (*e).refs.fetch_sub(1, Ordering::SeqCst) } != 1 {
        return;
    }
    LIVE.fetch_sub(1, Ordering::SeqCst);
    // SAFETY: Refcount reached 0; exclusive ownership to drop `Events` and release queue/blob hold.
    let boxed = unsafe { Box::from_raw(e) };
    // SAFETY: `boxed.q` and `boxed.hold` were created in `mn_d3d_events_attach`.
    unsafe {
        mn_notifyq_put(boxed.q);
        mn_executor_blob_release(boxed.hold);
    }
}

fn of(state: &EventsState, ctx_id: u32) -> *mut Events {
    state
        .all
        .iter()
        .copied()
        .find(|&e| {
            // SAFETY: Entries in `state.all` remain live until removed under `STATE`.
            unsafe { (*e).ctx_id == ctx_id }
        })
        .unwrap_or(ptr::null_mut())
}

/// Returns the number of live context event states (used by tests).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_events_live() -> c_int {
    LIVE.load(Ordering::SeqCst)
}

/// Attaches a Direct3D notify queue and fence mirror blob to context `c`.
///
/// # Safety
/// `c` must point to a valid `MnWmCtx`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_events_attach(
    c: *mut MnWmCtx,
    queue_blob: u64,
    mirror_blob: u64,
    mirror_len: u64,
) -> c_int {
    if c.is_null() || mirror_len < 8 {
        return -1;
    }
    // SAFETY: `c` is valid per caller.
    let ctx_id = unsafe { (*c).ctx_id };
    // SAFETY: `c` is valid; `mn_notifyq_new` holds `queue_blob`.
    let q = unsafe { mn_notifyq_new(c, queue_blob) };
    if q.is_null() {
        return -1;
    }
    let mut hold = ptr::null_mut();
    // SAFETY: Holds `[0, mirror_len)` of `mirror_blob`.
    let mirror =
        unsafe { mn_executor_blob_hold(ctx_id, mirror_blob, 0, mirror_len, &raw mut hold) }
            .cast::<AtomicU64>();
    if mirror.is_null() {
        // SAFETY: Releases `q` on mirror hold failure.
        unsafe { mn_notifyq_put(q) };
        return -1;
    }

    LIVE.fetch_add(1, Ordering::SeqCst);
    let e = Box::into_raw(Box::new(Events {
        refs: AtomicI32::new(1),
        ctx_id,
        q,
        mirror,
        shown_event: AtomicU64::new(0),
        hold,
        slots: mirror_len / 8,
        next: MN_D3D_MIRROR_DRAWABLES as u64,
        relays: ptr::null_mut(),
    }));

    let old = {
        let mut state = lock_state();
        let old = state
            .all
            .iter()
            .position(|&entry| {
                // SAFETY: `entry` in `state.all` is live under `STATE`.
                unsafe { (*entry).ctx_id == ctx_id }
            })
            .map(|idx| state.all.swap_remove(idx));
        state.all.push(e);
        old
    };
    if let Some(old_e) = old {
        // SAFETY: `old_e` owned one reference from `state.all`.
        unsafe { put(old_e) };
    }
    0
}

/// Tears down `ctx_id`'s notify queue, disarms pending relays, and removes its fences.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_events_end(ctx_id: u32) {
    let mut e = ptr::null_mut();
    let mut drop_refs = 0usize;
    {
        let mut state = lock_state();
        if let Some(pos) = state.all.iter().position(|&entry| {
            // SAFETY: `entry` in `state.all` is live under `STATE`.
            unsafe { (*entry).ctx_id == ctx_id }
        }) {
            e = state.all.swap_remove(pos);
        }
        if !e.is_null() {
            // SAFETY: `e` is live until its `state.all` reference is dropped after unlock.
            unsafe {
                if (*e).slots >= MN_D3D_MIRROR_DRAWABLES as u64 {
                    let presented = (*(*e).mirror).load(Ordering::SeqCst);
                    if presented != 0 {
                        let shown = (*(*e).mirror.add(1)).load(Ordering::SeqCst);
                        eprintln!(
                            "mn-d3d: context {ctx_id}: {presented} drawables presented, {shown} shown"
                        );
                    }
                }
                let mut r = (*e).relays;
                while !r.is_null() {
                    let next = *(*r).next.get();
                    *(*r).prev.get() = ptr::null_mut();
                    *(*r).next.get() = ptr::null_mut();
                    (*r).e.store(ptr::null_mut(), Ordering::Release);
                    drop_refs += 1;
                    r = next;
                }
                (*e).relays = ptr::null_mut();
            }
            for (b, bucket) in state.fence_table.iter_mut().enumerate() {
                let mut i = 0;
                while i < bucket.len() {
                    if bucket[i].e == e {
                        bucket.swap_remove(i);
                        FENCE_BUCKETS[b].fetch_sub(1, Ordering::Release);
                        drop_refs += 1;
                    } else {
                        i += 1;
                    }
                }
            }
            drop_refs += 1;
        }
    }
    for _ in 0..drop_refs {
        // SAFETY: Each count represents one reference on `e` (`all`, disarmed relay, or fence).
        unsafe { put(e) };
    }
}

/// Counts a drawable presented (`shown == 0`) or shown (`shown != 0`) in `ctx_id`'s mirror.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_drawable(ctx_id: u32, shown: c_int) {
    let (e, ev) = {
        let state = lock_state();
        let e = of(&state, ctx_id);
        if e.is_null() {
            return;
        }
        // SAFETY: `e` is live under `STATE`.
        unsafe {
            if (*e).slots >= MN_D3D_MIRROR_DRAWABLES as u64 {
                let idx = usize::from(shown != 0);
                (*(*e).mirror.add(idx)).fetch_add(1, Ordering::SeqCst);
            }
            let ev = if shown != 0 {
                (*e).shown_event.load(Ordering::SeqCst)
            } else {
                0
            };
            if ev != 0 {
                (*e).refs.fetch_add(1, Ordering::SeqCst);
            }
            (e, ev)
        }
    };
    if ev != 0 {
        // SAFETY: `e` is held by the reference incremented under `STATE`.
        unsafe {
            mn_notifyq_post((*e).q, MN_NOTIFY_SET, ev);
            put(e);
        }
    }
}

/// Sets the guest event handle posted with `MN_NOTIFY_SET` whenever a drawable is shown.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_shown_event(ctx_id: u32, guest_event: u64) -> c_int {
    let state = lock_state();
    let e = of(&state, ctx_id);
    if e.is_null() {
        return -1;
    }
    // SAFETY: `e` is live under `STATE`.
    unsafe { (*e).shown_event.store(guest_event, Ordering::SeqCst) };
    0
}

/// Atomically raises `*slot` to `max(*slot, v)`.
///
/// # Safety
/// `slot` must be null or point to an 8-byte aligned `u64` in valid atomic mirror memory.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_mirror_raise(slot: *mut u64, v: u64) {
    if slot.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `slot` points to an 8-byte aligned mirror slot word.
    let s = unsafe { AtomicU64::from_ptr(slot) };
    let mut cur = s.load(Ordering::SeqCst);
    while cur < v {
        match s.compare_exchange_weak(cur, v, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

/// Allocates a mirror slot for native fence `obj` in `ctx_id`, or `u64::MAX` if unavailable/full.
///
/// # Safety
/// `obj` must be a valid fence object pointer (or opaque non-null key).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_new(ctx_id: u32, obj: *mut c_void, initial: u64) -> u64 {
    let mut slot = u64::MAX;
    let mut state = lock_state();
    let e = of(&state, ctx_id);
    if !e.is_null() {
        // SAFETY: `e` is live under `STATE`.
        unsafe {
            if (*e).next < (*e).slots {
                slot = (*e).next;
                (*e).next += 1;
                (*(*e).mirror.add(slot as usize)).store(initial, Ordering::SeqCst);
                (*e).refs.fetch_add(1, Ordering::SeqCst);
                let b = fence_bucket(obj);
                state.fence_table[b].push(Fence { obj, e, slot });
                FENCE_BUCKETS[b].fetch_add(1, Ordering::Release);
            } else {
                eprintln!(
                    "mn-d3d: error: the fences' mirror is full ({}): GetCompletedValue goes to the host",
                    (*e).slots
                );
            }
        }
    }
    slot
}

fn slot_of(state: &EventsState, obj: *mut c_void) -> Option<(*mut AtomicU64, *mut Events)> {
    let b = fence_bucket(obj);
    for f in &state.fence_table[b] {
        if f.obj == obj {
            // SAFETY: `f.e` is live while referenced in `fence_table`.
            unsafe { (*f.e).refs.fetch_add(1, Ordering::SeqCst) };
            // SAFETY: `f.slot < (*f.e).slots`, and `mirror` is held for `f.e`'s lifetime.
            let slot_ptr = unsafe { (*f.e).mirror.add(f.slot as usize) };
            return Some((slot_ptr, f.e));
        }
    }
    None
}

/// Removes `obj` from the fence table on native fence destruction.
///
/// # Safety
/// `obj` must be a fence pointer previously registered or any pointer checked for membership.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_gone(obj: *mut c_void) {
    let b = fence_bucket(obj);
    if FENCE_BUCKETS[b].load(Ordering::Acquire) == 0 {
        return;
    }
    let put_e = {
        let mut state = lock_state();
        state.fence_table[b]
            .iter()
            .position(|f| f.obj == obj)
            .map(|pos| {
                let f = state.fence_table[b].swap_remove(pos);
                FENCE_BUCKETS[b].fetch_sub(1, Ordering::Release);
                f.e
            })
    };
    if let Some(e) = put_e {
        // SAFETY: `f.e` held one reference on `Events`.
        unsafe { put(e) };
    }
}

/// Raises the mirror slot of fence `obj` to at least `v`.
///
/// # Safety
/// `obj` must be a valid fence key pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_raise(obj: *mut c_void, v: u64) {
    let found = {
        let state = lock_state();
        slot_of(&state, obj)
    };
    if let Some((slot_ptr, e)) = found {
        // SAFETY: `slot_ptr` points to an 8-byte aligned `AtomicU64` kept alive by `e`'s ref.
        unsafe {
            mn_d3d_mirror_raise(slot_ptr.cast::<u64>(), v);
            put(e);
        }
    }
}

/// Sets the mirror slot of fence `obj` to `v` (lower or higher, for CPU signals).
///
/// # Safety
/// `obj` must be a valid fence key pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_set(obj: *mut c_void, v: u64) {
    let found = {
        let state = lock_state();
        slot_of(&state, obj)
    };
    if let Some((slot_ptr, e)) = found {
        // SAFETY: `slot_ptr` is kept alive by `e`'s ref.
        unsafe {
            (*slot_ptr).store(v, Ordering::SeqCst);
            put(e);
        }
    }
}

/// # Safety
/// Must be called with `STATE` lock held and `r` pointing to a valid `Relay`.
unsafe fn disarm_locked(r: *mut Relay) -> *mut Events {
    // SAFETY: Caller holds `STATE`, serializing access to `r.e`, `r.prev`, `r.next`, and `e.relays`.
    unsafe {
        let e = (*r).e.load(Ordering::Relaxed);
        if !e.is_null() {
            let prev = *(*r).prev.get();
            let next = *(*r).next.get();
            if !prev.is_null() {
                *(*prev).next.get() = next;
            } else {
                (*e).relays = next;
            }
            if !next.is_null() {
                *(*next).prev.get() = prev;
            }
            *(*r).prev.get() = ptr::null_mut();
            *(*r).next.get() = ptr::null_mut();
            (*r).e.store(ptr::null_mut(), Ordering::Release);
        }
        e
    }
}

unsafe extern "C" fn fire(ctx: *mut c_void) {
    let r = ctx.cast::<Relay>();
    let e = {
        let state = lock_state();
        // SAFETY: `r` is kept alive until final `mn_win32_unref` calls `end(r)`, and `STATE` is held.
        let e = unsafe { disarm_locked(r) };
        // SAFETY: `r.any` and `r.targets` are immutable after arming.
        if !e.is_null() && unsafe { (*r).any } {
            // SAFETY: `r.targets` is valid and immutable.
            for t in unsafe { &(*r).targets } {
                let b = fence_bucket(t.obj);
                for f in &state.fence_table[b] {
                    if f.obj == t.obj && f.e == e {
                        // SAFETY: `t.obj` is still in `fence_table` under `STATE`, so it is live.
                        let done = unsafe { mn_d3d_fence_completed(t.obj) };
                        // SAFETY: `t.slot` belongs to `e`, kept alive by the reference `disarm_locked` returned.
                        unsafe { mn_d3d_mirror_raise(t.slot.cast::<u64>(), done) };
                        break;
                    }
                }
            }
        }
        e
    };
    if e.is_null() {
        return;
    }
    // SAFETY: `e` is kept alive by the reference taken from `disarm_locked` until `put(e)` below.
    unsafe {
        if !(*r).any {
            for t in &(*r).targets {
                mn_d3d_mirror_raise(t.slot.cast::<u64>(), t.value);
            }
        }
        if (*r).guest_event != 0 {
            mn_notifyq_post((*e).q, MN_NOTIFY_EVENT, (*r).guest_event);
        }
        put(e);
    }
}

unsafe extern "C" fn end(ctx: *mut c_void) {
    let r = ctx.cast::<Relay>();
    // SAFETY: `end` runs only when `MnWin32Handle.refs` drops to zero; Acquire pairs with disarm Release.
    if unsafe { !(*r).e.load(Ordering::Acquire).is_null() } {
        let e = {
            let _state = lock_state();
            // SAFETY: `STATE` is held and `r` is exclusively owned by `end`.
            unsafe { disarm_locked(r) }
        };
        if !e.is_null() {
            // SAFETY: `e` held the relay's reference.
            unsafe { put(e) };
        }
    }
    // SAFETY: `r` was allocated via `Box::into_raw` in `relay_alloc`.
    unsafe { drop(Box::from_raw(r)) };
}

fn relay_alloc(
    guest_event: u64,
    any: bool,
    targets: Vec<RelayTarget>,
) -> Option<(*mut Relay, *mut c_void)> {
    let r = Box::into_raw(Box::new(Relay {
        e: AtomicPtr::new(ptr::null_mut()),
        guest_event,
        any,
        prev: UnsafeCell::new(ptr::null_mut()),
        next: UnsafeCell::new(ptr::null_mut()),
        targets,
    }));
    let h = mn_win32_relay_event(fire, end, r.cast::<c_void>());
    if h.is_null() {
        // SAFETY: `r` was not published; reclaim the allocation.
        unsafe { drop(Box::from_raw(r)) };
        return None;
    }
    Some((r, h))
}

/// # Safety
/// Must be called with `STATE` held and valid `e` and `r`.
unsafe fn relay_arm(e: *mut Events, r: *mut Relay) {
    // SAFETY: Caller holds `STATE` and `e` is live.
    unsafe {
        (*e).refs.fetch_add(1, Ordering::SeqCst);
        *(*r).prev.get() = ptr::null_mut();
        *(*r).next.get() = (*e).relays;
        if !(*e).relays.is_null() {
            *(*(*e).relays).prev.get() = r;
        }
        (*e).relays = r;
        (*r).e.store(e, Ordering::Release);
    }
}

/// Creates a Win32 relay event that raises `objs`' mirror slots and posts `guest_event`.
///
/// # Safety
/// If `objs` and `values` are non-null, they must be readable for `count` elements.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_event_relay_multi(
    ctx_id: u32,
    objs: *const *mut c_void,
    values: *const u64,
    count: u32,
    any: c_int,
    guest_event: u64,
) -> *mut c_void {
    let n = if !objs.is_null() && !values.is_null() {
        count as usize
    } else {
        0
    };
    let mut targets = Vec::new();
    let e_found = {
        let state = lock_state();
        let e = of(&state, ctx_id);
        if !e.is_null() {
            for i in 0..n {
                // SAFETY: `i < n` and caller guarantees `objs` and `values` hold `count` entries.
                let (obj, val) = unsafe { (*objs.add(i), *values.add(i)) };
                if obj.is_null() {
                    continue;
                }
                let b = fence_bucket(obj);
                for f in &state.fence_table[b] {
                    if f.obj == obj && f.e == e {
                        // SAFETY: `f.slot < (*e).slots` and `mirror` is owned by `e`.
                        let slot = unsafe { (*e).mirror.add(f.slot as usize) };
                        targets.push(RelayTarget {
                            obj,
                            slot,
                            value: val,
                        });
                        break;
                    }
                }
            }
            let Some((r, h)) = relay_alloc(guest_event, any != 0, targets) else {
                return ptr::null_mut();
            };
            // SAFETY: `STATE` is held and `e` is live.
            unsafe { relay_arm(e, r) };
            return h;
        }
        e
    };
    let _ = e_found;
    eprintln!("mn-d3d: error: an event to set but no notify queue attached");
    ptr::null_mut()
}

/// Creates a Win32 relay event for a single fence completion plus `guest_event`.
///
/// # Safety
/// `fence` must be null or a valid fence pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_event_relay_fence(
    ctx_id: u32,
    fence: *mut c_void,
    value: u64,
    guest_event: u64,
) -> *mut c_void {
    let f_arg = fence;
    let v_arg = value;
    // SAFETY: Stack locals valid for 1 element when `fence` is non-null.
    unsafe {
        mn_d3d_event_relay_multi(
            ctx_id,
            if fence.is_null() {
                ptr::null()
            } else {
                &raw const f_arg
            },
            if fence.is_null() {
                ptr::null()
            } else {
                &raw const v_arg
            },
            u32::from(!fence.is_null()),
            0,
            guest_event,
        )
    }
}

/// Creates a Win32 relay event that posts `guest_event` without fence slots.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_event_relay(ctx_id: u32, guest_event: u64) -> *mut c_void {
    // SAFETY: Zero targets; `objs` and `values` are null.
    unsafe { mn_d3d_event_relay_multi(ctx_id, ptr::null(), ptr::null(), 0, 0, guest_event) }
}

/// Creates a pure mirror relay that raises `obj`'s mirror slot to `value` on completion.
///
/// # Safety
/// `obj` must be null or a valid fence pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_relay(obj: *mut c_void, value: u64) -> *mut c_void {
    let state = lock_state();
    let b = fence_bucket(obj);
    let Some(f) = state.fence_table[b].iter().find(|f| f.obj == obj) else {
        return ptr::null_mut();
    };
    // SAFETY: `f.slot < (*f.e).slots`.
    let slot = unsafe { (*f.e).mirror.add(f.slot as usize) };
    let Some((r, h)) = relay_alloc(0, false, vec![RelayTarget { obj, slot, value }]) else {
        return ptr::null_mut();
    };
    // SAFETY: `STATE` is held and `f.e` is live.
    unsafe { relay_arm(f.e, r) };
    h
}

/// Drops the caller's reference to a relay event handle (`mn_win32_unref`).
///
/// # Safety
/// `h` must be null or a valid relay handle returned by `mn_d3d_*_relay*`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_relay_done(h: *mut c_void) {
    mn_win32_unref(h);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
unsafe fn mn_notifyq_new(c: *mut MnWmCtx, blob_id: u64) -> *mut MnNotifyq {
    tests::mock_notifyq_new(c, blob_id)
}

#[cfg(test)]
unsafe fn mn_notifyq_post(q: *mut MnNotifyq, msg_type: u32, value: u64) {
    tests::mock_notifyq_post(q, msg_type, value);
}

#[cfg(test)]
unsafe fn mn_notifyq_put(q: *mut MnNotifyq) {
    tests::mock_notifyq_put(q);
}

#[cfg(test)]
unsafe fn mn_executor_blob_hold(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    tests::mock_blob_hold(ctx_id, blob_id, offset, len, hold)
}

#[cfg(test)]
unsafe fn mn_executor_blob_release(hold: *mut c_void) {
    tests::mock_blob_release(hold);
}

#[cfg(test)]
unsafe fn mn_d3d_fence_completed(obj: *mut c_void) -> u64 {
    tests::mock_fence_completed(obj)
}
