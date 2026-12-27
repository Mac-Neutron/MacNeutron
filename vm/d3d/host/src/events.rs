//! Direct3D notify queues, fence mirror slots, and Win32 relay events (`vm/d3d/host/events.c`).
//!
//! H1/H6 (Wave 5): the former single global `STATE` mutex is split by access pattern into
//! three locks with the strict partial order `EVENTS_MAP -> {FENCE_TABLE, RELAY_LOCK}`
//! (`FENCE_TABLE` and `RELAY_LOCK` are never held simultaneously):
//! - `EVENTS_MAP` (RwLock): context membership — written only by attach/end (~1/session),
//!   read by the per-present drawable counters and fence/relay lookups. O(1) lookup via a
//!   64-slot direct-indexed fast table plus an overflow list.
//! - `FENCE_TABLE` (RwLock): fence registrations — written by fence_new/gone/end, read
//!   inline by fence_raise/fence_set (zero refcount churn: the read lock itself keeps the
//!   entry's `Events` and mirror alive) and by relay arming/fire.
//! - `RELAY_LOCK` (Mutex): relay list arm/disarm only — held for pointer writes; all heap
//!   allocation (`relay_alloc`) happens outside every lock, and single-target relays use an
//!   inline enum variant instead of a `Vec`.
//!
//! Reclamation stays refcount-based (`refs` + `put_n`): every reader that outlives a lock
//! holds an explicit reference taken under a lock, so no epoch/hazard machinery is needed.

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{fence, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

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

/// Direct-indexed `Events` slots for `ctx_id < EVENTS_MAP_FAST`; larger ids go to `overflow`.
const EVENTS_MAP_FAST: usize = 64;

struct Events {
    refs: AtomicI32,
    ctx_id: u32,
    q: *mut MnNotifyq,
    mirror: *mut AtomicU64,
    shown_event: AtomicU64,
    hold: *mut c_void,
    slots: u64,
    /// Next free mirror slot; mutated only under `FENCE_TABLE` write (`mn_d3d_fence_new`).
    next: UnsafeCell<u64>,
    /// Armed relay list head; mutated only under `RELAY_LOCK`.
    relays: UnsafeCell<*mut Relay>,
    /// Set under `RELAY_LOCK` by `mn_d3d_events_end`; checked by `relay_arm_locked` so a
    /// relay allocated concurrently with teardown is unlinked instead of armed (H6 hazard 4).
    ended: UnsafeCell<bool>,
}

// SAFETY: `Events` membership is synchronized by `EVENTS_MAP`; `next` and fence-held refs by
// `FENCE_TABLE`; `relays`/`ended` by `RELAY_LOCK`; `refs`/`shown_event`/`mirror` are atomics
// with their own orderings. Pointers (`q`, `mirror`, `hold`) are immutable after attach.
unsafe impl Send for Events {}
// SAFETY: See above — every field is either atomic or confined to a lock that serializes
// access for the lifetime of the `Events`.
unsafe impl Sync for Events {}

#[derive(Clone, Copy)]
struct RelayTarget {
    obj: *mut c_void,
    slot: *mut AtomicU64,
    value: u64,
}

/// H6: relays carry zero, one (the dominant `Queue::Signal` shape — no `Vec` heap alloc),
/// or many targets. Immutable after arming under `RELAY_LOCK`.
enum RelayTargets {
    Empty,
    One(RelayTarget),
    Many(Vec<RelayTarget>),
}

impl RelayTargets {
    fn as_slice(&self) -> &[RelayTarget] {
        match self {
            Self::Empty => &[],
            Self::One(t) => core::slice::from_ref(t),
            Self::Many(v) => v.as_slice(),
        }
    }
}

struct Relay {
    e: AtomicPtr<Events>,
    guest_event: u64,
    any: bool,
    prev: UnsafeCell<*mut Relay>,
    next: UnsafeCell<*mut Relay>,
    targets: RelayTargets,
}

// SAFETY: `Relay.prev` and `Relay.next` are mutated exclusively under `RELAY_LOCK`; `targets`,
// `guest_event`, and `any` are immutable after arming under `RELAY_LOCK`; `e` is atomic.
unsafe impl Sync for Relay {}
// SAFETY: `Relay` pointers are transferred across threads via `MnWin32Handle` and `RELAY_LOCK`.
unsafe impl Send for Relay {}

struct Fence {
    obj: *mut c_void,
    e: *mut Events,
    slot: u64,
}

// SAFETY: `Fence` entries are immutable after push and removed only under `FENCE_TABLE` write.
unsafe impl Send for Fence {}
// SAFETY: See above — entries are confined to `FENCE_TABLE`.
unsafe impl Sync for Fence {}

struct EventsMap {
    fast: [*mut Events; EVENTS_MAP_FAST],
    overflow: Vec<*mut Events>,
}

// SAFETY: `EventsMap` is confined to the `EVENTS_MAP` RwLock, which serializes membership.
unsafe impl Send for EventsMap {}
// SAFETY: See above.
unsafe impl Sync for EventsMap {}

struct FenceTable([Vec<Fence>; 256]);

// SAFETY: `FenceTable` is confined to the `FENCE_TABLE` RwLock, which serializes entries.
unsafe impl Send for FenceTable {}
// SAFETY: See above.
unsafe impl Sync for FenceTable {}

static EVENTS_MAP: RwLock<EventsMap> = RwLock::new(EventsMap {
    fast: [const { ptr::null_mut() }; EVENTS_MAP_FAST],
    overflow: Vec::new(),
});
static FENCE_TABLE: RwLock<FenceTable> = RwLock::new(FenceTable([const { Vec::new() }; 256]));
static RELAY_LOCK: Mutex<()> = Mutex::new(());
static LIVE: AtomicI32 = AtomicI32::new(0);
static FENCE_BUCKETS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

#[inline]
fn lock_events_map() -> RwLockWriteGuard<'static, EventsMap> {
    EVENTS_MAP.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn read_events_map() -> RwLockReadGuard<'static, EventsMap> {
    EVENTS_MAP.read().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn lock_fence_table() -> RwLockWriteGuard<'static, FenceTable> {
    FENCE_TABLE.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn read_fence_table() -> RwLockReadGuard<'static, FenceTable> {
    FENCE_TABLE.read().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn lock_relay() -> MutexGuard<'static, ()> {
    RELAY_LOCK.lock().unwrap_or_else(|e| e.into_inner())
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

/// Drops `n` references on `e`, freeing it (and releasing its queue/blob hold) on the last.
///
/// # Safety
/// `e` must be a valid `*mut Events` owning at least `n` references to release.
unsafe fn put_n(e: *mut Events, n: usize) {
    // SAFETY: `e` is valid while its reference count >= n; `AcqRel` matches `Arc::drop` so the
    // thread observing the final decrement synchronizes with every prior accessor's writes.
    if unsafe { (*e).refs.fetch_sub(n as i32, Ordering::AcqRel) } != n as i32 {
        return;
    }
    // SAFETY: Refcount reached 0 with `AcqRel` ordering; exclusive ownership to drop `Events`.
    unsafe {
        fence(Ordering::Acquire);
        LIVE.fetch_sub(1, Ordering::AcqRel);
        let boxed = Box::from_raw(e);
        // SAFETY: `boxed.q` and `boxed.hold` were created in `mn_d3d_events_attach`.
        mn_notifyq_put(boxed.q);
        mn_executor_blob_release(boxed.hold);
    }
}

#[inline]
unsafe fn put(e: *mut Events) {
    // SAFETY: Per `put_n`'s contract with `n == 1`.
    unsafe { put_n(e, 1) }
}

/// O(1) context lookup under `EVENTS_MAP` (H1: replaces the linear `all` scan).
fn map_get(map: &EventsMap, ctx_id: u32) -> *mut Events {
    if ctx_id < EVENTS_MAP_FAST as u32 {
        return map.fast[ctx_id as usize];
    }
    map.overflow
        .iter()
        .copied()
        .find(|&e| {
            // SAFETY: Entries in `overflow` remain live until removed under `EVENTS_MAP`.
            unsafe { (*e).ctx_id == ctx_id }
        })
        .unwrap_or(ptr::null_mut())
}

/// Returns the number of live context event states (used by tests).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_events_live() -> c_int {
    LIVE.load(Ordering::Acquire)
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

    LIVE.fetch_add(1, Ordering::Relaxed);
    let e = Box::into_raw(Box::new(Events {
        refs: AtomicI32::new(1),
        ctx_id,
        q,
        mirror,
        shown_event: AtomicU64::new(0),
        hold,
        slots: mirror_len / 8,
        next: UnsafeCell::new(MN_D3D_MIRROR_DRAWABLES as u64),
        relays: UnsafeCell::new(ptr::null_mut()),
        ended: UnsafeCell::new(false),
    }));

    let old = {
        let mut map = lock_events_map();
        let old = if ctx_id < EVENTS_MAP_FAST as u32 {
            let slot = &mut map.fast[ctx_id as usize];
            let old = *slot;
            *slot = e;
            old
        } else {
            match map
                .overflow
                .iter()
                .position(|&entry| {
                    // SAFETY: `entry` in `overflow` is live under `EVENTS_MAP`.
                    unsafe { (*entry).ctx_id == ctx_id }
                }) {
                Some(idx) => {
                    let old = map.overflow.swap_remove(idx);
                    map.overflow.push(e);
                    old
                }
                None => {
                    map.overflow.push(e);
                    ptr::null_mut()
                }
            }
        };
        old
    };
    if !old.is_null() {
        // SAFETY: `old_e` owned one reference from the map.
        unsafe { put(old) };
    }
    0
}

/// Tears down `ctx_id`'s notify queue, disarms pending relays, and removes its fences.
///
/// Lock order: `EVENTS_MAP`(W) held throughout; `FENCE_TABLE`(W) and `RELAY_LOCK` are taken
/// and released sequentially inside it (never simultaneously), per the module-wide partial
/// order. All `put_n` calls happen with zero locks held.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_events_end(ctx_id: u32) {
    let mut e = ptr::null_mut();
    let mut drop_refs = 0usize;
    {
        let mut map = lock_events_map();
        if ctx_id < EVENTS_MAP_FAST as u32 {
            let slot = &mut map.fast[ctx_id as usize];
            if !(*slot).is_null() {
                e = *slot;
                *slot = ptr::null_mut();
            }
        } else if let Some(pos) = map.overflow.iter().position(|&entry| {
            // SAFETY: `entry` in `overflow` is live under `EVENTS_MAP`.
            unsafe { (*entry).ctx_id == ctx_id }
        }) {
            e = map.overflow.swap_remove(pos);
        }
        if !e.is_null() {
            // SAFETY: `e` is live until its references are dropped after all locks release.
            unsafe {
                if (*e).slots >= MN_D3D_MIRROR_DRAWABLES as u64 {
                    let presented = (*(*e).mirror).load(Ordering::Acquire);
                    if presented != 0 {
                        let shown = (*(*e).mirror.add(1)).load(Ordering::Acquire);
                        eprintln!(
                            "mn-d3d: context {ctx_id}: {presented} drawables presented, {shown} shown"
                        );
                    }
                }
            }
            {
                let mut table = lock_fence_table();
                for (b, bucket) in table.0.iter_mut().enumerate() {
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
            }
            {
                let _relay = lock_relay();
                // SAFETY: `RELAY_LOCK` is held and `e` is live.
                unsafe {
                    *(*e).ended.get() = true;
                    let mut r = *(*e).relays.get();
                    while !r.is_null() {
                        let next = *(*r).next.get();
                        *(*r).prev.get() = ptr::null_mut();
                        *(*r).next.get() = ptr::null_mut();
                        (*r).e.store(ptr::null_mut(), Ordering::Release);
                        drop_refs += 1;
                        r = next;
                    }
                    *(*e).relays.get() = ptr::null_mut();
                }
            }
            drop_refs += 1; // the map's own reference
        }
    }
    if !e.is_null() {
        // SAFETY: Each count represents one reference on `e` (map, fences, or disarmed relays).
        unsafe { put_n(e, drop_refs) };
    }
}

/// Counts a drawable presented (`shown == 0`) or shown (`shown != 0`) in `ctx_id`'s mirror.
///
/// H1: the mirror counters and `shown_event` are now lock-free given the `EVENTS_MAP` read
/// lock (O(1) lookup, `Release`/`Relaxed` orderings); the mutex is gone from the per-present
/// path entirely. A late `shown` after `events_end` finds no entry and no-ops (hazard 1).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_drawable(ctx_id: u32, shown: c_int) {
    let (e, ev) = {
        let map = read_events_map();
        let e = map_get(&map, ctx_id);
        if e.is_null() {
            return;
        }
        // SAFETY: `e` is live under `EVENTS_MAP` read lock.
        unsafe {
            if (*e).slots >= MN_D3D_MIRROR_DRAWABLES as u64 {
                let idx = usize::from(shown != 0);
                // `Release` pairs with the guest's `Acquire` mirror reads (pacing/hooks).
                (*(*e).mirror.add(idx)).fetch_add(1, Ordering::Release);
            }
            let ev = if shown != 0 {
                (*e).shown_event.load(Ordering::Relaxed)
            } else {
                0
            };
            if ev != 0 {
                (*e).refs.fetch_add(1, Ordering::Relaxed);
            }
            (e, ev)
        }
    };
    if ev != 0 {
        // SAFETY: `e` is held by the reference incremented under `EVENTS_MAP`.
        unsafe {
            mn_notifyq_post((*e).q, MN_NOTIFY_SET, ev);
            put(e);
        }
    }
}

/// Sets the guest event handle posted with `MN_NOTIFY_SET` whenever a drawable is shown.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_shown_event(ctx_id: u32, guest_event: u64) -> c_int {
    let map = read_events_map();
    let e = map_get(&map, ctx_id);
    if e.is_null() {
        return -1;
    }
    // SAFETY: `e` is live under `EVENTS_MAP` read lock; the token is an opaque guest handle
    // with no host payload, and any post that consumes it carries its own `Release` ordering.
    unsafe { (*e).shown_event.store(guest_event, Ordering::Relaxed) };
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
    // H1: the CAS-success `Release` is load-bearing — the guest reads mirror slots with
    // `Acquire` and immediately reads GPU-written shared memory; the `Relaxed` load loop
    // needs no total order (each CAS re-validates its own comparison).
    let mut cur = s.load(Ordering::Relaxed);
    while cur < v {
        match s.compare_exchange_weak(cur, v, Ordering::Release, Ordering::Relaxed) {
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
    let map = read_events_map();
    let e = map_get(&map, ctx_id);
    if !e.is_null() {
        let mut table = lock_fence_table();
        // SAFETY: `e` is live under `EVENTS_MAP`; `FENCE_TABLE`(W) serializes `next` and the push.
        unsafe {
            let next = *(*e).next.get();
            if next < (*e).slots {
                slot = next;
                *(*e).next.get() = next + 1;
                // `Release` publishes the initial value before the sync reply that carries the slot.
                (*(*e).mirror.add(slot as usize)).store(initial, Ordering::Release);
                (*e).refs.fetch_add(1, Ordering::Relaxed);
                let b = fence_bucket(obj);
                table.0[b].push(Fence { obj, e, slot });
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
        let mut table = lock_fence_table();
        table.0[b]
            .iter()
            .position(|f| f.obj == obj)
            .map(|pos| {
                let f = table.0[b].swap_remove(pos);
                FENCE_BUCKETS[b].fetch_sub(1, Ordering::Release);
                f.e
            })
    };
    if let Some(e) = put_e {
        // SAFETY: `f.e` held one reference on `Events`.
        unsafe { put(e) };
    }
}

/// H6: raises the mirror slot of fence `obj` to at least `v` — inline under a
/// `FENCE_TABLE` read lock with zero refcount churn (the read lock keeps the entry's
/// `Events` and mirror alive; removals need the write lock).
///
/// # Safety
/// `obj` must be a valid fence key pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_raise(obj: *mut c_void, v: u64) {
    let b = fence_bucket(obj);
    if FENCE_BUCKETS[b].load(Ordering::Acquire) == 0 {
        return;
    }
    let table = read_fence_table();
    // SAFETY: Entries are live under `FENCE_TABLE` read lock.
    if let Some(f) = table.0[b].iter().find(|f| f.obj == obj) {
        // SAFETY: `f.slot < (*f.e).slots`, and `f.e`'s mirror is held alive by the entry's ref.
        unsafe { mn_d3d_mirror_raise((*f.e).mirror.add(f.slot as usize).cast::<u64>(), v) };
    }
}

/// H6: sets the mirror slot of fence `obj` to `v` (lower or higher, for CPU signals),
/// inline under a `FENCE_TABLE` read lock with zero refcount churn.
///
/// # Safety
/// `obj` must be a valid fence key pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_set(obj: *mut c_void, v: u64) {
    let b = fence_bucket(obj);
    if FENCE_BUCKETS[b].load(Ordering::Acquire) == 0 {
        return;
    }
    let table = read_fence_table();
    // SAFETY: Entries are live under `FENCE_TABLE` read lock.
    if let Some(f) = table.0[b].iter().find(|f| f.obj == obj) {
        // SAFETY: `f.slot < (*f.e).slots`; `Release` pairs with the guest's `Acquire` mirror reads.
        unsafe { (*(*f.e).mirror.add(f.slot as usize)).store(v, Ordering::Release) };
    }
}

/// # Safety
/// Must be called with `RELAY_LOCK` held and `r` pointing to a valid `Relay`.
unsafe fn disarm_locked(r: *mut Relay) -> *mut Events {
    // SAFETY: Caller holds `RELAY_LOCK`, serializing access to `r.e`, `r.prev`, `r.next`, and `e.relays`.
    unsafe {
        let e = (*r).e.load(Ordering::Relaxed);
        if !e.is_null() {
            let prev = *(*r).prev.get();
            let next = *(*r).next.get();
            if !prev.is_null() {
                *(*prev).next.get() = next;
            } else {
                *(*e).relays.get() = next;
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
        let _relay = lock_relay();
        // SAFETY: `r` is kept alive until final `mn_win32_unref` calls `end(r)`, and `RELAY_LOCK` is held.
        unsafe { disarm_locked(r) }
    };
    if e.is_null() {
        return;
    }
    // SAFETY: `r.any`, `r.targets`, and `r.guest_event` are immutable after arming; `r` is
    // alive because the caller of `fire` holds the relay handle's reference.
    let any = unsafe { (*r).any };
    if any {
        // H6: `any` relays read live fence state; the `FENCE_TABLE` read lock keeps the
        // matched entries (and their `Events`) alive for the scan.
        let table = read_fence_table();
        // SAFETY: `e` is kept alive by the reference `disarm_locked` returned; entries are
        // live under the read lock.
        unsafe {
            for t in (*r).targets.as_slice() {
                let b = fence_bucket(t.obj);
                for f in &table.0[b] {
                    if f.obj == t.obj && f.e == e {
                        let done = mn_d3d_fence_completed(t.obj);
                        mn_d3d_mirror_raise(t.slot.cast::<u64>(), done);
                        break;
                    }
                }
            }
        }
    } else {
        // SAFETY: `t.slot` belongs to `e`, kept alive by the reference `disarm_locked` returned.
        unsafe {
            for t in (*r).targets.as_slice() {
                mn_d3d_mirror_raise(t.slot.cast::<u64>(), t.value);
            }
        }
    }
    // SAFETY: `e` is kept alive by the reference taken from `disarm_locked` until `put(e)`.
    unsafe {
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
            let _relay = lock_relay();
            // SAFETY: `RELAY_LOCK` is held and `r` is exclusively owned by `end`.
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
    targets: RelayTargets,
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
/// Must be called with `RELAY_LOCK` held, and `e` must be live (caller holds a reference).
/// Returns `false` when the context ended concurrently (hazard 4) — the caller must then
/// unref the unlinked handle and drop its reference.
unsafe fn relay_arm_locked(e: *mut Events, r: *mut Relay) -> bool {
    // SAFETY: Caller holds `RELAY_LOCK` and a reference on `e`.
    unsafe {
        if *(*e).ended.get() {
            return false;
        }
        (*e).refs.fetch_add(1, Ordering::Relaxed);
        *(*r).prev.get() = ptr::null_mut();
        *(*r).next.get() = *(*e).relays.get();
        if !(*(*e).relays.get()).is_null() {
            *(*(*(*e).relays.get())).prev.get() = r;
        }
        *(*e).relays.get() = r;
        (*r).e.store(e, Ordering::Release);
        true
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
    // H6: lookup + temporary reference under read locks; all heap allocation happens
    // outside every lock; arming takes `RELAY_LOCK` only for the pointer writes.
    let e = {
        let map = read_events_map();
        let e = map_get(&map, ctx_id);
        if e.is_null() {
            eprintln!("mn-d3d: error: an event to set but no notify queue attached");
            return ptr::null_mut();
        }
        // SAFETY: `e` is live under `EVENTS_MAP`; the bump keeps it alive through `relay_alloc`.
        unsafe { (*e).refs.fetch_add(1, Ordering::Relaxed) };
        let table = lock_fence_table();
        let mut targets: Vec<RelayTarget> = Vec::new();
        for i in 0..n {
            // SAFETY: `i < n` and caller guarantees `objs` and `values` hold `count` entries.
            let (obj, val) = unsafe { (*objs.add(i), *values.add(i)) };
            if obj.is_null() {
                continue;
            }
            let b = fence_bucket(obj);
            for f in &table.0[b] {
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
        let targets = match targets.len() {
            0 => RelayTargets::Empty,
            1 => {
                // SAFETY: `targets` holds exactly one element.
                RelayTargets::One(unsafe { *targets.get_unchecked(0) })
            }
            _ => RelayTargets::Many(targets),
        };
        (e, targets)
    };
    let (e, targets) = e;
    let Some((r, h)) = relay_alloc(guest_event, any != 0, targets) else {
        // SAFETY: The temporary lookup reference is dropped; `e` survives on its other refs.
        unsafe { put(e) };
        return ptr::null_mut();
    };
    let armed = {
        let _relay = lock_relay();
        // SAFETY: `RELAY_LOCK` is held and `e` is live (temporary reference).
        unsafe { relay_arm_locked(e, r) }
    };
    if !armed {
        // SAFETY: `h` was never linked, so its `end` skips disarming; drop the lookup ref.
        unsafe {
            mn_win32_unref(h);
            put(e);
        }
        return ptr::null_mut();
    }
    // SAFETY: Arming took its own reference on `e`; release the temporary lookup one.
    unsafe { put(e) };
    h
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
/// H6: the hot GPU-signal path (~30/frame) — bucket fast-skip, lookup + temporary reference
/// under `FENCE_TABLE`(R), single-target relay with no `Vec` allocation, `relay_alloc` outside
/// all locks, and `RELAY_LOCK` only for the arm pointer writes.
///
/// # Safety
/// `obj` must be null or a valid fence pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_relay(obj: *mut c_void, value: u64) -> *mut c_void {
    let b = fence_bucket(obj);
    if FENCE_BUCKETS[b].load(Ordering::Acquire) == 0 {
        return ptr::null_mut();
    }
    let found = {
        let table = read_fence_table();
        // SAFETY: Entries are live under `FENCE_TABLE` read lock.
        let found = table.0[b].iter().find(|f| f.obj == obj).map(|f| {
            // SAFETY: `f.slot < (*f.e).slots`; the bump keeps `f.e` alive through `relay_alloc`.
            unsafe { (*f.e).refs.fetch_add(1, Ordering::Relaxed) };
            (f.e, (*f.e).mirror.add(f.slot as usize))
        });
        found
    };
    let Some((e, slot)) = found else {
        return ptr::null_mut();
    };
    let Some((r, h)) = relay_alloc(0, false, RelayTargets::One(RelayTarget { obj, slot, value }))
    else {
        // SAFETY: The temporary lookup reference is dropped; `e` survives on its other refs.
        unsafe { put(e) };
        return ptr::null_mut();
    };
    let armed = {
        let _relay = lock_relay();
        // SAFETY: `RELAY_LOCK` is held and `e` is live (temporary reference).
        unsafe { relay_arm_locked(e, r) }
    };
    if !armed {
        // SAFETY: `h` was never linked, so its `end` skips disarming; drop the lookup ref.
        unsafe {
            mn_win32_unref(h);
            put(e);
        }
        return ptr::null_mut();
    }
    // SAFETY: Arming took its own reference on `e`; release the temporary lookup one.
    unsafe { put(e) };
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