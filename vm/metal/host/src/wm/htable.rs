//! Host-side winemetal handle table (`vm/metal/wm/host/htable.c`).
//!
//! One table per guest context. Lookups on the fast path are lock-free via a
//! state word packing `(generation, kind, BOUND)`, re-checked after loading `obj`.
//! Last releases go through two deferred phases waiting for other rings to pass
//! their published marks before unbinding and releasing the host object.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::ring::{MnMark, MN_MAX_RINGS};

use super::types::{
    mn_h_gen, mn_h_index, MnHandle, MnHkind, MnHtRings, MnOwn, MN_HK_ANY, MN_HK_ANY_OBJC,
    MN_HK_HEAP_EMU, MN_HK_OBJC, MN_HK_POOL, MN_H_MAX, MN_H_WAIT_MS, MN_OWN_AUTORELEASED,
};

const CHUNK: usize = 4096;
const N_CHUNKS: usize = (MN_H_MAX as usize) / CHUNK;
const BOUND: u64 = 1;

pub type ReleaseFn = unsafe extern "C" fn(kind: MnHkind, obj: *mut c_void);
pub type EndEncoderFn = unsafe extern "C" fn(obj: *mut c_void);

#[inline]
const fn make_state(gen: u32, kind: u8, bound: bool) -> u64 {
    ((gen as u64) << 32) | ((kind as u64) << 8) | if bound { BOUND } else { 0 }
}

#[inline]
const fn s_gen(s: u64) -> u32 {
    (s >> 32) as u32
}

#[inline]
const fn s_kind(s: u64) -> MnHkind {
    MnHkind(((s >> 8) & 0xff) as u32)
}

#[inline]
fn kind_ok(have: MnHkind, want: MnHkind) -> bool {
    if want == MN_HK_ANY {
        return have != MN_HK_POOL;
    }
    if want == MN_HK_ANY_OBJC {
        return have == MN_HK_OBJC || have == MN_HK_HEAP_EMU;
    }
    have == want
}

#[inline]
fn lock_mu<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Hentry {
    state: AtomicU64,
    obj: AtomicPtr<c_void>,
    refs: u32,
    own: u8,
    busy: u8,
    is_encoder: u8,
    open_encoder: u8,
    ring: *mut c_void,
    seq: u64,
}

impl Hentry {
    fn new_zeroed() -> Self {
        Self {
            state: AtomicU64::new(0),
            obj: AtomicPtr::new(ptr::null_mut()),
            refs: 0,
            own: 0,
            busy: 0,
            is_encoder: 0,
            open_encoder: 0,
            ring: ptr::null_mut(),
            seq: 0,
        }
    }
}

struct Deferred {
    index: u32,
    gen: u32,
    phase: i32,
    marks: Vec<MnMark>,
}

struct Hpool {
    h: MnHandle,
    items: Vec<MnHandle>,
}

struct RingPools {
    ring: *mut c_void,
    stack: Vec<Hpool>,
}

struct Pending {
    kind: MnHkind,
    obj: *mut c_void,
    seq: u64,
    open_encoder: u8,
}

struct HtInner {
    end_encoder: Option<EndEncoderFn>,
    deferred: VecDeque<Deferred>,
    live: usize,
    rp: Vec<RingPools>,
    seq: u64,
}

pub struct MnHt {
    rings: MnHtRings,
    release: Option<ReleaseFn>,
    mu: Mutex<HtInner>,
    cond: Condvar,
    chunks: [AtomicPtr<Hentry>; N_CHUNKS],
    ndeferred: AtomicUsize,
}

// SAFETY: `MnHt` synchronizes all mutable fields via `mu` and `chunks`/`ndeferred` via atomics;
// raw `ring` and `obj` pointers are opaque host tokens passed back through registered callbacks.
unsafe impl Send for MnHt {}
// SAFETY: Same synchronization guarantees across threads.
unsafe impl Sync for MnHt {}

fn pend_at(p: &mut Vec<Pending>, kind: MnHkind, obj: *mut c_void, seq: u64, open_encoder: u8) {
    if obj.is_null() {
        return;
    }
    p.push(Pending {
        kind,
        obj,
        seq,
        open_encoder,
    });
}

fn pend(p: &mut Vec<Pending>, kind: MnHkind, obj: *mut c_void) {
    pend_at(p, kind, obj, 0, 0);
}

unsafe fn run_pending(
    release: Option<ReleaseFn>,
    pending: &[Pending],
    end_enc: Option<EndEncoderFn>,
) {
    if let Some(end_fn) = end_enc {
        for item in pending {
            if item.open_encoder != 0 {
                // SAFETY: `end_fn` and `item.obj` are valid encoder-closer callback and object.
                unsafe { end_fn(item.obj) };
            }
        }
    }
    if let Some(rel_fn) = release {
        for item in pending {
            // SAFETY: `rel_fn` is the table's release callback for `item.kind` and `item.obj`.
            unsafe { rel_fn(item.kind, item.obj) };
        }
    }
}

/// # Safety
/// Must be called with `t.mu` locked when `create` is `true`.
unsafe fn entry_ptr(t: &MnHt, i: u32, create: bool) -> Option<*mut Hentry> {
    if i == 0 || i >= MN_H_MAX {
        return None;
    }
    let chunk_idx = (i as usize) / CHUNK;
    let slot_idx = (i as usize) % CHUNK;
    let mut c = t.chunks[chunk_idx].load(Ordering::Acquire);
    if c.is_null() && create {
        let mut v = Vec::with_capacity(CHUNK);
        for _ in 0..CHUNK {
            v.push(Hentry::new_zeroed());
        }
        let boxed = v.into_boxed_slice();
        c = Box::into_raw(boxed).cast::<Hentry>();
        t.chunks[chunk_idx].store(c, Ordering::Release);
    }
    if c.is_null() {
        None
    } else {
        // SAFETY: `slot_idx < CHUNK`, and caller holds `t.mu` when mutating non-atomic fields.
        Some(unsafe { c.add(slot_idx) })
    }
}

fn resolve_guard<'a>(
    t: &MnHt,
    mut guard: MutexGuard<'a, HtInner>,
    h: MnHandle,
    kind: MnHkind,
) -> (MutexGuard<'a, HtInner>, Option<*mut Hentry>) {
    let i = mn_h_index(h);
    let g = mn_h_gen(h);
    if i == 0 || i >= MN_H_MAX || g == 0 {
        return (guard, None);
    }
    let end = Instant::now() + Duration::from_millis(MN_H_WAIT_MS);
    loop {
        // SAFETY: `t.mu` is held via `guard`.
        let e = unsafe { entry_ptr(t, i, false) };
        let s = e.map_or(0, |ep| unsafe { (*ep).state.load(Ordering::Acquire) });
        if s_gen(s) == g && (s & BOUND) != 0 {
            let res = if kind_ok(s_kind(s), kind) { e } else { None };
            return (guard, res);
        }
        if s_gen(s) >= g {
            return (guard, None);
        }
        let rem = end.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return (guard, None);
        }
        let (next_guard, wait_res) = t
            .cond
            .wait_timeout(guard, rem)
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
        if wait_res.timed_out() {
            return (guard, None);
        }
    }
}

fn ringpools_idx(rp: &[RingPools], ring: *mut c_void) -> Option<usize> {
    rp.iter().position(|r| r.ring == ring)
}

fn ringpools_get_or_create(rp: &mut Vec<RingPools>, ring: *mut c_void) -> usize {
    if let Some(idx) = ringpools_idx(rp, ring) {
        return idx;
    }
    rp.push(RingPools {
        ring,
        stack: Vec::new(),
    });
    rp.len() - 1
}

fn defer_release(
    t: &MnHt,
    inner: &mut HtInner,
    index: u32,
    gen: u32,
    phase: i32,
    except: *mut c_void,
) {
    let mut marks = vec![
        MnMark {
            ring: ptr::null_mut(),
            pos: 0,
            serial: 0,
        };
        MN_MAX_RINGS
    ];
    let n = if let Some(snapshot_fn) = t.rings.snapshot {
        // SAFETY: `t.rings.ctx` and `marks` buffer of `MN_MAX_RINGS` are valid.
        unsafe { snapshot_fn(t.rings.ctx, except, marks.as_mut_ptr(), MN_MAX_RINGS) }
    } else {
        0
    };
    marks.truncate(n.min(MN_MAX_RINGS));
    inner.deferred.push_back(Deferred {
        index,
        gen,
        phase,
        marks,
    });
    t.ndeferred.fetch_add(1, Ordering::Release);
}

fn unref_entry(t: &MnHt, inner: &mut HtInner, e: &mut Hentry, h: MnHandle, ring: *mut c_void) {
    e.refs -= 1;
    if e.refs != 0 {
        return;
    }
    defer_release(t, inner, mn_h_index(h), mn_h_gen(h), 1, ring);
}

fn unbind_entry(e: &mut Hentry, live: &mut usize) {
    let s = e.state.load(Ordering::Relaxed);
    e.state.store(s & !BOUND, Ordering::Release);
    *live -= 1;
}

fn pop_pool(
    t: &MnHt,
    inner: &mut HtInner,
    ring: *mut c_void,
    pool: MnHandle,
    run: &mut Vec<Pending>,
) -> i32 {
    let Some(rp_idx) = ringpools_idx(&inner.rp, ring) else {
        return -1;
    };
    let mut k = inner.rp[rp_idx].stack.len();
    while k > 0 && inner.rp[rp_idx].stack[k - 1].h != pool {
        k -= 1;
    }
    if k == 0 {
        return -1;
    }
    while inner.rp[rp_idx].stack.len() >= k {
        let Some(p) = inner.rp[rp_idx].stack.pop() else {
            break;
        };
        for item in p.items {
            // SAFETY: `t.mu` is held by caller.
            if let Some(ep) = unsafe { entry_ptr(t, mn_h_index(item), false) } {
                // SAFETY: `ep` is protected by `t.mu`.
                let e = unsafe { &mut *ep };
                let s = e.state.load(Ordering::Acquire);
                if (s & BOUND) != 0 && s_gen(s) == mn_h_gen(item) && e.refs != 0 {
                    unref_entry(t, inner, e, item, ring);
                }
            }
        }
        if p.h != pool {
            // SAFETY: `t.mu` is held by caller and `p.h` was a bound `MN_HK_POOL` handle.
            if let Some(ep) = unsafe { entry_ptr(t, mn_h_index(p.h), false) } {
                // SAFETY: `ep` is protected by `t.mu`.
                let e = unsafe { &mut *ep };
                unbind_entry(e, &mut inner.live);
                e.busy = 0;
                pend(run, MN_HK_POOL, e.obj.load(Ordering::Acquire));
                e.obj.store(ptr::null_mut(), Ordering::Release);
            }
        }
    }
    0
}

fn bind_impl(
    t: *mut MnHt,
    ring: *mut c_void,
    h: MnHandle,
    kind: MnHkind,
    obj: *mut c_void,
    own: MnOwn,
    open_encoder: bool,
) -> c_int {
    if t.is_null() {
        return -1;
    }
    let i = mn_h_index(h);
    let g = mn_h_gen(h);
    if i == 0 || i >= MN_H_MAX || g == 0 || kind == MN_HK_ANY || kind == MN_HK_ANY_OBJC {
        return -1;
    }
    // SAFETY: Caller passes valid `t` pointer.
    let tbl = unsafe { &*t };
    let mut guard = lock_mu(&tbl.mu);
    // SAFETY: `tbl.mu` is held via `guard`.
    let e_ptr = unsafe { entry_ptr(tbl, i, true) };
    let end = Instant::now() + Duration::from_millis(MN_H_WAIT_MS);
    if let Some(ep) = e_ptr {
        loop {
            // SAFETY: `ep` points into a live chunk protected by `tbl.mu`.
            let e = unsafe { &*ep };
            if e.busy == 0 || s_gen(e.state.load(Ordering::Acquire)) >= g {
                break;
            }
            let rem = end.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (next_guard, wait_res) = tbl
                .cond
                .wait_timeout(guard, rem)
                .unwrap_or_else(|err| err.into_inner());
            guard = next_guard;
            if wait_res.timed_out() {
                break;
            }
        }
    }
    let Some(ep) = e_ptr else {
        return -1;
    };
    // SAFETY: `ep` is valid and `tbl.mu` is held via `guard`.
    let e = unsafe { &mut *ep };
    if e.busy != 0 || g <= s_gen(e.state.load(Ordering::Acquire)) {
        return -1;
    }
    e.obj.store(obj, Ordering::Release);
    e.refs = 1;
    e.own = own.0 as u8;
    e.busy = 1;
    e.is_encoder = u8::from(open_encoder);
    e.open_encoder = u8::from(open_encoder);
    e.ring = ring;
    guard.seq += 1;
    e.seq = guard.seq;
    e.state
        .store(make_state(g, kind.0 as u8, true), Ordering::Release);
    guard.live += 1;
    if own == MN_OWN_AUTORELEASED {
        if let Some(rp_idx) = ringpools_idx(&guard.rp, ring) {
            if let Some(top) = guard.rp[rp_idx].stack.last_mut() {
                top.items.push(h);
            }
        }
    }
    tbl.cond.notify_all();
    0
}

/// Allocates a new handle table for a context.
///
/// # Safety
/// `rings` must point to a valid `MnHtRings` struct.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_new(
    rings: *const MnHtRings,
    release: Option<ReleaseFn>,
) -> *mut MnHt {
    if rings.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `rings` points to a readable `MnHtRings`.
    let rings_val = unsafe { *rings };
    let ht = Box::new(MnHt {
        rings: rings_val,
        release,
        mu: Mutex::new(HtInner {
            end_encoder: None,
            deferred: VecDeque::new(),
            live: 0,
            rp: Vec::new(),
            seq: 0,
        }),
        cond: Condvar::new(),
        chunks: [const { AtomicPtr::new(ptr::null_mut()) }; N_CHUNKS],
        ndeferred: AtomicUsize::new(0),
    });
    Box::into_raw(ht)
}

/// Destroys a handle table, closing any open encoders and releasing all live/deferred objects newest-first.
///
/// # Safety
/// `t` must be null or a valid pointer previously returned by `mn_ht_new` with no concurrent callers.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_free(t: *mut MnHt) {
    if t.is_null() {
        return;
    }
    // SAFETY: Caller guarantees exclusive ownership on `mn_ht_free`.
    let mut boxed = unsafe { Box::from_raw(t) };
    let mut run = Vec::new();
    let release = boxed.release;
    let end_enc;
    {
        let inner = boxed.mu.get_mut().unwrap_or_else(|e| e.into_inner());
        inner.deferred.clear();
        boxed.ndeferred.store(0, Ordering::Release);
        for c in &boxed.chunks {
            let chunk_ptr = c.swap(ptr::null_mut(), Ordering::AcqRel);
            if chunk_ptr.is_null() {
                continue;
            }
            // SAFETY: `chunk_ptr` was created from `Box<[Hentry]>` of length `CHUNK`.
            let mut chunk =
                unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(chunk_ptr, CHUNK)) };
            for e in chunk.iter_mut() {
                if e.busy != 0 {
                    let s = e.state.load(Ordering::Acquire);
                    let obj = e.obj.load(Ordering::Acquire);
                    pend_at(&mut run, s_kind(s), obj, e.seq, e.open_encoder);
                    e.open_encoder = 0;
                    e.is_encoder = 0;
                }
            }
        }
        inner.rp.clear();
        end_enc = inner.end_encoder;
    }
    run.sort_by_key(|a| core::cmp::Reverse(a.seq));
    // SAFETY: Releases are executed after releasing table structures.
    unsafe { run_pending(release, &run, end_enc) };
}

/// Binds guest handle `h` to `obj`.
///
/// # Safety
/// `t` must be a valid handle table pointer; `ring` and `obj` are opaque context pointers.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_bind(
    t: *mut MnHt,
    ring: *mut c_void,
    h: MnHandle,
    kind: MnHkind,
    obj: *mut c_void,
    own: MnOwn,
) -> c_int {
    bind_impl(t, ring, h, kind, obj, own, false)
}

/// Binds an encoder handle with optional open-encoder tracking.
///
/// # Safety
/// `t` must be a valid handle table pointer; `obj` and `ring` are opaque pointers.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_bind_encoder(
    t: *mut MnHt,
    h: MnHandle,
    kind: u8,
    obj: *mut c_void,
    ring: *mut c_void,
    open_encoder: c_int,
) -> c_int {
    bind_impl(
        t,
        ring,
        h,
        MnHkind(kind as u32),
        obj,
        MN_OWN_AUTORELEASED,
        open_encoder != 0,
    )
}

/// Resolves handle `h`, returning the bound object and setting `*ok` to `1` on success or `0` on failure.
///
/// # Safety
/// `t` must be a valid handle table pointer and `ok` must be non-null and writable.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_get(
    t: *mut MnHt,
    h: MnHandle,
    kind: MnHkind,
    ok: *mut c_int,
) -> *mut c_void {
    if t.is_null() {
        if !ok.is_null() {
            // SAFETY: Caller passed writable `ok`.
            unsafe { *ok = 0 };
        }
        return ptr::null_mut();
    }
    // SAFETY: `t` is valid for shared access.
    let tbl = unsafe { &*t };
    let i = mn_h_index(h);
    if i != 0 && i < MN_H_MAX {
        let c = tbl.chunks[(i as usize) / CHUNK].load(Ordering::Acquire);
        if !c.is_null() {
            // SAFETY: `i % CHUNK < CHUNK`.
            let e = unsafe { &*c.add((i as usize) % CHUNK) };
            let s = e.state.load(Ordering::Acquire);
            if (s & BOUND) != 0 && s_gen(s) == mn_h_gen(h) && kind_ok(s_kind(s), kind) {
                let o = e.obj.load(Ordering::Acquire);
                // H7: the re-check may be `Relaxed` — the `Acquire` load above already
                // prevents this state load from being reordered before the payload read,
                // and writers invalidate `state` (Release) before mutating `obj` on unbind
                // and store `obj` (Release) before publishing `state` on bind, so a matching
                // re-check implies the payload is consistent with `s`.
                if e.state.load(Ordering::Relaxed) == s {
                    if !ok.is_null() {
                        // SAFETY: Caller passed writable `ok`.
                        unsafe { *ok = 1 };
                    }
                    return o;
                }
            }
        }
    }
    let guard = lock_mu(&tbl.mu);
    let (guard, e_opt) = resolve_guard(tbl, guard, h, kind);
    // SAFETY: `e_opt` points to an `Hentry` inside `tbl.chunks` while `guard` is held.
    let o = e_opt.map_or(ptr::null_mut(), |ep| unsafe {
        (*ep).obj.load(Ordering::Acquire)
    });
    let found = e_opt.is_some();
    drop(guard);
    if !ok.is_null() {
        // SAFETY: Caller passed writable `ok`.
        unsafe { *ok = c_int::from(found) };
    }
    o
}

/// Increments the reference count of handle `h`.
///
/// # Safety
/// `t` must be a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_retain(t: *mut MnHt, h: MnHandle) -> c_int {
    if t.is_null() {
        return -1;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let guard = lock_mu(&tbl.mu);
    let (guard, e_opt) = resolve_guard(tbl, guard, h, MN_HK_ANY);
    let res = if let Some(ep) = e_opt {
        // SAFETY: `ep` is protected by `guard`.
        unsafe { (*ep).refs += 1 };
        0
    } else {
        -1
    };
    drop(guard);
    res
}

/// Decrements the reference count of handle `h`, scheduling a 2-phase deferred release on zero.
///
/// # Safety
/// `t` must be a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_release(t: *mut MnHt, ring: *mut c_void, h: MnHandle) -> c_int {
    if t.is_null() {
        return -1;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let mut run = Vec::new();
    let end_enc;
    let r;
    {
        let mut guard = lock_mu(&tbl.mu);
        // SAFETY: `guard` holds `tbl.mu`.
        let is_pool = unsafe { entry_ptr(tbl, mn_h_index(h), false) }
            .is_some_and(|ep| unsafe { s_kind((*ep).state.load(Ordering::Acquire)) } == MN_HK_POOL);
        let want = if is_pool { MN_HK_POOL } else { MN_HK_ANY };
        let (mut next_guard, e_opt) = resolve_guard(tbl, guard, h, want);
        r = if let Some(ep) = e_opt {
            // SAFETY: `ep` is protected by `next_guard`.
            let e = unsafe { &mut *ep };
            if e.refs != 0 && (!is_pool || e.ring == ring) {
                if is_pool {
                    pop_pool(tbl, &mut next_guard, ring, h, &mut run);
                    e.refs = 0;
                    unbind_entry(e, &mut next_guard.live);
                    e.busy = 0;
                    pend(&mut run, MN_HK_POOL, e.obj.load(Ordering::Acquire));
                    e.obj.store(ptr::null_mut(), Ordering::Release);
                    tbl.cond.notify_all();
                } else {
                    unref_entry(tbl, &mut next_guard, e, h, ring);
                }
                0
            } else {
                -1
            }
        } else {
            -1
        };
        guard = next_guard;
        end_enc = guard.end_encoder;
    }
    // SAFETY: Pending releases run outside lock.
    unsafe { run_pending(tbl.release, &run, end_enc) };
    r
}

/// Runs deferred releases whose rings have passed their marks.
///
/// # Safety
/// `t` must be a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_sweep(t: *mut MnHt, ring: *mut c_void) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    if tbl.ndeferred.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut run = Vec::new();
    let end_enc;
    {
        let mut guard = lock_mu(&tbl.mu);
        while let Some(front) = guard.deferred.front() {
            let passed = if let Some(passed_fn) = tbl.rings.passed {
                // SAFETY: `tbl.rings.ctx` and `front.marks` are valid.
                unsafe { passed_fn(tbl.rings.ctx, front.marks.as_ptr(), front.marks.len()) != 0 }
            } else {
                true
            };
            if !passed {
                break;
            }
            let Some(d) = guard.deferred.pop_front() else {
                break;
            };
            tbl.ndeferred.fetch_sub(1, Ordering::Release);
            let inner = &mut *guard;
            // SAFETY: `guard` holds `tbl.mu`.
            if let Some(ep) = unsafe { entry_ptr(tbl, d.index, false) } {
                // SAFETY: `ep` is protected by `guard`.
                let e = unsafe { &mut *ep };
                if d.phase == 1 && e.refs == 0 && s_gen(e.state.load(Ordering::Acquire)) == d.gen {
                    unbind_entry(e, &mut inner.live);
                    defer_release(tbl, inner, d.index, d.gen, 2, ring);
                } else if d.phase == 2 {
                    let s = e.state.load(Ordering::Acquire);
                    let obj = e.obj.load(Ordering::Acquire);
                    pend_at(&mut run, s_kind(s), obj, 0, e.open_encoder);
                    e.open_encoder = 0;
                    e.is_encoder = 0;
                    e.obj.store(ptr::null_mut(), Ordering::Release);
                    e.busy = 0;
                    tbl.cond.notify_all();
                }
            }
        }
        end_enc = guard.end_encoder;
    }
    // SAFETY: Pending releases run outside lock.
    unsafe { run_pending(tbl.release, &run, end_enc) };
}

/// Pushes an autorelease pool onto `ring`'s stack.
///
/// # Safety
/// `t` must be a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_pool_push(t: *mut MnHt, ring: *mut c_void, pool: MnHandle) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let guard = lock_mu(&tbl.mu);
    let (mut guard, e_opt) = resolve_guard(tbl, guard, pool, MN_HK_POOL);
    if let Some(ep) = e_opt {
        // SAFETY: `ep` is protected by `guard`.
        if unsafe { (*ep).ring == ring } {
            let idx = ringpools_get_or_create(&mut guard.rp, ring);
            guard.rp[idx].stack.push(Hpool {
                h: pool,
                items: Vec::new(),
            });
        }
    }
}

/// Pops `pool` (and any inner pools) from `ring`'s stack, dropping one reference per item.
///
/// # Safety
/// `t` must be a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_pool_pop(t: *mut MnHt, ring: *mut c_void, pool: MnHandle) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let mut run = Vec::new();
    let end_enc;
    {
        let mut guard = lock_mu(&tbl.mu);
        pop_pool(tbl, &mut guard, ring, pool, &mut run);
        end_enc = guard.end_encoder;
        tbl.cond.notify_all();
    }
    // SAFETY: Pending releases run outside lock.
    unsafe { run_pending(tbl.release, &run, end_enc) };
}

/// Cleans up any open autorelease pools left by `ring` when its thread ends.
///
/// # Safety
/// `t` must be a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_ring_end(t: *mut MnHt, ring: *mut c_void) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let mut run = Vec::new();
    let end_enc;
    {
        let mut guard = lock_mu(&tbl.mu);
        if let Some(rp_idx) = ringpools_idx(&guard.rp, ring) {
            if let Some(bottom) = guard.rp[rp_idx].stack.first().map(|p| p.h) {
                pop_pool(tbl, &mut guard, ring, bottom, &mut run);
                // SAFETY: `guard` holds `tbl.mu`.
                if let Some(ep) = unsafe { entry_ptr(tbl, mn_h_index(bottom), false) } {
                    // SAFETY: `ep` is protected by `guard`.
                    let e = unsafe { &mut *ep };
                    unbind_entry(e, &mut guard.live);
                    e.busy = 0;
                    pend(&mut run, MN_HK_POOL, e.obj.load(Ordering::Acquire));
                    e.obj.store(ptr::null_mut(), Ordering::Release);
                }
            }
            guard.rp.swap_remove(rp_idx);
            tbl.cond.notify_all();
        }
        end_enc = guard.end_encoder;
    }
    // SAFETY: Pending releases run outside lock.
    unsafe { run_pending(tbl.release, &run, end_enc) };
}

/// Sets the callback used to close open command encoders during deferred release or teardown.
///
/// # Safety
/// `t` must be null or a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_set_encoder_closer(t: *mut MnHt, end_enc: Option<EndEncoderFn>) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let mut guard = lock_mu(&tbl.mu);
    guard.end_encoder = end_enc;
}

/// Updates encoder tracking flags for handle `h`.
///
/// # Safety
/// `t` must be null or a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_mark_encoder(t: *mut MnHt, h: MnHandle, open: c_int) {
    let i = mn_h_index(h);
    let g = mn_h_gen(h);
    if t.is_null() || i == 0 || i >= MN_H_MAX || g == 0 {
        return;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let _guard = lock_mu(&tbl.mu);
    // SAFETY: `tbl.mu` is held via `_guard`.
    if let Some(ep) = unsafe { entry_ptr(tbl, i, false) } {
        // SAFETY: `ep` is protected by `_guard`.
        let e = unsafe { &mut *ep };
        if e.busy != 0 && s_gen(e.state.load(Ordering::Acquire)) == g {
            if open != 0 {
                e.is_encoder = 1;
            }
            e.open_encoder = u8::from(open != 0);
        }
    }
}

/// Closes a tracked open encoder on first close (`1`); returns `0` if already closed.
///
/// # Safety
/// `t` must be null or a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_try_close_encoder(t: *mut MnHt, h: MnHandle) -> c_int {
    let i = mn_h_index(h);
    let g = mn_h_gen(h);
    if t.is_null() || i == 0 || i >= MN_H_MAX || g == 0 {
        return 1;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let _guard = lock_mu(&tbl.mu);
    let mut ret = 1;
    // SAFETY: `tbl.mu` is held via `_guard`.
    if let Some(ep) = unsafe { entry_ptr(tbl, i, false) } {
        // SAFETY: `ep` is protected by `_guard`.
        let e = unsafe { &mut *ep };
        if e.busy != 0 && s_gen(e.state.load(Ordering::Acquire)) == g {
            if e.is_encoder == 0 {
                ret = 1;
            } else if e.open_encoder != 0 {
                e.open_encoder = 0;
                ret = 1;
            } else {
                ret = 0;
            }
        }
    }
    ret
}

/// Returns the number of currently bound handles.
///
/// # Safety
/// `t` must be null or a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_live(t: *mut MnHt) -> usize {
    if t.is_null() {
        return 0;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    let guard = lock_mu(&tbl.mu);
    guard.live
}

/// Returns the number of deferred releases currently waiting on rings.
///
/// # Safety
/// `t` must be null or a valid handle table pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_ht_deferred(t: *mut MnHt) -> usize {
    if t.is_null() {
        return 0;
    }
    // SAFETY: `t` is valid.
    let tbl = unsafe { &*t };
    tbl.ndeferred.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::super::types::{MN_HK_LISTENER, MN_OWN_PLUS1};
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    struct ReleaseLog {
        items: Mutex<Vec<(MnHkind, usize)>>,
        closed: Mutex<Vec<usize>>,
        gate: AtomicBool,
    }

    impl ReleaseLog {
        fn new() -> Self {
            Self {
                items: Mutex::new(Vec::new()),
                closed: Mutex::new(Vec::new()),
                gate: AtomicBool::new(false),
            }
        }
    }

    static LOG_PTR: Mutex<Option<Arc<ReleaseLog>>> = Mutex::new(None);

    unsafe extern "C" fn test_snapshot(
        _ctx: *mut c_void,
        except: *mut c_void,
        marks: *mut MnMark,
        cap: usize,
    ) -> usize {
        if cap == 0 {
            return 0;
        }
        // SAFETY: `marks` has capacity >= 1.
        unsafe {
            *marks = MnMark {
                ring: except,
                pos: 1,
                serial: 1,
            };
        }
        1
    }

    unsafe extern "C" fn test_passed(ctx: *mut c_void, _marks: *const MnMark, _n: usize) -> c_int {
        if ctx.is_null() {
            return 1;
        }
        // SAFETY: `ctx` points to an `AtomicBool` in test.
        let gate = unsafe { &*ctx.cast::<AtomicBool>() };
        c_int::from(gate.load(Ordering::Acquire))
    }

    unsafe extern "C" fn test_release(kind: MnHkind, obj: *mut c_void) {
        let guard = LOG_PTR.lock().unwrap();
        if let Some(log) = guard.as_ref() {
            log.items.lock().unwrap().push((kind, obj as usize));
        }
    }

    unsafe extern "C" fn test_close_encoder(obj: *mut c_void) {
        let guard = LOG_PTR.lock().unwrap();
        if let Some(log) = guard.as_ref() {
            log.closed.lock().unwrap().push(obj as usize);
        }
    }

    fn make_handle(gen: u32, idx: u32) -> MnHandle {
        ((gen as u64) << 32) | (idx as u64)
    }

    #[test]
    fn bind_get_stale_and_deferred_two_phase_release() {
        let _test_guard = super::super::tests::test_lock();
        let log = Arc::new(ReleaseLog::new());
        *LOG_PTR.lock().unwrap() = Some(Arc::clone(&log));

        let rings = MnHtRings {
            ctx: ptr::from_ref(&log.gate).cast_mut().cast::<c_void>(),
            snapshot: Some(test_snapshot),
            passed: Some(test_passed),
        };
        // SAFETY: `rings` points to valid test stack struct.
        let t = unsafe { mn_ht_new(&rings, Some(test_release)) };
        assert!(!t.is_null());

        let ring1 = 0x1000usize as *mut c_void;
        let h1 = make_handle(1, 1);
        let obj1 = 0xdead_beefusize as *mut c_void;

        // SAFETY: Valid `t`, `ring1`, `h1`, `obj1`.
        unsafe {
            assert_eq!(mn_ht_bind(t, ring1, h1, MN_HK_OBJC, obj1, MN_OWN_PLUS1), 0);
            assert_eq!(mn_ht_live(t), 1);

            let mut ok = 0;
            assert_eq!(mn_ht_get(t, h1, MN_HK_OBJC, &mut ok), obj1);
            assert_eq!(ok, 1);
            // MN_HK_ANY_OBJC matches MN_HK_OBJC; wrong kind fails.
            assert_eq!(mn_ht_get(t, h1, MN_HK_ANY_OBJC, &mut ok), obj1);
            assert_eq!(ok, 1);
            assert!(mn_ht_get(t, h1, MN_HK_LISTENER, &mut ok).is_null());
            assert_eq!(ok, 0);
            // Stale generation (same index, older generation 0 or re-bound gen).
            assert!(mn_ht_get(t, make_handle(0, 1), MN_HK_ANY, &mut ok).is_null());
            assert_eq!(ok, 0);
            // Duplicate bind at same generation fails.
            assert_eq!(mn_ht_bind(t, ring1, h1, MN_HK_OBJC, obj1, MN_OWN_PLUS1), -1);

            // Release schedules phase 1.
            assert_eq!(mn_ht_release(t, ring1, h1), 0);
            assert_eq!(mn_ht_deferred(t), 1);
            assert_eq!(mn_ht_live(t), 1);

            // Gate closed -> sweep does not advance.
            mn_ht_sweep(t, ring1);
            assert_eq!(mn_ht_deferred(t), 1);
            assert!(log.items.lock().unwrap().is_empty());

            // Gate open -> phase 1 unbinds and schedules phase 2.
            log.gate.store(true, Ordering::Release);
            mn_ht_sweep(t, ring1);
            // Since `passed` returns true on phase 2 in the same sweep loop, both phases finish!
            assert_eq!(mn_ht_live(t), 0);
            assert_eq!(mn_ht_deferred(t), 0);
            assert_eq!(*log.items.lock().unwrap(), vec![(MN_HK_OBJC, 0xdead_beef)]);

            // Now index 1 can be rebound with generation 2.
            let h2 = make_handle(2, 1);
            let obj2 = 0xcafe_babeusize as *mut c_void;
            assert_eq!(mn_ht_bind(t, ring1, h2, MN_HK_OBJC, obj2, MN_OWN_PLUS1), 0);
            // Stale gen 1 fails.
            assert!(mn_ht_get(t, h1, MN_HK_ANY, &mut ok).is_null());
            assert_eq!(ok, 0);
            assert_eq!(mn_ht_get(t, h2, MN_HK_ANY, &mut ok), obj2);
            assert_eq!(ok, 1);

            mn_ht_free(t);
        }
        *LOG_PTR.lock().unwrap() = None;
    }

    #[test]
    fn pools_ring_end_encoders_and_newest_first_free() {
        let _test_guard = super::super::tests::test_lock();
        let log = Arc::new(ReleaseLog::new());
        log.gate.store(true, Ordering::Release);
        *LOG_PTR.lock().unwrap() = Some(Arc::clone(&log));

        let rings = MnHtRings {
            ctx: ptr::from_ref(&log.gate).cast_mut().cast::<c_void>(),
            snapshot: Some(test_snapshot),
            passed: Some(test_passed),
        };
        // SAFETY: Valid `rings`.
        let t = unsafe { mn_ht_new(&rings, Some(test_release)) };
        let ring = 0x2000usize as *mut c_void;

        // SAFETY: Valid `t` and handles.
        unsafe {
            mn_ht_set_encoder_closer(t, Some(test_close_encoder));

            let p_outer = make_handle(1, 10);
            let p_inner = make_handle(1, 11);
            let obj_a = make_handle(1, 12);
            let enc_h = make_handle(1, 13);

            assert_eq!(
                mn_ht_bind(
                    t,
                    ring,
                    p_outer,
                    MN_HK_POOL,
                    0x10usize as *mut c_void,
                    MN_OWN_PLUS1
                ),
                0
            );
            mn_ht_pool_push(t, ring, p_outer);

            assert_eq!(
                mn_ht_bind(
                    t,
                    ring,
                    p_inner,
                    MN_HK_POOL,
                    0x11usize as *mut c_void,
                    MN_OWN_PLUS1
                ),
                0
            );
            mn_ht_pool_push(t, ring, p_inner);

            // Autoreleased handle joins inner pool.
            assert_eq!(
                mn_ht_bind(
                    t,
                    ring,
                    obj_a,
                    MN_HK_OBJC,
                    0x12usize as *mut c_void,
                    MN_OWN_AUTORELEASED
                ),
                0
            );
            assert_eq!(mn_ht_retain(t, obj_a), 0);

            // Pop inner only; inner itself is released by its caller (`mn_ht_release`), leaving outer open.
            mn_ht_pool_pop(t, ring, p_inner);
            assert_eq!(mn_ht_release(t, ring, p_inner), 0);
            assert_eq!(*log.items.lock().unwrap(), vec![(MN_HK_POOL, 0x11)]);
            assert_eq!(mn_ht_deferred(t), 0);
            // Drop the extra retain on obj_a -> deferred.
            assert_eq!(mn_ht_release(t, ring, obj_a), 0);
            assert_eq!(mn_ht_deferred(t), 1);

            // Bind open encoder inside p_outer and close it once; second close returns 0.
            assert_eq!(
                mn_ht_bind_encoder(
                    t,
                    enc_h,
                    MN_HK_OBJC.0 as u8,
                    0x13usize as *mut c_void,
                    ring,
                    1
                ),
                0
            );
            assert_eq!(mn_ht_try_close_encoder(t, enc_h), 1);
            assert_eq!(mn_ht_try_close_encoder(t, enc_h), 0);

            // Re-open encoder and leave p_outer on ring, then end ring.
            mn_ht_mark_encoder(t, enc_h, 1);
            mn_ht_ring_end(t, ring);
            // `p_outer` released immediately; `obj_a` and `enc_h` deferred (both swept when gate is open).
            mn_ht_sweep(t, ring);
            assert_eq!(mn_ht_live(t), 0);
            assert_eq!(mn_ht_deferred(t), 0);
            assert_eq!(*log.closed.lock().unwrap(), vec![0x13]);

            // Newest-first ordering on `mn_ht_free`.
            log.items.lock().unwrap().clear();
            let first = make_handle(1, 20);
            let second = make_handle(1, 21);
            assert_eq!(
                mn_ht_bind(
                    t,
                    ring,
                    first,
                    MN_HK_OBJC,
                    0x200usize as *mut c_void,
                    MN_OWN_PLUS1
                ),
                0
            );
            assert_eq!(
                mn_ht_bind(
                    t,
                    ring,
                    second,
                    MN_HK_OBJC,
                    0x201usize as *mut c_void,
                    MN_OWN_PLUS1
                ),
                0
            );
            mn_ht_free(t);
            assert_eq!(
                *log.items.lock().unwrap(),
                vec![(MN_HK_OBJC, 0x201), (MN_HK_OBJC, 0x200)]
            );
        }
        *LOG_PTR.lock().unwrap() = None;
    }
}
