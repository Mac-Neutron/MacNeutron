//! Host-side record marshaller, per-ring scratch arena, and batch autorelease pool
//! (`vm/metal/wm/marshal.c`).

use core::cell::Cell;
use core::ffi::{c_int, c_void, CStr};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use std::alloc::{alloc, dealloc, Layout};

use crate::ring::{MN_EINVAL, MN_PAGE, MN_REPLY_BYTES};

use super::htable::{
    mn_ht_bind, mn_ht_bind_encoder, mn_ht_deferred, mn_ht_get, mn_ht_live, mn_ht_pool_push,
    mn_ht_release, mn_ht_retain, mn_ht_sweep, mn_ht_try_close_encoder,
};
use super::invoke::{
    mn_wm_autorelease_pop, mn_wm_autorelease_push, mn_wm_invoke, mn_wm_release_object,
};
use super::memory::{mn_wm_drop_hold, mn_wm_notify_attach, mn_wm_special};
use super::types::{
    MnHandle, MnHkind, MnOwn, MnWmCall, MnWmCtx, MnWmField, MnWmHold, MnWmHregion, MnWmNested,
    MnWmNotifyAttach, MnWmRhdr, MnWmState, MnWmStats, MnWmTables, NtStatus, MN_HK_POOL,
    MN_OWN_AUTORELEASED, MN_OWN_BORROWED, MN_RH_BLOB, MN_RH_INLINE, MN_RH_NONE, MN_RH_SCRATCH,
    MN_SP_NONE, MN_SP_RELEASE, MN_SP_RETAIN, MN_STATUS_BUFFER_TOO_SMALL, MN_STATUS_INVALID_HANDLE,
    MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_IMPLEMENTED, MN_STATUS_UNSUCCESSFUL,
    MN_WM_GUEST_WCHAR, MN_WM_LOCAL, MN_WM_MAX_HOLDS, MN_WM_MAX_OUTS, MN_WM_MAX_REGIONS,
    MN_WM_NOTIFY_ATTACH, MN_WM_REFUSED, MN_WM_SLOTS, MN_WM_STATS, WMF_ARRAY, WMF_BLOB_PTR,
    WMF_DEREF, WMF_HANDLE_IN, WMF_HANDLE_OUT, WMF_IN, WMF_INOUT, WMF_OUT, WMF_STR_IN, WMF_UNION,
    WMF_WSTR_IN,
};

const NO_SLOT: u32 = u32::MAX;
const MAX_DEPTH: i32 = 4;
const ARENA_HOLDS: usize = 4;
const CHUNK_BYTES: usize = 1 << 20;

pub type TableInvokeFn = unsafe extern "C" fn(params: *mut c_void) -> NtStatus;

#[cfg(not(test))]
extern "C" {
    static mn_wm_calls: [MnWmCall; MN_WM_SLOTS];
    static mn_wm_nested: MnWmNested;

    fn mn_executor_blob_hold(
        ctx_id: u32,
        blob_id: u64,
        offset: u64,
        len: u64,
        hold: *mut *mut c_void,
    ) -> *mut c_void;
    fn mn_executor_blob_release(hold: *mut c_void);
}

#[cfg(test)]
unsafe fn mn_executor_blob_hold(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: Unit tests delegate directly to `crate::executor::blob_hold`.
    unsafe { crate::executor::blob_hold(ctx_id, blob_id, offset, len, hold) }
}

#[cfg(test)]
unsafe fn mn_executor_blob_release(hold: *mut c_void) {
    // SAFETY: Unit tests delegate directly to `crate::executor::blob_release`.
    unsafe { crate::executor::blob_release(hold) };
}

#[cfg(test)]
static TEST_WM_CALLS: [MnWmCall; MN_WM_SLOTS] = [MnWmCall {
    name: ptr::null(),
    params_size: 0,
    mode: MN_WM_REFUSED,
    special: MN_SP_NONE,
    nfields: 0,
    refuse_status: MN_STATUS_NOT_IMPLEMENTED,
    fields: ptr::null(),
    tables: ptr::null(),
}; MN_WM_SLOTS];

#[cfg(test)]
static TEST_WM_NESTED: MnWmNested = MnWmNested {
    nfields: 0,
    fields: ptr::null(),
};

#[inline]
fn wm_call_desc(slot: usize) -> &'static MnWmCall {
    #[cfg(not(test))]
    // SAFETY: `mn_wm_calls` is a static `[MnWmCall; MN_WM_SLOTS]` exported by `calls.c`; `slot < MN_WM_SLOTS`.
    unsafe {
        &mn_wm_calls[slot]
    }
    #[cfg(test)]
    {
        &TEST_WM_CALLS[slot]
    }
}

#[inline]
unsafe fn wm_nested_ptr(idx: usize) -> *const MnWmNested {
    #[cfg(not(test))]
    // SAFETY: `idx` is bounded by `calls.c`'s descriptor tables.
    unsafe {
        (&raw const mn_wm_nested).add(idx)
    }
    #[cfg(test)]
    {
        let _ = idx;
        &raw const TEST_WM_NESTED
    }
}

#[inline]
const fn pad8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
const fn is_ptr(kind: u8) -> bool {
    matches!(
        kind,
        WMF_IN | WMF_OUT | WMF_INOUT | WMF_STR_IN | WMF_BLOB_PTR | WMF_WSTR_IN
    )
}

#[inline]
const fn is_string(kind: u8) -> bool {
    kind == WMF_STR_IN || kind == WMF_WSTR_IN
}

#[inline]
const fn ready(sp: u8) -> bool {
    sp != MN_SP_RETAIN && sp != MN_SP_RELEASE
}

/// # Safety
/// `base` must point to a valid parameter/struct copy matching `f`.
unsafe fn read_count(base: *const u8, f: &MnWmField) -> u64 {
    // SAFETY: `f.count_offset` lies inside `base`.
    let mut at = unsafe { base.add(f.count_offset as usize) };
    if (f.flags & WMF_DEREF) != 0 {
        // SAFETY: `at` holds a pointer to the count field when `WMF_DEREF` is set.
        at = unsafe { ptr::read_unaligned(at.cast::<*const u8>()) };
        if at.is_null() {
            return 0;
        }
    }
    // SAFETY: `at` has `f.count_width` readable bytes.
    unsafe {
        match f.count_width {
            1 => *at as u64,
            2 => ptr::read_unaligned(at.cast::<u16>()) as u64,
            4 => ptr::read_unaligned(at.cast::<u32>()) as u64,
            _ => ptr::read_unaligned(at.cast::<u64>()),
        }
    }
}

/// # Safety
/// `base` must point to a valid parameter/struct copy matching `f`; `f.kind` must not be a string kind.
unsafe fn region_len(base: *const u8, f: &MnWmField) -> u64 {
    if (f.flags & WMF_ARRAY) == 0 {
        return f.size as u64;
    }
    // SAFETY: `base` matches `f`.
    let n = unsafe { read_count(base, f) };
    if f.size != 0 && n > (u32::MAX as u64) / (f.size as u64) {
        u64::MAX
    } else {
        n * (f.size as u64)
    }
}

/// # Safety
/// `t` must be null or point to a valid `MnWmTables`.
unsafe fn nested_of(t: *const MnWmTables, f: &MnWmField) -> *const MnWmNested {
    if f.nested == 0 || f.kind == WMF_UNION {
        return ptr::null();
    }
    let idx = (f.nested as usize) - 1;
    if !t.is_null() {
        // SAFETY: `t` points to valid descriptor tables and `idx` is in bounds.
        unsafe { (*t).nested.add(idx) }
    } else {
        // SAFETY: `idx` is in bounds of `mn_wm_nested`.
        unsafe { wm_nested_ptr(idx) }
    }
}

/// # Safety
/// `t` must be null or valid; `base` must match `f`.
unsafe fn variant_of(t: *const MnWmTables, f: &MnWmField, base: *const u8) -> *const MnWmNested {
    if t.is_null() || f.nested == 0 {
        return ptr::null();
    }
    // SAFETY: `t` is non-null and valid.
    let unions = unsafe { (*t).unions };
    if unions.is_null() {
        return ptr::null();
    }
    // SAFETY: `f.nested - 1` is a valid index into `t.unions`.
    let u = unsafe { &*unions.add((f.nested as usize) - 1) };
    // SAFETY: `base` matches `f`.
    let d = unsafe { read_count(base, f) };
    for i in 0..(u.nvalues as usize) {
        // SAFETY: `i < u.nvalues`.
        let val = unsafe { *u.values.add(i) };
        if val as u64 == d {
            // SAFETY: `i < u.nvalues`.
            let ni = unsafe { *u.nested.add(i) };
            return if ni != 0 {
                // SAFETY: `ni - 1` is a valid index into `t.nested`.
                unsafe { (*t).nested.add((ni as usize) - 1) }
            } else {
                ptr::null()
            };
        }
    }
    ptr::null()
}

// ---- Per-ring scratch arena (ring_state word 1) ----

struct Chunk {
    ptr: NonNull<u8>,
    cap: usize,
    used: usize,
}

impl Chunk {
    fn new(cap: usize) -> Option<Self> {
        let layout = Layout::from_size_align(cap, 16).ok()?;
        // SAFETY: `layout` has non-zero size (`cap >= CHUNK_BYTES`) and power-of-two alignment 16.
        let raw = unsafe { alloc(layout) };
        NonNull::new(raw).map(|ptr| Self { ptr, cap, used: 0 })
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        if let Ok(layout) = Layout::from_size_align(self.cap, 16) {
            // SAFETY: `self.ptr` was allocated with `layout`.
            unsafe { dealloc(self.ptr.as_ptr(), layout) };
        }
    }
}

struct Arena {
    chunks: Vec<Chunk>,
    nholds: usize,
    held: [u64; ARENA_HOLDS],
    holds: [*mut c_void; ARENA_HOLDS],
}

impl Arena {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            nholds: 0,
            held: [0; ARENA_HOLDS],
            holds: [ptr::null_mut(); ARENA_HOLDS],
        }
    }

    fn reset(&mut self) {
        while self.nholds != 0 {
            self.nholds -= 1;
            // SAFETY: `self.holds[self.nholds]` came from `mn_executor_blob_hold`.
            unsafe { mn_executor_blob_release(self.holds[self.nholds]) };
        }
        while self.chunks.len() > 1 {
            self.chunks.pop();
        }
        if let Some(c) = self.chunks.first_mut() {
            c.used = 0;
        }
    }

    fn alloc(&mut self, n: usize) -> *mut u8 {
        if let Some(c) = self.chunks.last_mut() {
            let at = (c.used + 15) & !15;
            if at <= c.cap && n <= c.cap - at {
                c.used = at + n;
                // SAFETY: `at + n <= c.cap` within `c.ptr`.
                return unsafe { c.ptr.as_ptr().add(at) };
            }
        }
        let cap = n.saturating_add(16).max(CHUNK_BYTES);
        let Some(mut c) = Chunk::new(cap) else {
            return ptr::null_mut();
        };
        c.used = n;
        let p = c.ptr.as_ptr();
        self.chunks.push(c);
        p
    }
}

unsafe fn arena_of(ring: *mut c_void) -> *mut Arena {
    if ring.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ring_state` has 8 words; word 1 is reserved for the marshaller's arena pointer.
    let slot = unsafe { ring.cast::<*mut Arena>().add(1) };
    // SAFETY: Single-owner access per ring drain.
    if unsafe { *slot }.is_null() {
        let a = Box::into_raw(Box::new(Arena::new()));
        // SAFETY: `slot` is writable.
        unsafe { *slot = a };
    }
    // SAFETY: `slot` is readable.
    unsafe { *slot }
}

/// Helper for unit tests in sibling modules to initialize a state's arena.
#[cfg(test)]
pub(crate) unsafe fn set_test_arena_for_state(k: *mut MnWmState, ring: *mut c_void) {
    // SAFETY: `ring` is a `[u64; 8]` ring state buffer.
    unsafe { (*k).arena = arena_of(ring).cast::<c_void>() };
}

/// Allocates `n` 16-byte aligned bytes in the current call's scratch arena.
///
/// # Safety
/// `k` must point to a valid `MnWmState` with an initialized `arena`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_alloc(k: *mut MnWmState, n: usize) -> *mut c_void {
    if k.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `k` and `(*k).arena` are valid for the duration of the call.
    let a = unsafe { (*k).arena.cast::<Arena>() };
    if a.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `a` is exclusively owned by this ring call.
    unsafe { (*a).alloc(n) }.cast::<c_void>()
}

unsafe fn scratch_of(k: *mut MnWmState, blob: u64, offset: u64, len: u64) -> *mut u8 {
    // SAFETY: `k` and `(*k).arena` are valid.
    let a = unsafe { &mut *(*k).arena.cast::<Arena>() };
    let mut i = 0usize;
    while i < a.nholds && a.held[i] != blob {
        i += 1;
    }
    if i == ARENA_HOLDS {
        return ptr::null_mut();
    }
    let mut hold = ptr::null_mut();
    // SAFETY: `k.c` is valid; holds `[offset, offset + len)` of `blob`.
    let p = unsafe { mn_executor_blob_hold((*(*k).c).ctx_id, blob, offset, len, &raw mut hold) };
    if p.is_null() {
        return ptr::null_mut();
    }
    if i < a.nholds {
        // SAFETY: Already held for this call; release duplicate hold immediately.
        unsafe { mn_executor_blob_release(hold) };
    } else {
        a.held[i] = blob;
        a.holds[i] = hold;
        a.nholds += 1;
    }
    p.cast::<u8>()
}

/// Frees the marshaller's arena stored in `ring_state` word 1.
///
/// # Safety
/// `ring` must be null or point to an 8-word `ring_state` array.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_ring_end(ring: *mut c_void) {
    if ring.is_null() {
        return;
    }
    // SAFETY: `ring_state` word 1 belongs to the marshaller.
    let slot = unsafe { ring.cast::<*mut Arena>().add(1) };
    // SAFETY: Reading `slot`.
    let a = unsafe { *slot };
    if !a.is_null() {
        // SAFETY: `a` was allocated with `Box::into_raw` in `arena_of`.
        let mut boxed = unsafe { Box::from_raw(a) };
        boxed.reset();
        drop(boxed);
    }
    // SAFETY: Clearing `slot`.
    unsafe { *slot = ptr::null_mut() };
}

unsafe fn take_data(
    k: *mut MnWmState,
    f: *const MnWmField,
    kind: u8,
    want: u64,
    copy: c_int,
    host: *mut *mut u8,
    len_out: *mut u32,
) -> NtStatus {
    // SAFETY: `host` and `len_out` are writable; `k` is valid.
    let state = unsafe {
        *host = ptr::null_mut();
        *len_out = 0;
        &mut *k
    };
    if state.len.saturating_sub(state.pos) < size_of::<MnWmRhdr>() as u32 {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `state.pos + size_of::<MnWmRhdr>() <= state.len`.
    let h = unsafe { ptr::read_unaligned(state.rec.add(state.pos as usize).cast::<MnWmRhdr>()) };
    state.pos += size_of::<MnWmRhdr>() as u32;
    if h.how == MN_RH_NONE {
        return 0;
    }
    if (want != u64::MAX && (h.len as u64) != want) || (is_string(kind) && h.len == 0) {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let mut src: *const u8 = ptr::null();
    let mut scratch: *mut u8 = ptr::null_mut();
    if h.how == MN_RH_INLINE {
        if kind != WMF_OUT {
            if h.len > state.len.saturating_sub(state.pos) {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.pos + h.len <= state.len`.
            src = unsafe { state.rec.add(state.pos as usize) };
            let adv = pad8(h.len as u64) as u32;
            state.pos = state.pos.saturating_add(adv);
        } else if h.len
            > (MN_REPLY_BYTES as u32)
                .saturating_sub(1024)
                .saturating_sub(state.out_bytes)
        {
            return MN_STATUS_BUFFER_TOO_SMALL;
        }
    } else if h.how == MN_RH_SCRATCH {
        if state.len.saturating_sub(state.pos) < 16 {
            return MN_STATUS_INVALID_PARAMETER;
        }
        // SAFETY: `state.pos + 16 <= state.len`.
        let v =
            unsafe { ptr::read_unaligned(state.rec.add(state.pos as usize).cast::<[u64; 2]>()) };
        state.pos += 16;
        // SAFETY: `k` is valid.
        scratch = unsafe { scratch_of(k, v[0], v[1], h.len as u64) };
        if scratch.is_null() {
            return MN_STATUS_INVALID_PARAMETER;
        }
        src = scratch;
    } else {
        return MN_STATUS_INVALID_PARAMETER;
    }

    let inline_ro =
        copy == 0 && kind == WMF_IN && !src.is_null() && h.len > 0 && ((src as usize) & 7) == 0;
    let mut dst = if !scratch.is_null() && copy == 0 {
        scratch
    } else if inline_ro {
        src.cast_mut()
    } else {
        // SAFETY: `state.arena` is valid.
        unsafe { (*state.arena.cast::<Arena>()).alloc(if h.len != 0 { h.len as usize } else { 1 }) }
    };
    if dst.is_null() {
        return MN_STATUS_UNSUCCESSFUL;
    }
    if dst != scratch && !inline_ro {
        if !src.is_null() && kind != WMF_OUT {
            // SAFETY: `src` has `h.len` readable bytes and `dst` has `h.len` writable bytes.
            unsafe { ptr::copy_nonoverlapping(src, dst, h.len as usize) };
        } else {
            // SAFETY: `dst` has `h.len` writable bytes.
            unsafe { ptr::write_bytes(dst, 0, h.len as usize) };
        }
    }
    if kind == WMF_STR_IN {
        // SAFETY: `h.len > 0` checked above for strings.
        if unsafe { *dst.add((h.len as usize) - 1) } != 0 {
            return MN_STATUS_INVALID_PARAMETER;
        }
    }
    if kind == WMF_WSTR_IN {
        if !(h.len as usize).is_multiple_of(MN_WM_GUEST_WCHAR) {
            return MN_STATUS_INVALID_PARAMETER;
        }
        let units = (h.len as usize) / MN_WM_GUEST_WCHAR;
        let mut last = 0u32;
        // SAFETY: `h.len >= MN_WM_GUEST_WCHAR`.
        unsafe {
            ptr::copy_nonoverlapping(
                dst.add((h.len as usize) - MN_WM_GUEST_WCHAR),
                (&raw mut last).cast::<u8>(),
                MN_WM_GUEST_WCHAR,
            );
        }
        if last != 0 {
            return MN_STATUS_INVALID_PARAMETER;
        }
        // SAFETY: `state.arena` is valid.
        let w =
            unsafe { (*state.arena.cast::<Arena>()).alloc(units * size_of::<u32>()) }.cast::<u32>();
        if w.is_null() {
            return MN_STATUS_UNSUCCESSFUL;
        }
        let mut n = 0usize;
        let mut i = 0usize;
        while i < units {
            let mut c = 0u32;
            // SAFETY: `i * MN_WM_GUEST_WCHAR + MN_WM_GUEST_WCHAR <= h.len`.
            unsafe {
                ptr::copy_nonoverlapping(
                    dst.add(i * MN_WM_GUEST_WCHAR),
                    (&raw mut c).cast::<u8>(),
                    MN_WM_GUEST_WCHAR,
                );
            }
            if MN_WM_GUEST_WCHAR == 2 && (0xd800..0xdc00).contains(&c) && i + 1 < units {
                let mut d = 0u16;
                // SAFETY: `i + 1 < units`.
                unsafe {
                    ptr::copy_nonoverlapping(dst.add((i + 1) * 2), (&raw mut d).cast::<u8>(), 2);
                }
                if (0xdc00..0xe000).contains(&d) {
                    c = 0x10000 + (((c - 0xd800) << 10) | ((d as u32) - 0xdc00));
                    i += 1;
                }
            }
            // SAFETY: `n <= i < units`.
            unsafe { *w.add(n) = c };
            n += 1;
            i += 1;
        }
        dst = w.cast::<u8>();
    }
    if kind == WMF_OUT || kind == WMF_INOUT {
        if state.nregions as usize == MN_WM_MAX_REGIONS {
            return MN_STATUS_INVALID_PARAMETER;
        }
        state.regions[state.nregions as usize] = MnWmHregion {
            host: dst,
            guest: src,
            scratch,
            len: h.len,
            kind,
            how: h.how as u8,
            f,
        };
        state.nregions += 1;
        state.out_bytes += (size_of::<MnWmRhdr>() as u32)
            + if h.how == MN_RH_INLINE {
                pad8(h.len as u64) as u32
            } else {
                0
            };
    }
    // SAFETY: `host` and `len_out` are writable.
    unsafe {
        *host = dst;
        *len_out = h.len;
    }
    0
}

/// Reads the record's next region into host memory (`take_data`).
///
/// # Safety
/// `k`, `host`, and `len` must be valid pointers.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_take(
    k: *mut MnWmState,
    kind: u8,
    want: u64,
    copy: c_int,
    host: *mut *mut u8,
    len: *mut u32,
) -> NtStatus {
    if k.is_null() || host.is_null() || len.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees pointers are valid.
    unsafe { take_data(k, ptr::null(), kind, want, copy, host, len) }
}

/// Binds a host object to guest handle `h`, releasing `obj` if binding fails.
///
/// # Safety
/// `k` must point to a valid `MnWmState`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_bind_out(
    k: *mut MnWmState,
    h: MnHandle,
    kind: MnHkind,
    mut obj: *mut c_void,
    own: MnOwn,
) -> MnHandle {
    if obj.is_null() || k.is_null() {
        return 0;
    }
    if own == MN_OWN_AUTORELEASED || own == MN_OWN_BORROWED {
        // SAFETY: Slot 0 (`NSObject_retain`) takes `&obj`.
        unsafe { mn_wm_invoke(0, (&raw mut obj).cast::<c_void>()) };
    }
    // SAFETY: `(*k).c` and `(*(*k).c).ht` are valid.
    if unsafe { mn_ht_bind((*(*k).c).ht, (*k).ring, h, kind, obj, own) } == 0 {
        return h;
    }
    // SAFETY: Bind failed; release `obj`.
    unsafe { mn_wm_release_object(kind, obj) };
    0
}

unsafe fn take_blob(k: *mut MnWmState, want: u64, x: *mut *mut MnWmHold) -> NtStatus {
    // SAFETY: `x` is writable and `k` is valid.
    let state = unsafe {
        *x = ptr::null_mut();
        &mut *k
    };
    if state.len.saturating_sub(state.pos) < size_of::<MnWmRhdr>() as u32 {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `state.pos + size_of::<MnWmRhdr>() <= state.len`.
    let h = unsafe { ptr::read_unaligned(state.rec.add(state.pos as usize).cast::<MnWmRhdr>()) };
    state.pos += size_of::<MnWmRhdr>() as u32;
    if h.how == MN_RH_NONE {
        return 0;
    }
    if h.how != MN_RH_BLOB
        || state.len.saturating_sub(state.pos) < 24
        || state.nholds as usize == MN_WM_MAX_HOLDS
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `state.pos + 24 <= state.len`.
    let v = unsafe { ptr::read_unaligned(state.rec.add(state.pos as usize).cast::<[u64; 3]>()) };
    state.pos += 24;
    let d = &mut state.holds[state.nholds as usize];
    state.nholds += 1;
    *d = MnWmHold {
        hold: ptr::null_mut(),
        ptr: ptr::null_mut(),
        blob: v[0],
        offset: v[1],
        len: h.len as u64,
        region: v[2],
        taken: 0,
    };
    // SAFETY: `x` is writable.
    unsafe { *x = d };
    if want != u64::MAX && (h.len as u64) != want {
        return MN_STATUS_INVALID_PARAMETER;
    }
    if h.len == 0 {
        return 0;
    }
    if (v[1] % MN_PAGE as u64) != 0 {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let page = MN_PAGE as u64;
    let Some(span) = (h.len as u64)
        .checked_add(page - 1)
        .map(|val| (val / page) * page)
    else {
        return MN_STATUS_INVALID_PARAMETER;
    };
    // SAFETY: `state.c` is valid.
    d.ptr = unsafe { mn_executor_blob_hold((*state.c).ctx_id, v[0], v[1], span, &raw mut d.hold) }
        .cast::<u8>();
    if !d.ptr.is_null() {
        0
    } else {
        MN_STATUS_INVALID_PARAMETER
    }
}

unsafe fn bad_field(k: &MnWmState, f: &MnWmField, h: MnHandle) {
    // SAFETY: `k.c` and `k.call` are valid.
    let ctx = unsafe { &*k.c };
    if ctx.refused_said.fetch_add(1, Ordering::SeqCst) >= 32 {
        return;
    }
    // SAFETY: `k.call` is valid; `call.name` is null or a static C string.
    let name = unsafe {
        let cname = (*k.call).name;
        if cname.is_null() {
            "?".to_owned()
        } else {
            CStr::from_ptr(cname).to_string_lossy().into_owned()
        }
    };
    eprintln!(
        "mn-wm: context {} slot {} ({name}) field at {}: handle {h:#x} is not bound (released, never bound, or another kind)",
        ctx.ctx_id, k.slot, f.offset
    );
}

unsafe fn unpack_fields(
    k: *mut MnWmState,
    fields: *const MnWmField,
    n: usize,
    base: *mut u8,
    depth: i32,
) -> NtStatus {
    if depth > MAX_DEPTH {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `k` and `(*k).call` are valid.
    let t = unsafe { (*(*k).call).tables };
    for i in 0..n {
        // SAFETY: `i < n` within `fields`.
        let f = unsafe { &*fields.add(i) };
        if f.kind == WMF_UNION {
            // SAFETY: `t` and `base` are valid for `f`.
            let v = unsafe { variant_of(t, f, base) };
            if !v.is_null() {
                // SAFETY: `v` points to a valid `MnWmNested`; `base + f.offset` is within struct.
                let s = unsafe {
                    unpack_fields(
                        k,
                        (*v).fields,
                        (*v).nfields as usize,
                        base.add(f.offset as usize),
                        depth + 1,
                    )
                };
                if s != 0 {
                    return s;
                }
            }
            continue;
        }
        if f.kind == WMF_HANDLE_IN {
            // SAFETY: `f.offset + 8` lies within `base`.
            let h = unsafe { ptr::read_unaligned(base.add(f.offset as usize).cast::<MnHandle>()) };
            if h == 0 {
                continue;
            }
            let mut ok: c_int = 0;
            // SAFETY: `(*k).c` and `ht` are valid.
            let obj = unsafe { mn_ht_get((*(*k).c).ht, h, MnHkind(f.hkind as u32), &raw mut ok) };
            // SAFETY: `k` is valid.
            unsafe {
                if ok == 0 && (*k).status == 0 {
                    (*k).status = MN_STATUS_INVALID_HANDLE;
                    bad_field(&*k, f, h);
                }
                ptr::write_unaligned(base.add(f.offset as usize).cast::<*mut c_void>(), obj);
            }
            continue;
        }
        if f.kind == WMF_BLOB_PTR {
            let mut x: *mut MnWmHold = ptr::null_mut();
            // SAFETY: `base` matches `f`.
            let s = unsafe { take_blob(k, region_len(base, f), &raw mut x) };
            if s != 0 {
                return s;
            }
            // SAFETY: `x` is null or points into `state.holds`.
            let p = if !x.is_null() {
                unsafe { (*x).ptr.cast::<c_void>() }
            } else {
                ptr::null_mut()
            };
            // SAFETY: `f.offset + 8` lies within `base`.
            unsafe { ptr::write_unaligned(base.add(f.offset as usize).cast::<*mut c_void>(), p) };
            continue;
        }
        if !is_ptr(f.kind) {
            continue;
        }
        let mut host: *mut u8 = ptr::null_mut();
        let mut len: u32 = 0;
        let want = if is_string(f.kind) {
            u64::MAX
        } else {
            // SAFETY: `base` matches `f`.
            unsafe { region_len(base, f) }
        };
        let copy = i32::from(f.nested != 0 || is_string(f.kind) || (f.flags & WMF_ARRAY) == 0);
        // SAFETY: `k` is valid.
        let s = unsafe { take_data(k, f, f.kind, want, copy, &raw mut host, &raw mut len) };
        if s != 0 {
            return s;
        }
        // SAFETY: `f.offset + 8` lies within `base`.
        unsafe { ptr::write_unaligned(base.add(f.offset as usize).cast::<*mut u8>(), host) };
        // SAFETY: `t` is null or valid.
        let nest = if !host.is_null() {
            unsafe { nested_of(t, f) }
        } else {
            ptr::null()
        };
        let elem = if (f.flags & WMF_ARRAY) != 0 {
            f.size as u64
        } else {
            len as u64
        };
        if !nest.is_null() && elem != 0 {
            let count = (len as u64) / elem;
            for e in 0..count {
                // SAFETY: `e * elem < len`, and `nest` describes each element.
                let s = unsafe {
                    unpack_fields(
                        k,
                        (*nest).fields,
                        (*nest).nfields as usize,
                        host.add((e * elem) as usize),
                        depth + 1,
                    )
                };
                if s != 0 {
                    return s;
                }
            }
        }
    }
    0
}

unsafe fn restore_fields(
    t: *const MnWmTables,
    nest: *const MnWmNested,
    dst: *mut u8,
    guest: *const u8,
    depth: i32,
) {
    if nest.is_null() || depth > MAX_DEPTH {
        return;
    }
    // SAFETY: `nest` is non-null and valid.
    let nfields = unsafe { (*nest).nfields as usize };
    // SAFETY: `nest` is valid.
    let fields = unsafe { (*nest).fields };
    for i in 0..nfields {
        // SAFETY: `i < nfields`.
        let g = unsafe { &*fields.add(i) };
        if g.kind == WMF_UNION {
            // SAFETY: `t` and `guest` are valid for `g`.
            unsafe {
                let v = variant_of(t, g, guest);
                restore_fields(
                    t,
                    v,
                    dst.add(g.offset as usize),
                    guest.add(g.offset as usize),
                    depth + 1,
                );
            }
        } else if g.kind == WMF_HANDLE_IN || is_ptr(g.kind) {
            // SAFETY: `g.offset + 8` lies in both `dst` and `guest`.
            unsafe {
                ptr::copy_nonoverlapping(
                    guest.add(g.offset as usize),
                    dst.add(g.offset as usize),
                    8,
                );
            }
        }
    }
}

unsafe fn restore(
    t: *const MnWmTables,
    dst: *mut u8,
    guest: *const u8,
    f: *const MnWmField,
    len: u32,
) {
    if guest.is_null() || f.is_null() {
        return;
    }
    // SAFETY: `t` and `f` are valid.
    let nest = unsafe { nested_of(t, &*f) };
    // SAFETY: `f` is non-null.
    let elem = unsafe {
        if ((*f).flags & WMF_ARRAY) != 0 {
            (*f).size
        } else {
            len
        }
    };
    if nest.is_null() || elem == 0 {
        return;
    }
    let count = len / elem;
    for e in 0..count {
        // SAFETY: `e * elem < len`.
        unsafe {
            restore_fields(
                t,
                nest,
                dst.add((e * elem) as usize),
                guest.add((e * elem) as usize),
                0,
            );
        }
    }
}

#[inline]
unsafe fn failed(c: *mut MnWmCtx, sync: bool, status: NtStatus) -> i32 {
    if !sync && !c.is_null() {
        // SAFETY: `c` is valid.
        unsafe { (*c).failures.fetch_add(1, Ordering::SeqCst) };
    }
    status as i32
}

unsafe fn bind_nil(c: *mut MnWmCtx, ring: *mut c_void, call: &MnWmCall, rec: *const u8) {
    for i in 0..(call.nfields as usize) {
        // SAFETY: `i < call.nfields`.
        let f = unsafe { &*call.fields.add(i) };
        if f.kind != WMF_HANDLE_OUT {
            continue;
        }
        // SAFETY: `f.offset + 8 <= params_size <= len`.
        let h = unsafe { ptr::read_unaligned(rec.add(f.offset as usize).cast::<MnHandle>()) };
        // SAFETY: `(*c).ht` is valid.
        unsafe {
            mn_ht_bind(
                (*c).ht,
                ring,
                h,
                MnHkind(f.hkind as u32),
                ptr::null_mut(),
                MnOwn(f.own as u32),
            );
        }
    }
}

unsafe fn take_prefix(k: *mut MnWmState) -> NtStatus {
    // SAFETY: `k` is valid.
    let state = unsafe { &mut *k };
    match state.slot {
        138 | 141 => unsafe { take_blob(k, u64::MAX, &raw mut state.prefix_hold) },
        36 | 37 | 38 | 45 | 108 => unsafe {
            take_data(
                k,
                ptr::null(),
                WMF_IN,
                u64::MAX,
                0,
                &raw mut state.data,
                &raw mut state.data_len,
            )
        },
        145 => unsafe {
            take_data(
                k,
                ptr::null(),
                WMF_OUT,
                u64::MAX,
                0,
                &raw mut state.data,
                &raw mut state.data_len,
            )
        },
        _ => 0,
    }
}

struct RecIn {
    ptr: *const u8,
    len: u32,
}

struct ReplyOut {
    buf: *mut u8,
    cap: u32,
    len: *mut u32,
}

unsafe fn host_call(
    c: *mut MnWmCtx,
    ring: *mut c_void,
    slot: u32,
    call: &MnWmCall,
    invoke: Option<TableInvokeFn>,
    rec_in: RecIn,
    out: ReplyOut,
) -> i32 {
    let rec = rec_in.ptr;
    let len = rec_in.len;
    let sync = !out.buf.is_null();
    let psz = pad8(call.params_size as u64) as u32;
    // SAFETY: `ring` is valid.
    let a = unsafe { arena_of(ring) };
    let (k_raw, p) = if !a.is_null() {
        // SAFETY: `a` is exclusively owned by this ring call.
        unsafe {
            (*a).reset();
            let k = (*a).alloc(size_of::<MnWmState>()).cast::<MnWmState>();
            let p = if !k.is_null() {
                (*a).alloc(psz as usize)
            } else {
                ptr::null_mut()
            };
            (k, p)
        }
    } else {
        (ptr::null_mut(), ptr::null_mut())
    };
    if p.is_null() {
        if !sync {
            // SAFETY: `rec` has at least `psz` bytes.
            unsafe { bind_nil(c, ring, call, rec) };
        }
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, MN_STATUS_UNSUCCESSFUL) };
    }

    // Round 1+2 optimization: initialize scalar fields without zeroing the full 2896-byte MnWmState.
    // SAFETY: `k_raw` points to `size_of::<MnWmState>()` writable bytes in `a`.
    unsafe {
        ptr::write(&raw mut (*k_raw).c, c);
        ptr::write(&raw mut (*k_raw).ring, ring);
        ptr::write(&raw mut (*k_raw).slot, slot);
        ptr::write(&raw mut (*k_raw).call, call);
        ptr::write(&raw mut (*k_raw).sync, c_int::from(sync));
        ptr::write(&raw mut (*k_raw).rec, rec);
        ptr::write(&raw mut (*k_raw).len, len);
        ptr::write(&raw mut (*k_raw).pos, psz);
        ptr::write(&raw mut (*k_raw).p, p);
        ptr::write(&raw mut (*k_raw).status, 0);
        ptr::write(&raw mut (*k_raw).nholds, 0);
        ptr::write(&raw mut (*k_raw).prefix_hold, ptr::null_mut());
        ptr::write(&raw mut (*k_raw).data, ptr::null_mut());
        ptr::write(&raw mut (*k_raw).data_len, 0);
        ptr::write(&raw mut (*k_raw).nregions, 0);
        ptr::write(&raw mut (*k_raw).out_bytes, 0);
        ptr::write(&raw mut (*k_raw).arena, a.cast::<c_void>());
        ptr::copy_nonoverlapping(rec, p, call.params_size as usize);
    }
    let state = unsafe { &mut *k_raw };

    let mut outs = [0 as MnHandle; MN_WM_MAX_OUTS];
    let mut nouts = 0usize;
    for i in 0..(call.nfields as usize) {
        if nouts >= MN_WM_MAX_OUTS {
            break;
        }
        // SAFETY: `i < call.nfields`.
        let f = unsafe { &*call.fields.add(i) };
        if f.kind == WMF_HANDLE_OUT {
            state.out_kind[nouts] = f.hkind;
            // SAFETY: `f.offset + 8 <= params_size <= psz`.
            unsafe {
                outs[nouts] = ptr::read_unaligned(p.add(f.offset as usize).cast::<MnHandle>());
                ptr::write_bytes(p.add(f.offset as usize), 0, size_of::<MnHandle>());
            }
            nouts += 1;
        }
    }

    // SAFETY: `k_raw` is initialized.
    let mut s = unsafe { take_prefix(k_raw) };
    if s == 0 {
        // SAFETY: `k_raw` and `call.fields` are valid.
        s = unsafe { unpack_fields(k_raw, call.fields, call.nfields as usize, p, 0) };
    }
    if s == 0 {
        s = state.status;
    }
    if s == 0 && sync && psz + state.out_bytes > out.cap {
        s = MN_STATUS_BUFFER_TOO_SMALL;
    }
    if s == 0 {
        if let Some(inv) = invoke {
            // SAFETY: `inv` is a valid table invoke callback for `p`.
            s = unsafe { inv(p.cast::<c_void>()) };
        } else if call.special == MN_SP_NONE {
            let mut do_invoke = true;
            if slot == 33 {
                // SAFETY: `rec` starts with `MnHandle`.
                let eh = unsafe { ptr::read_unaligned(rec.cast::<MnHandle>()) };
                // SAFETY: `(*c).ht` is valid.
                do_invoke = unsafe { mn_ht_try_close_encoder((*c).ht, eh) } != 0;
            }
            if do_invoke {
                // SAFETY: `p` holds translated params for `slot`.
                s = unsafe { mn_wm_invoke(slot, p.cast::<c_void>()) };
            }
        } else {
            // SAFETY: `k_raw` is valid for `mn_wm_special`.
            s = unsafe { mn_wm_special(k_raw) };
        }
    }

    for hold in state.holds.iter_mut().take(state.nholds as usize) {
        if hold.taken == 0 {
            // SAFETY: Unused blob hold is returned to the guest via `mn_wm_drop_hold`.
            unsafe { mn_wm_drop_hold(c, hold) };
        }
    }
    if s != 0 {
        if !sync {
            // SAFETY: `rec` is valid.
            unsafe { bind_nil(c, ring, call, rec) };
        }
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, s) };
    }

    let mut lost = false;
    let mut out_idx = 0usize;
    for i in 0..(call.nfields as usize) {
        // SAFETY: `i < call.nfields`.
        let f = unsafe { &*call.fields.add(i) };
        if f.kind != WMF_HANDLE_OUT {
            continue;
        }
        let h = outs[out_idx];
        let kind = MnHkind(state.out_kind[out_idx] as u32);
        out_idx += 1;
        // SAFETY: `f.offset + 8 <= params_size`.
        let mut obj =
            unsafe { ptr::read_unaligned(p.add(f.offset as usize).cast::<*mut c_void>()) };
        if obj.is_null() && sync {
            // SAFETY: `f.offset + 8 <= params_size`.
            unsafe { ptr::write_bytes(p.add(f.offset as usize), 0, size_of::<MnHandle>()) };
            continue;
        }
        if !obj.is_null()
            && (f.own == MN_OWN_AUTORELEASED.0 as u8 || f.own == MN_OWN_BORROWED.0 as u8)
        {
            // SAFETY: Slot 0 (`NSObject_retain`) takes `&obj`.
            unsafe { mn_wm_invoke(0, (&raw mut obj).cast::<c_void>()) };
        }
        // SAFETY: `(*c).ht` is valid.
        let bind_err = unsafe {
            if !obj.is_null() && matches!(slot, 30 | 31 | 32 | 129 | 147) {
                mn_ht_bind_encoder((*c).ht, h, kind.0 as u8, obj, ring, 1)
            } else {
                mn_ht_bind((*c).ht, ring, h, kind, obj, MnOwn(f.own as u32))
            }
        };
        if bind_err != 0 {
            if !obj.is_null() {
                // SAFETY: Release object that failed to bind.
                unsafe { mn_wm_release_object(kind, obj) };
            }
            if sync {
                // SAFETY: `f.offset + 8 <= params_size`.
                unsafe { ptr::write_bytes(p.add(f.offset as usize), 0, size_of::<MnHandle>()) };
            }
            lost = true;
            continue;
        }
        if kind == MN_HK_POOL {
            // SAFETY: `(*c).ht` is valid.
            unsafe { mn_ht_pool_push((*c).ht, ring, h) };
        }
        if obj.is_null() {
            lost = true;
        }
        // SAFETY: `f.offset + 8 <= params_size`.
        unsafe { ptr::write_unaligned(p.add(f.offset as usize).cast::<MnHandle>(), h) };
    }
    if lost {
        s = if sync {
            MN_STATUS_INVALID_HANDLE
        } else {
            MN_STATUS_UNSUCCESSFUL
        };
    }
    if !sync {
        return if s != 0 {
            // SAFETY: `c` is valid.
            unsafe { failed(c, false, s) }
        } else {
            0
        };
    }

    // Write synchronous reply: params with guest pointers/handles restored, then written regions.
    // SAFETY: `out.buf` has `out.cap >= psz + state.out_bytes` bytes.
    unsafe {
        ptr::copy_nonoverlapping(p, out.buf, call.params_size as usize);
        if (psz as usize) > (call.params_size as usize) {
            ptr::write_bytes(
                out.buf.add(call.params_size as usize),
                0,
                (psz as usize) - (call.params_size as usize),
            );
        }
    }
    for i in 0..(call.nfields as usize) {
        // SAFETY: `i < call.nfields`.
        let f = unsafe { &*call.fields.add(i) };
        if f.kind == WMF_HANDLE_IN || is_ptr(f.kind) {
            // SAFETY: `f.offset + 8 <= params_size`.
            unsafe {
                ptr::copy_nonoverlapping(
                    rec.add(f.offset as usize),
                    out.buf.add(f.offset as usize),
                    8,
                );
            }
        }
    }
    let mut pos = psz;
    for g in state.regions.iter().take(state.nregions as usize) {
        // SAFETY: `call.tables` and `g` are valid.
        unsafe { restore(call.tables, g.host, g.guest, g.f, g.len) };
        let hdr = MnWmRhdr {
            len: g.len,
            how: g.how as u32,
        };
        // SAFETY: `pos + size_of::<MnWmRhdr>() <= out.cap`.
        unsafe { ptr::write_unaligned(out.buf.add(pos as usize).cast::<MnWmRhdr>(), hdr) };
        pos += size_of::<MnWmRhdr>() as u32;
        if g.how == MN_RH_INLINE as u8 {
            let padded = pad8(g.len as u64) as u32;
            // SAFETY: `pos + padded <= out.cap`, `g.host` has `g.len` readable bytes.
            unsafe {
                if g.len != 0 {
                    ptr::copy_nonoverlapping(g.host, out.buf.add(pos as usize), g.len as usize);
                }
                if padded > g.len {
                    ptr::write_bytes(
                        out.buf.add((pos + g.len) as usize),
                        0,
                        (padded - g.len) as usize,
                    );
                }
            }
            pos += padded;
        } else if g.host != g.scratch && g.len != 0 {
            // SAFETY: `g.scratch` has `g.len` writable bytes.
            unsafe { ptr::copy_nonoverlapping(g.host, g.scratch, g.len as usize) };
        }
    }
    // SAFETY: Caller passes writable `out.len`.
    unsafe { *out.len = pos };
    s as i32
}

unsafe fn wm_call(
    c: *mut MnWmCtx,
    ring: *mut c_void,
    slot: u32,
    rec: *const u8,
    len: u32,
    out: ReplyOut,
) -> i32 {
    let sync = !out.buf.is_null();
    // SAFETY: Caller passes writable `out.len`.
    unsafe { *out.len = 0 };
    if slot == MN_WM_STATS {
        if !sync || out.cap < size_of::<MnWmStats>() as u32 {
            return MN_EINVAL;
        }
        // SAFETY: `c` and `(*c).ht` are valid.
        unsafe {
            mn_ht_sweep((*c).ht, ring);
            let st = MnWmStats {
                live: mn_ht_live((*c).ht) as u64,
                deferred: mn_ht_deferred((*c).ht) as u64,
                failures: (*c).failures.load(Ordering::SeqCst),
            };
            ptr::write_unaligned(out.buf.cast::<MnWmStats>(), st);
            *out.len = size_of::<MnWmStats>() as u32;
        }
        return 0;
    }
    if slot == MN_WM_NOTIFY_ATTACH {
        if len < size_of::<MnWmNotifyAttach>() as u32 {
            return MN_EINVAL;
        }
        // SAFETY: `rec` has at least `size_of::<MnWmNotifyAttach>()` bytes.
        let a = unsafe { ptr::read_unaligned(rec.cast::<MnWmNotifyAttach>()) };
        // SAFETY: `c` is valid.
        return unsafe { mn_wm_notify_attach(c, a.blob_id, a.listener) } as i32;
    }
    if slot >= MN_WM_SLOTS as u32 {
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, MN_STATUS_INVALID_PARAMETER) };
    }
    let call = wm_call_desc(slot as usize);
    if call.mode == MN_WM_REFUSED || call.mode == MN_WM_LOCAL {
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, call.refuse_status) };
    }
    let psz = pad8(call.params_size as u64) as u32;
    if len < psz {
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, MN_STATUS_INVALID_PARAMETER) };
    }
    if call.special == MN_SP_RETAIN || call.special == MN_SP_RELEASE {
        // SAFETY: `len >= psz >= 8`.
        let h = unsafe { ptr::read_unaligned(rec.cast::<MnHandle>()) };
        // SAFETY: `(*c).ht` is valid.
        let r = unsafe {
            if call.special == MN_SP_RETAIN {
                mn_ht_retain((*c).ht, h)
            } else {
                mn_ht_release((*c).ht, ring, h)
            }
        };
        return if r != 0 {
            // SAFETY: `c` is valid.
            unsafe { failed(c, sync, MN_STATUS_INVALID_HANDLE) }
        } else {
            0
        };
    }
    if !ready(call.special) {
        if !sync {
            // SAFETY: `rec` is valid.
            unsafe { bind_nil(c, ring, call, rec) };
        }
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, MN_STATUS_NOT_IMPLEMENTED) };
    }
    // SAFETY: All record checks passed; execute `host_call`.
    unsafe { host_call(c, ring, slot, call, None, RecIn { ptr: rec, len }, out) }
}

std::thread_local! {
    static MN_WM_POOL_DEPTH: Cell<i32> = const { Cell::new(0) };
}

/// Returns `1` if the current thread is inside an executor batch autorelease pool, else `0`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_wm_in_batch_pool() -> c_int {
    c_int::from(MN_WM_POOL_DEPTH.with(|d| d.get()) > 0)
}

/// Pushes a batch autorelease pool for a ring drain, incrementing TLS depth.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_wm_batch_pool_push() -> *mut c_void {
    MN_WM_POOL_DEPTH.with(|d| d.set(d.get() + 1));
    mn_wm_autorelease_push()
}

/// Pops a batch autorelease pool pushed on this thread, decrementing TLS depth.
///
/// # Safety
/// `pool` must be the innermost autorelease pool token returned by `mn_wm_batch_pool_push`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_batch_pool_pop(pool: *mut c_void) {
    // SAFETY: Caller guarantees LIFO pool token on this thread.
    unsafe { mn_wm_autorelease_pop(pool) };
    MN_WM_POOL_DEPTH.with(|d| d.set(d.get() - 1));
}

/// Unpacks and executes a winemetal slot call on the host inside an autorelease pool (unless batched).
///
/// # Safety
/// `c`, `ring`, `rec`, `reply` (when non-null), and `reply_len` must be valid pointers.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_host_call(
    c: *mut MnWmCtx,
    ring: *mut c_void,
    slot: u32,
    rec: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    if c.is_null() || reply_len.is_null() {
        return MN_EINVAL;
    }
    let need_pool = MN_WM_POOL_DEPTH.with(|d| d.get()) == 0;
    let pool = if need_pool {
        mn_wm_autorelease_push()
    } else {
        ptr::null_mut()
    };
    // SAFETY: Caller guarantees pointers and lengths are valid.
    let r = unsafe {
        wm_call(
            c,
            ring,
            slot,
            rec.cast::<u8>(),
            len,
            ReplyOut {
                buf: reply.cast::<u8>(),
                cap,
                len: reply_len,
            },
        )
    };
    if need_pool {
        // SAFETY: `pool` was just pushed on this thread.
        unsafe { mn_wm_autorelease_pop(pool) };
    }
    r
}

/// Unpacks and executes a custom call descriptor (`vm/d3d`) via `invoke` inside an autorelease pool.
///
/// # Safety
/// `c`, `ring`, `call`, `rec`, `reply` (when non-null), and `reply_len` must be valid pointers.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_host_call_table(
    c: *mut MnWmCtx,
    ring: *mut c_void,
    call: *const MnWmCall,
    invoke: Option<TableInvokeFn>,
    rec: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32 {
    if c.is_null() || call.is_null() || reply_len.is_null() {
        return MN_EINVAL;
    }
    let sync = !reply.is_null();
    // SAFETY: `reply_len` is valid and `call` is valid.
    let call_ref = unsafe {
        *reply_len = 0;
        &*call
    };
    if call_ref.mode == MN_WM_REFUSED || call_ref.mode == MN_WM_LOCAL {
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, call_ref.refuse_status) };
    }
    if len < pad8(call_ref.params_size as u64) as u32 {
        // SAFETY: `c` is valid.
        return unsafe { failed(c, sync, MN_STATUS_INVALID_PARAMETER) };
    }
    let need_pool = MN_WM_POOL_DEPTH.with(|d| d.get()) == 0;
    let pool = if need_pool {
        mn_wm_autorelease_push()
    } else {
        ptr::null_mut()
    };
    // SAFETY: Caller guarantees pointers and lengths are valid.
    let r = unsafe {
        host_call(
            c,
            ring,
            NO_SLOT,
            call_ref,
            invoke,
            RecIn {
                ptr: rec.cast::<u8>(),
                len,
            },
            ReplyOut {
                buf: reply.cast::<u8>(),
                cap,
                len: reply_len,
            },
        )
    };
    if need_pool {
        // SAFETY: `pool` was just pushed on this thread.
        unsafe { mn_wm_autorelease_pop(pool) };
    }
    r
}

#[cfg(test)]
mod tests {
    use super::super::htable::{mn_ht_free, mn_ht_new};
    use super::super::types::{MnHtRings, MN_WM_SYNC};
    use super::*;
    use crate::ring::MnMark;
    use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64};

    #[test]
    fn arena_alignment_reset_and_batch_pool_depth() {
        let mut ring_state = [0u64; 8];
        // SAFETY: `ring_state` has 8 words.
        let a = unsafe { arena_of(ring_state.as_mut_ptr().cast()) };
        assert!(!a.is_null());
        // SAFETY: `a` is valid.
        unsafe {
            let a_ref = &mut *a;
            let p1 = a_ref.alloc(7);
            let p2 = a_ref.alloc(19);
            assert_eq!((p1 as usize) & 15, 0);
            assert_eq!((p2 as usize) & 15, 0);
            assert_ne!(p1, p2);
            // Force a second chunk (> 1 MiB) then verify reset keeps only oldest chunk.
            let big = a_ref.alloc(CHUNK_BYTES + 128);
            assert!(!big.is_null());
            assert_eq!(a_ref.chunks.len(), 2);
            a_ref.reset();
            assert_eq!(a_ref.chunks.len(), 1);
            assert_eq!(a_ref.chunks[0].used, 0);
            mn_wm_ring_end(ring_state.as_mut_ptr().cast());
            assert_eq!(ring_state[1], 0);
        }

        assert_eq!(mn_wm_in_batch_pool(), 0);
        let p = mn_wm_batch_pool_push();
        assert_eq!(mn_wm_in_batch_pool(), 1);
        // SAFETY: `p` was pushed on this thread.
        unsafe { mn_wm_batch_pool_pop(p) };
        assert_eq!(mn_wm_in_batch_pool(), 0);
    }

    #[test]
    fn table_call_inline_ro_and_reply_roundtrip() {
        #[repr(C)]
        struct TestParams {
            self_h: u64,
            data_ptr: *const u8,
            len: u32,
            out_val: u32,
        }

        static SEEN_PTR: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
        static SUM: AtomicU32 = AtomicU32::new(0);

        unsafe extern "C" fn test_invoke(raw: *mut c_void) -> NtStatus {
            // SAFETY: `raw` points to `TestParams`.
            let p = unsafe { &mut *(raw.cast::<TestParams>()) };
            SEEN_PTR.store(p.data_ptr.cast_mut(), Ordering::SeqCst);
            let mut s = 0u32;
            for i in 0..(p.len as usize) {
                // SAFETY: `p.data_ptr` has `p.len` readable bytes.
                s += unsafe { *p.data_ptr.add(i) } as u32;
            }
            SUM.store(s, Ordering::SeqCst);
            p.out_val = s + 10;
            0
        }

        let _guard = super::super::tests::test_lock();

        unsafe extern "C" fn no_snap(
            _c: *mut c_void,
            _e: *mut c_void,
            _m: *mut MnMark,
            _cap: usize,
        ) -> usize {
            0
        }
        unsafe extern "C" fn all_pass(_c: *mut c_void, _m: *const MnMark, _n: usize) -> c_int {
            1
        }
        let rings = MnHtRings {
            ctx: ptr::null_mut(),
            snapshot: Some(no_snap),
            passed: Some(all_pass),
        };
        // SAFETY: `rings` is valid.
        let ht = unsafe { mn_ht_new(&raw const rings, None) };
        let mut ring_state = [0u64; 8];
        let mut ctx = MnWmCtx {
            ctx_id: 1,
            ht,
            failures: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            notify: AtomicPtr::new(ptr::null_mut()),
            d3d_removed: AtomicU32::new(0),
            refused_said: AtomicU32::new(0),
            nil_present_logs: AtomicU32::new(0),
        };

        let fields = [MnWmField {
            offset: 8,
            kind: WMF_IN,
            hkind: 0,
            own: 0,
            flags: WMF_ARRAY,
            size: 1,
            count_offset: 16,
            count_width: 4,
            nested: 0,
        }];
        let call = MnWmCall {
            name: c"TestInlineRO".as_ptr(),
            params_size: size_of::<TestParams>() as u32,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: fields.as_ptr(),
            tables: ptr::null(),
        };

        // Build aligned record buffer: params (24) + MnWmRhdr (8) + 8 bytes inline payload.
        #[repr(C, align(16))]
        struct AlignedBuf([u8; 64]);
        let mut rec = AlignedBuf([0u8; 64]);
        let guest_ptr = 0x1122_3344_5566_7788u64;
        rec.0[0..8].copy_from_slice(&1u64.to_le_bytes());
        rec.0[8..16].copy_from_slice(&guest_ptr.to_le_bytes());
        rec.0[16..20].copy_from_slice(&4u32.to_le_bytes());
        rec.0[24..28].copy_from_slice(&4u32.to_le_bytes()); // rhdr.len = 4
        rec.0[28..32].copy_from_slice(&MN_RH_INLINE.to_le_bytes()); // rhdr.how = MN_RH_INLINE
        rec.0[32..36].copy_from_slice(&[1, 2, 3, 4]);

        let mut reply = [0u8; 64];
        let mut reply_len = 0u32;
        SEEN_PTR.store(ptr::null_mut(), Ordering::SeqCst);
        SUM.store(0, Ordering::SeqCst);

        // SAFETY: All pointers and record lengths are valid.
        let rc = unsafe {
            mn_wm_host_call_table(
                &raw mut ctx,
                ring_state.as_mut_ptr().cast(),
                &raw const call,
                Some(test_invoke),
                rec.0.as_ptr().cast(),
                40,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(SUM.load(Ordering::SeqCst), 10);
        // Zero-copy inline_ro: `p.data_ptr` pointed directly into `rec.0[32..]`.
        assert_eq!(SEEN_PTR.load(Ordering::SeqCst), unsafe {
            rec.0.as_ptr().add(32).cast_mut()
        });
        assert_eq!(reply_len, 24);
        // Guest pointer is restored in reply, and out_val = 20 is written back.
        assert_eq!(
            u64::from_le_bytes(reply[8..16].try_into().unwrap()),
            guest_ptr
        );
        assert_eq!(u32::from_le_bytes(reply[20..24].try_into().unwrap()), 20);

        // SAFETY: Cleanup.
        unsafe {
            mn_wm_ring_end(ring_state.as_mut_ptr().cast());
            mn_ht_free(ht);
        }
    }
}
