//! Descriptor heap span tracking, CAS async vs handoff routing, and UAV clear flag scoping.

use core::cell::Cell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::registry::MnObj;
use super::{cb_d3d_call, MnProxy, MN_D3D_ARG_HANDOFF, MN_D3D_ARG_SYNC};

pub const MAX_SPANS: usize = 4096;
pub const MULTI_THREAD_TID: u16 = 0xFFFF;
const STATE_TID_MASK: u64 = 0xFFFF;
const STATE_INFLIGHT_SHIFT: u32 = 16;
const STATE_INFLIGHT_MASK: u64 = 0xFFFF;
const STATE_EPOCH_SHIFT: u32 = 32;
pub const D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV: u32 = 0;
pub const D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER: u32 = 1;
pub const D3D12_DESCRIPTOR_HEAP_TYPE_RTV: u32 = 2;
pub const D3D12_DESCRIPTOR_HEAP_TYPE_DSV: u32 = 3;
pub const D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE: u32 = 1;
const INLINE_SPANS: usize = 16;

#[repr(C, align(8))]
#[derive(Clone, Copy, Default)]
struct Align8Bytes([u8; 8]);

#[repr(C)]
struct MnD3dPCopyDescriptors {
    self_: u64,
    ret: u64,
    dst_descriptor_range_count: u32,
    dst_descriptor_range_offsets: u64,
    dst_descriptor_range_sizes: u64,
    src_descriptor_range_count: u32,
    src_descriptor_range_offsets: u64,
    src_descriptor_range_sizes: u64,
    descriptor_heap_type: u32,
}

#[repr(C)]
struct MnD3dPCopyDescriptorsSimple {
    self_: u64,
    ret: u64,
    descriptor_count: u32,
    dst_descriptor_range_offset: Align8Bytes,
    src_descriptor_range_offset: Align8Bytes,
    descriptor_heap_type: u32,
}

const _: () = {
    assert!(size_of::<MnD3dPCopyDescriptors>() == 72);
    assert!(offset_of!(MnD3dPCopyDescriptors, dst_descriptor_range_offsets) == 24);
    assert!(offset_of!(MnD3dPCopyDescriptors, src_descriptor_range_offsets) == 48);
    assert!(offset_of!(MnD3dPCopyDescriptors, descriptor_heap_type) == 64);

    assert!(size_of::<MnD3dPCopyDescriptorsSimple>() == 48);
    assert!(offset_of!(MnD3dPCopyDescriptorsSimple, dst_descriptor_range_offset) == 24);
    assert!(offset_of!(MnD3dPCopyDescriptorsSimple, src_descriptor_range_offset) == 32);
    assert!(offset_of!(MnD3dPCopyDescriptorsSimple, descriptor_heap_type) == 40);
};

/// Descriptor heap span metadata (`heap_span` in `proxy.cpp`).
///
/// `writer_state` and `reader_state` pack `(epoch << 32) | (inflight << 16) | tid`
/// with zero bit overlaps:
/// - bits `0..16`: `tid` (`0` = clean, `1..=0xFFFE` = thread ID, `0xFFFF` = `MULTI_THREAD_TID`)
/// - bits `16..32`: `inflight` count (`0..=0xFFFF`)
/// - bits `32..64`: monotonic `EPOCH_SEQ` at pre-/post-stamp
pub struct HeapSpan {
    pub start: AtomicU64,
    pub end: AtomicU64,
    pub visible: AtomicBool,
    pub writer_state: AtomicU64,
    pub reader_state: AtomicU64,
}

impl HeapSpan {
    const fn new() -> Self {
        Self {
            start: AtomicU64::new(0),
            end: AtomicU64::new(0),
            visible: AtomicBool::new(false),
            writer_state: AtomicU64::new(0),
            reader_state: AtomicU64::new(0),
        }
    }
}

/// Snapshot of a CPU descriptor heap span prior to a handoff call (`span_snap` in `proxy.cpp`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MnSpanSnap {
    pub span: *const c_void,
    pub dirty: u64,
    pub inflight: u32,
    pub prev_extra_flags: u32,
}

static SPANS: [HeapSpan; MAX_SPANS] = [const { HeapSpan::new() }; MAX_SPANS];
static NSPANS: AtomicU32 = AtomicU32::new(0);
static SPAN_GEN: AtomicUsize = AtomicUsize::new(1);
static SPANS_FREE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static INCS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static EPOCH_SEQ: AtomicU64 = AtomicU64::new(1);
static DRAINED_EPOCH: AtomicU64 = AtomicU64::new(0);

// G7 audit (2026-12-23, plan §4.4): every `SeqCst` here is load-bearing — leave it.
//  1. `HeapSpan::writer_state` vs `reader_state` (claim-then-load in `try_claim_cpu_writer`
//     / `try_claim_rw_spans` / `try_claim_cpu_reader`) is a classic Store-Buffering/Dekker
//     pair across two distinct atomics: downgrading to `AcqRel`+`Acquire` lets both sides
//     observe the other's pre-claim value and run concurrently, violating host
//     descriptor read-after-write order. `SeqCst` is mandatory there.
//  2. `EPOCH_SEQ` (bumped by `begin_global_drain` before the host's `MN_REC_SUBMIT`
//     `drain_others` reads every ring's `hdr.head`) vs the per-thread post-stamps
//     (`stamp_state`/`rollback_stamp`): a writer whose queued record was missed by the
//     drain must stamp `>= ep + 1` so later callers still force a handoff — the
//     Store-Load ordering against `hdr.head` publication is what `SeqCst` guarantees.
//  3. Codegen: no hot path here stores `SeqCst` — every op is a `load` (plain `MOV`,
//     identical to `Acquire`/`Relaxed`), `fetch_add` (`LOCK XADD`, identical to `AcqRel`),
//     or `compare_exchange_weak` (`LOCK CMPXCHG`, identical to `AcqRel`) on x86-64/i686,
//     so downgrading any ordering would save 0 instructions and 0 ns while weakening
//     (1)/(2) — and risking regressions on any future ARM64EC target.

thread_local! {
    static EXTRA_RECORD_FLAGS: Cell<u32> = const { Cell::new(0) };
}

#[inline]
pub(crate) fn extra_record_flags() -> u32 {
    EXTRA_RECORD_FLAGS.with(Cell::get)
}

#[inline]
pub(crate) fn begin_global_drain() -> u64 {
    EPOCH_SEQ.fetch_add(1, Ordering::SeqCst)
}

#[inline]
pub(crate) fn end_global_drain(ep: u64) {
    let mut cur = DRAINED_EPOCH.load(Ordering::SeqCst);
    while cur < ep {
        match DRAINED_EPOCH.compare_exchange_weak(cur, ep, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

pub(crate) fn desc_thread_id() -> u16 {
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);
    thread_local! {
        static TID: u16 = {
            let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            u16::try_from(n)
                .ok()
                .filter(|&id| (1..=0xFFFE).contains(&id))
                .unwrap_or(0)
        };
    }
    TID.with(|&id| id)
}

fn fast_flags() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(
        || match std::env::var("MN_D3D_DESCRIPTORS").ok().as_deref() {
            Some("sync") => MN_D3D_ARG_SYNC,
            Some("submit") => MN_D3D_ARG_HANDOFF,
            _ => 0,
        },
    )
}

#[inline]
fn span_contains(sp: &HeapSpan, h: u64, count: u64, inc: u32) -> Option<bool> {
    let end = sp.end.load(Ordering::Acquire);
    if h >= end {
        return None;
    }
    let start = sp.start.load(Ordering::Relaxed);
    if h >= start {
        let span_end = (count - 1)
            .checked_mul(u64::from(inc))
            .and_then(|off| h.checked_add(off));
        Some(matches!(span_end, Some(last) if last < end))
    } else {
        None
    }
}

/// Finds the newest registered heap span containing `[h, h + (count - 1) * inc]`.
pub(crate) fn span_of(h: u64, count: u64, heap_type: u32) -> Option<&'static HeapSpan> {
    thread_local! {
        static LAST_SPAN: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }
    let inc = if heap_type < 4 {
        INCS[heap_type as usize].load(Ordering::Acquire)
    } else {
        0
    };
    if inc == 0 || count == 0 {
        return None;
    }
    let gen = SPAN_GEN.load(Ordering::Acquire);
    let n = NSPANS.load(Ordering::Acquire) as usize;
    if n == 0 {
        return None;
    }
    let (hint, hint_gen) = LAST_SPAN.with(Cell::get);
    if hint_gen == gen && hint < n {
        let sp = &SPANS[hint];
        if let Some(fits) = span_contains(sp, h, count, inc) {
            return if fits { Some(sp) } else { None };
        }
    }
    let mut i = n;
    while i > 0 {
        i -= 1;
        let sp = &SPANS[i];
        if let Some(fits) = span_contains(sp, h, count, inc) {
            LAST_SPAN.with(|c| c.set((i, gen)));
            return if fits { Some(sp) } else { None };
        }
    }
    None
}

#[inline]
pub(crate) fn needs_handoff_state(state: u64, me: u16) -> bool {
    let tid = (state & STATE_TID_MASK) as u16;
    if tid == 0 || (me != 0 && tid == me) {
        return false;
    }
    let inflight = (state >> STATE_INFLIGHT_SHIFT) & STATE_INFLIGHT_MASK;
    if inflight != 0 {
        return true;
    }
    let epoch = state >> STATE_EPOCH_SHIFT;
    epoch > DRAINED_EPOCH.load(Ordering::SeqCst)
}

pub(crate) fn stamp_state(
    state: &AtomicU64,
    me: u16,
    is_writer: bool,
    is_post: bool,
) -> Option<(u64, u64)> {
    if is_post {
        let mut cur = state.load(Ordering::SeqCst);
        loop {
            let cur_tid = cur & STATE_TID_MASK;
            let cur_inf = (cur >> STATE_INFLIGHT_SHIFT) & STATE_INFLIGHT_MASK;
            let cur_ep = cur >> STATE_EPOCH_SHIFT;
            let next_inf = cur_inf.saturating_sub(1);
            let next_ep = cur_ep.max(EPOCH_SEQ.load(Ordering::SeqCst));
            let next = (next_ep << STATE_EPOCH_SHIFT) | (next_inf << STATE_INFLIGHT_SHIFT) | cur_tid;
            match state.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some((cur, next)),
                Err(actual) => cur = actual,
            }
        }
    }
    if me == 0 {
        return None;
    }
    let mut cur = state.load(Ordering::SeqCst);
    loop {
        if is_writer && needs_handoff_state(cur, me) {
            return None;
        }
        let cur_tid = (cur & STATE_TID_MASK) as u16;
        let cur_inf = (cur >> STATE_INFLIGHT_SHIFT) & STATE_INFLIGHT_MASK;
        if cur_inf == STATE_INFLIGHT_MASK {
            return None;
        }
        let cur_ep = cur >> STATE_EPOCH_SHIFT;
        let next_tid = if is_writer {
            me
        } else if cur_tid == 0
            || cur_tid == me
            || (cur_inf == 0 && cur_ep <= DRAINED_EPOCH.load(Ordering::SeqCst))
        {
            me
        } else {
            MULTI_THREAD_TID
        };
        let next_ep = cur_ep.max(EPOCH_SEQ.load(Ordering::SeqCst));
        let next = (next_ep << STATE_EPOCH_SHIFT)
            | ((cur_inf + 1) << STATE_INFLIGHT_SHIFT)
            | u64::from(next_tid);
        match state.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return Some((cur, next)),
            Err(actual) => cur = actual,
        }
    }
}

pub(crate) fn rollback_stamp(state: &AtomicU64, prev: u64, stamped: u64) {
    if state
        .compare_exchange(stamped, prev, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        return;
    }
    let mut cur = state.load(Ordering::SeqCst);
    loop {
        let cur_tid = cur & STATE_TID_MASK;
        let cur_inf = (cur >> STATE_INFLIGHT_SHIFT) & STATE_INFLIGHT_MASK;
        if cur_inf == 0 {
            break;
        }
        let cur_ep = cur >> STATE_EPOCH_SHIFT;
        let next =
            (cur_ep << STATE_EPOCH_SHIFT) | ((cur_inf - 1) << STATE_INFLIGHT_SHIFT) | cur_tid;
        match state.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

#[inline]
fn span_inflight(sp: &HeapSpan) -> u32 {
    let w = (sp.writer_state.load(Ordering::Acquire) >> STATE_INFLIGHT_SHIFT) & STATE_INFLIGHT_MASK;
    let r = (sp.reader_state.load(Ordering::Acquire) >> STATE_INFLIGHT_SHIFT) & STATE_INFLIGHT_MASK;
    (w + r) as u32
}

fn try_claim_cpu_writer(sp: &HeapSpan, me: u16) -> bool {
    let Some((prev, stamped)) = stamp_state(&sp.writer_state, me, true, false) else {
        return false;
    };
    if needs_handoff_state(sp.reader_state.load(Ordering::SeqCst), me) {
        rollback_stamp(&sp.writer_state, prev, stamped);
        return false;
    }
    true
}

fn try_claim_cpu_reader(sp: &HeapSpan, me: u16) -> Option<(u64, u64)> {
    let (prev, stamped) = stamp_state(&sp.reader_state, me, false, false)?;
    if needs_handoff_state(sp.writer_state.load(Ordering::SeqCst), me) {
        rollback_stamp(&sp.reader_state, prev, stamped);
        return None;
    }
    Some((prev, stamped))
}

fn call_descriptor_write_with(
    call_id: u32,
    ptr_addr: u64,
    heap_type: u32,
    params: *mut c_void,
    flags_mode: u32,
    me: u16,
) {
    let s = span_of(ptr_addr, 1, heap_type);
    if let Some(sp) = s {
        if sp.visible.load(Ordering::Acquire) {
            cb_d3d_call(call_id, flags_mode, params);
            return;
        }
        if heap_type <= D3D12_DESCRIPTOR_HEAP_TYPE_DSV
            && flags_mode != MN_D3D_ARG_HANDOFF
            && me != 0
            && try_claim_cpu_writer(sp, me)
        {
            cb_d3d_call(call_id, flags_mode, params);
            stamp_state(&sp.writer_state, me, true, true);
            return;
        }
    }
    cb_d3d_call(call_id, MN_D3D_ARG_HANDOFF, params);
}

/// Returns the cached descriptor handle increment size for `heap_type`, or `0` if unknown.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_descriptor_inc(heap_type: u32) -> u32 {
    if heap_type < 4 {
        INCS[heap_type as usize].load(Ordering::Acquire)
    } else {
        0
    }
}

/// Caches the descriptor handle increment size for `heap_type`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_set_descriptor_inc(heap_type: u32, inc: u32) {
    if heap_type < 4 && inc != 0 {
        INCS[heap_type as usize].store(inc, Ordering::Release);
    }
}

/// Marks a `HeapSpan` slot reusable when its owning `ID3D12DescriptorHeap` `MnObj` is destroyed.
pub(crate) fn release_heap_span(idx: u32) {
    if idx == u32::MAX {
        return;
    }
    let idx = idx as usize;
    let mut free_list = SPANS_FREE.lock().unwrap_or_else(|e| e.into_inner());
    let n = NSPANS.load(Ordering::Relaxed) as usize;
    if idx >= n {
        return;
    }
    // Always invalidate `end` so a destroyed heap's range can never match future `span_of` lookups,
    // even if `inflight != 0` prevents immediate slot reuse.
    SPANS[idx].end.store(0, Ordering::Release);
    if span_inflight(&SPANS[idx]) == 0 {
        SPANS[idx].start.store(0, Ordering::Relaxed);
        SPANS[idx].visible.store(false, Ordering::Relaxed);
        SPANS[idx].writer_state.store(0, Ordering::Relaxed);
        SPANS[idx].reader_state.store(0, Ordering::Relaxed);
        free_list.push(idx);
    }
    SPAN_GEN.fetch_add(1, Ordering::Release);
}

/// Checks if `proxy` already cached its heap CPU start; if so, writes `*ret_ptr` (`SIZE_T`) and returns `1`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `ret_ptr` must be writable for `usize` when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_heap_start_cached(
    proxy: *mut MnProxy,
    ret_ptr: *mut usize,
) -> u8 {
    if proxy.is_null() || ret_ptr.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and its `MnObj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let hs = o.heap_start.load(Ordering::Acquire);
    if hs != 0 {
        // SAFETY: [Category 3/6 — Dereference] `ret_ptr` is non-null and writable.
        unsafe { *ret_ptr = hs as usize };
        1
    } else {
        0
    }
}

/// Records a descriptor heap's CPU start address and registers its span for descriptor write routing.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_heap_start_record(
    proxy: *mut MnProxy,
    start_ptr: u64,
    heap_type: u32,
    num_descriptors: u32,
    heap_flags: u32,
    inc: u32,
) {
    if proxy.is_null() {
        return;
    }
    if heap_type < 4 && inc != 0 {
        let _ =
            INCS[heap_type as usize].compare_exchange(0, inc, Ordering::Release, Ordering::Relaxed);
    }
    let resolved_inc = if inc != 0 {
        inc
    } else {
        mn_proxy_descriptor_inc(heap_type)
    };
    // SAFETY: [Category 3/4 — Dereference] `proxy` and its `MnObj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    if start_ptr != 0
        && resolved_inc != 0
        && (o.span_idx.load(Ordering::Acquire) == u32::MAX
            || o.heap_start.load(Ordering::Acquire) != start_ptr)
    {
        if let Some(end_ptr) = u64::from(num_descriptors)
            .checked_mul(u64::from(resolved_inc))
            .and_then(|byte_len| start_ptr.checked_add(byte_len))
        {
            let mut free_list = SPANS_FREE.lock().unwrap_or_else(|e| e.into_inner());
            let prev_idx = o.span_idx.load(Ordering::Relaxed);
            if prev_idx != u32::MAX && o.heap_start.load(Ordering::Acquire) == start_ptr {
                return;
            }
            if prev_idx != u32::MAX {
                let p = prev_idx as usize;
                let n_cur = NSPANS.load(Ordering::Relaxed) as usize;
                if p < n_cur {
                    SPANS[p].end.store(0, Ordering::Release);
                    if span_inflight(&SPANS[p]) == 0 {
                        SPANS[p].start.store(0, Ordering::Relaxed);
                        SPANS[p].visible.store(false, Ordering::Relaxed);
                        SPANS[p].writer_state.store(0, Ordering::Relaxed);
                        SPANS[p].reader_state.store(0, Ordering::Relaxed);
                        free_list.push(p);
                    }
                }
                o.span_idx.store(u32::MAX, Ordering::Relaxed);
            }
            let slot = if let Some(idx) = free_list.pop() {
                Some((idx, false))
            } else {
                let n = NSPANS.load(Ordering::Relaxed) as usize;
                if n < MAX_SPANS {
                    Some((n, true))
                } else {
                    None
                }
            };
            if let Some((idx, bump_n)) = slot {
                let n_scan = NSPANS.load(Ordering::Relaxed) as usize;
                for k in 0..n_scan {
                    if k == idx {
                        continue;
                    }
                    let k_end = SPANS[k].end.load(Ordering::Relaxed);
                    if k_end == 0 {
                        continue;
                    }
                    let k_start = SPANS[k].start.load(Ordering::Relaxed);
                    if k_start < end_ptr && start_ptr < k_end {
                        SPANS[k].end.store(0, Ordering::Release);
                    }
                }
                SPANS[idx].start.store(start_ptr, Ordering::Relaxed);
                SPANS[idx].visible.store(
                    (heap_flags & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE) != 0,
                    Ordering::Relaxed,
                );
                SPANS[idx].writer_state.store(0, Ordering::Relaxed);
                SPANS[idx].reader_state.store(0, Ordering::Relaxed);
                SPANS[idx].end.store(end_ptr, Ordering::Release);
                if bump_n {
                    NSPANS.store((idx + 1) as u32, Ordering::Release);
                }
                o.span_idx.store(idx as u32, Ordering::Release);
            }
            SPAN_GEN.fetch_add(1, Ordering::Release);
            o.heap_start.store(start_ptr, Ordering::Release);
            return;
        }
    }
    o.heap_start.store(start_ptr, Ordering::Release);
}

/// Dispatches a `Create*View` / `CreateSampler` descriptor write with span-aware async vs handoff flags.
///
/// # Safety
/// `params` must point to the matching `mn_d3d_p_*` struct for `call_id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_call_descriptor_write(
    call_id: u32,
    ptr_addr: u64,
    heap_type: u32,
    params: *mut c_void,
) {
    call_descriptor_write_with(
        call_id,
        ptr_addr,
        heap_type,
        params,
        fast_flags(),
        desc_thread_id(),
    );
}

struct SpanList {
    inline: [Option<&'static HeapSpan>; INLINE_SPANS],
    n: usize,
    overflow: Vec<&'static HeapSpan>,
}

impl SpanList {
    fn new() -> Self {
        Self {
            inline: [None; INLINE_SPANS],
            n: 0,
            overflow: Vec::new(),
        }
    }

    fn contains(&self, sp: &'static HeapSpan) -> bool {
        self.inline[..self.n]
            .iter()
            .flatten()
            .any(|&x| ptr::eq(x, sp))
            || self.overflow.iter().any(|&x| ptr::eq(x, sp))
    }

    fn push_unique(&mut self, sp: &'static HeapSpan) {
        if self.contains(sp) {
            return;
        }
        if self.n < INLINE_SPANS {
            self.inline[self.n] = Some(sp);
            self.n += 1;
        } else {
            self.overflow.push(sp);
        }
    }

    fn iter(&self) -> impl Iterator<Item = &'static HeapSpan> + '_ {
        self.inline[..self.n]
            .iter()
            .flatten()
            .copied()
            .chain(self.overflow.iter().copied())
    }
}

struct StampRollback {
    inline: [(&'static HeapSpan, u64, u64); INLINE_SPANS],
    n: usize,
    overflow: Vec<(&'static HeapSpan, u64, u64)>,
}

impl StampRollback {
    fn new() -> Self {
        let dummy = (&SPANS[0], 0u64, 0u64);
        Self {
            inline: [dummy; INLINE_SPANS],
            n: 0,
            overflow: Vec::new(),
        }
    }

    fn push(&mut self, sp: &'static HeapSpan, prev: u64, stamped: u64) {
        if self.n < INLINE_SPANS {
            self.inline[self.n] = (sp, prev, stamped);
            self.n += 1;
        } else {
            self.overflow.push((sp, prev, stamped));
        }
    }

    fn rollback_writers(&self) {
        for &(sp, prev, stamped) in self.inline[..self.n].iter().chain(self.overflow.iter()) {
            rollback_stamp(&sp.writer_state, prev, stamped);
        }
    }

    fn rollback_readers(&self) {
        for &(sp, prev, stamped) in self.inline[..self.n].iter().chain(self.overflow.iter()) {
            rollback_stamp(&sp.reader_state, prev, stamped);
        }
    }
}

fn try_claim_read_spans(spans: &SpanList, me: u16) -> bool {
    let mut rb = StampRollback::new();
    for sp in spans.iter() {
        let Some((prev, stamped)) = try_claim_cpu_reader(sp, me) else {
            rb.rollback_readers();
            return false;
        };
        rb.push(sp, prev, stamped);
    }
    true
}

fn try_claim_rw_spans(dst_spans: &SpanList, src_spans: &SpanList, me: u16) -> bool {
    let mut dst_rb = StampRollback::new();
    for sp in dst_spans.iter() {
        let Some((prev, stamped)) = stamp_state(&sp.writer_state, me, true, false) else {
            dst_rb.rollback_writers();
            return false;
        };
        dst_rb.push(sp, prev, stamped);
    }
    let mut src_rb = StampRollback::new();
    for sp in src_spans.iter() {
        let Some((prev, stamped)) = try_claim_cpu_reader(sp, me) else {
            src_rb.rollback_readers();
            dst_rb.rollback_writers();
            return false;
        };
        src_rb.push(sp, prev, stamped);
    }
    // Dekker check against concurrent readers on destination spans.
    for sp in dst_spans.iter() {
        if needs_handoff_state(sp.reader_state.load(Ordering::SeqCst), me) {
            src_rb.rollback_readers();
            dst_rb.rollback_writers();
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn copy_descriptors_impl(
    this: *mut MnProxy,
    ndst: u32,
    dst: *const usize,
    dst_sizes: *const u32,
    nsrc: u32,
    src: *const usize,
    src_sizes: *const u32,
    heap_type: u32,
    call_id: u32,
    flags_mode: u32,
    me: u16,
) {
    let mut dst_spans = SpanList::new();
    let mut src_spans = SpanList::new();
    let mut must_handoff = false;

    for i in 0..ndst as usize {
        // SAFETY: [Category 10 — Bounds] Caller guarantees `dst_sizes` has `ndst` entries when non-null.
        let cnt = if dst_sizes.is_null() {
            1
        } else {
            unsafe { *dst_sizes.add(i) }
        };
        if cnt == 0 {
            continue;
        }
        // SAFETY: [Category 10 — Bounds] Caller guarantees `dst` has `ndst` `D3D12_CPU_DESCRIPTOR_HANDLE`s.
        let h = if dst.is_null() {
            None
        } else {
            span_of(unsafe { *dst.add(i) } as u64, u64::from(cnt), heap_type)
        };
        match h {
            Some(sp) if sp.visible.load(Ordering::Acquire) => {}
            Some(sp) => dst_spans.push_unique(sp),
            None => must_handoff = true,
        }
    }

    for i in 0..nsrc as usize {
        // SAFETY: [Category 10 — Bounds] Caller guarantees `src_sizes` has `nsrc` entries when non-null.
        let cnt = if src_sizes.is_null() {
            1
        } else {
            unsafe { *src_sizes.add(i) }
        };
        if cnt == 0 {
            continue;
        }
        // SAFETY: [Category 10 — Bounds] Caller guarantees `src` has `nsrc` `D3D12_CPU_DESCRIPTOR_HANDLE`s.
        let s = if src.is_null() {
            None
        } else {
            span_of(unsafe { *src.add(i) } as u64, u64::from(cnt), heap_type)
        };
        match s {
            Some(sp) if !sp.visible.load(Ordering::Acquire) => {
                if !dst_spans.contains(sp) {
                    src_spans.push_unique(sp);
                }
            }
            _ => must_handoff = true,
        }
    }

    let claimed = !must_handoff
        && heap_type <= D3D12_DESCRIPTOR_HEAP_TYPE_DSV
        && flags_mode != MN_D3D_ARG_HANDOFF
        && me != 0
        && try_claim_rw_spans(&dst_spans, &src_spans, me);

    let mut p = MnD3dPCopyDescriptors {
        self_: this as usize as u64,
        ret: 0,
        dst_descriptor_range_count: ndst,
        dst_descriptor_range_offsets: dst as usize as u64,
        dst_descriptor_range_sizes: dst_sizes as usize as u64,
        src_descriptor_range_count: nsrc,
        src_descriptor_range_offsets: src as usize as u64,
        src_descriptor_range_sizes: src_sizes as usize as u64,
        descriptor_heap_type: heap_type,
    };
    if claimed {
        cb_d3d_call(call_id, flags_mode, (&raw mut p).cast());
        for sp in dst_spans.iter() {
            stamp_state(&sp.writer_state, me, true, true);
        }
        for sp in src_spans.iter() {
            stamp_state(&sp.reader_state, me, false, true);
        }
    } else {
        cb_d3d_call(call_id, MN_D3D_ARG_HANDOFF, (&raw mut p).cast());
    }
}

/// Forwards `ID3D12Device::CopyDescriptors` with span-based async vs handoff routing.
///
/// # Safety
/// `this`, `dst`, `dst_sizes`, `src`, and `src_sizes` must satisfy D3D12 `CopyDescriptors`
/// pointer/length contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_copy_descriptors(
    this: *mut MnProxy,
    ndst: u32,
    dst: *const usize,
    dst_sizes: *const u32,
    nsrc: u32,
    src: *const usize,
    src_sizes: *const u32,
    heap_type: u32,
    call_id: u32,
) {
    // SAFETY: Caller guarantees pointer/range validity.
    unsafe {
        copy_descriptors_impl(
            this,
            ndst,
            dst,
            dst_sizes,
            nsrc,
            src,
            src_sizes,
            heap_type,
            call_id,
            fast_flags(),
            desc_thread_id(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_descriptors_simple_impl(
    this: *mut MnProxy,
    count: u32,
    dst: usize,
    src: usize,
    heap_type: u32,
    call_id: u32,
    flags_mode: u32,
    me: u16,
) {
    if count == 0 {
        return;
    }
    let d = span_of(dst as u64, u64::from(count), heap_type);
    let s = span_of(src as u64, u64::from(count), heap_type);
    let mut dst_spans = SpanList::new();
    let mut src_spans = SpanList::new();
    let mut must_handoff = false;

    match d {
        Some(sp) if sp.visible.load(Ordering::Acquire) => {}
        Some(sp) => dst_spans.push_unique(sp),
        None => must_handoff = true,
    }
    match s {
        Some(sp) if !sp.visible.load(Ordering::Acquire) => {
            if !dst_spans.contains(sp) {
                src_spans.push_unique(sp);
            }
        }
        _ => must_handoff = true,
    }

    let claimed = !must_handoff
        && heap_type <= D3D12_DESCRIPTOR_HEAP_TYPE_DSV
        && flags_mode != MN_D3D_ARG_HANDOFF
        && me != 0
        && try_claim_rw_spans(&dst_spans, &src_spans, me);

    let mut p = MnD3dPCopyDescriptorsSimple {
        self_: this as usize as u64,
        ret: 0,
        descriptor_count: count,
        dst_descriptor_range_offset: Align8Bytes((dst as u64).to_ne_bytes()),
        src_descriptor_range_offset: Align8Bytes((src as u64).to_ne_bytes()),
        descriptor_heap_type: heap_type,
    };
    if claimed {
        cb_d3d_call(call_id, flags_mode, (&raw mut p).cast());
        for sp in dst_spans.iter() {
            stamp_state(&sp.writer_state, me, true, true);
        }
        for sp in src_spans.iter() {
            stamp_state(&sp.reader_state, me, false, true);
        }
    } else {
        cb_d3d_call(call_id, MN_D3D_ARG_HANDOFF, (&raw mut p).cast());
    }
}

/// Forwards `ID3D12Device::CopyDescriptorsSimple` with span-based async vs handoff routing.
///
/// # Safety
/// `this` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_copy_descriptors_simple(
    this: *mut MnProxy,
    count: u32,
    dst: usize,
    src: usize,
    heap_type: u32,
    call_id: u32,
) {
    copy_descriptors_simple_impl(
        this,
        count,
        dst,
        src,
        heap_type,
        call_id,
        fast_flags(),
        desc_thread_id(),
    );
}

#[allow(dead_code)]
pub(crate) struct DescriptorReadGuard {
    prev_extra_flags: u32,
    claimed: bool,
    me: u16,
    spans: SpanList,
}

impl Drop for DescriptorReadGuard {
    fn drop(&mut self) {
        EXTRA_RECORD_FLAGS.with(|c| c.set(self.prev_extra_flags));
        if self.claimed {
            for sp in self.spans.iter() {
                stamp_state(&sp.reader_state, self.me, false, true);
            }
        }
    }
}

#[allow(dead_code)]
pub(crate) fn descriptor_reads_guard_with(
    reads: &[(u64, u64, u32)],
    flags_mode: u32,
    me: u16,
) -> DescriptorReadGuard {
    let mut spans = SpanList::new();
    let mut must_handoff = false;
    for &(cpu_ptr, count, heap_type) in reads {
        if cpu_ptr == 0 || count == 0 {
            continue;
        }
        if heap_type > D3D12_DESCRIPTOR_HEAP_TYPE_DSV {
            must_handoff = true;
            continue;
        }
        match span_of(cpu_ptr, count, heap_type) {
            Some(sp) if !sp.visible.load(Ordering::Acquire) => spans.push_unique(sp),
            _ => must_handoff = true,
        }
    }
    let prev_extra_flags = extra_record_flags();
    let claimed = !must_handoff
        && flags_mode != MN_D3D_ARG_HANDOFF
        && me != 0
        && try_claim_read_spans(&spans, me);
    if claimed {
        EXTRA_RECORD_FLAGS.with(|c| c.set(flags_mode));
    } else {
        EXTRA_RECORD_FLAGS.with(|c| c.set(MN_D3D_ARG_HANDOFF));
    }
    DescriptorReadGuard {
        prev_extra_flags,
        claimed,
        me,
        spans,
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) fn descriptor_reads_guard(reads: &[(u64, u64, u32)]) -> DescriptorReadGuard {
    descriptor_reads_guard_with(reads, fast_flags(), desc_thread_id())
}

fn clear_uav_begin_with(cpu_ptr: u64, out_snap: *mut MnSpanSnap, flags_mode: u32, me: u16) -> u8 {
    let s = span_of(cpu_ptr, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let prev = extra_record_flags();
    if let Some(sp) = s {
        if !sp.visible.load(Ordering::Acquire)
            && flags_mode != MN_D3D_ARG_HANDOFF
            && me != 0
            && try_claim_cpu_reader(sp, me).is_some()
        {
            EXTRA_RECORD_FLAGS.with(|c| c.set(flags_mode));
            if !out_snap.is_null() {
                // SAFETY: [Category 3/6 — Dereference] `out_snap` is writable.
                unsafe {
                    *out_snap = MnSpanSnap {
                        span: ptr::from_ref(sp).cast(),
                        dirty: 0,
                        inflight: 1,
                        prev_extra_flags: prev,
                    };
                }
            }
            return 1;
        }
    }
    EXTRA_RECORD_FLAGS.with(|c| c.set(MN_D3D_ARG_HANDOFF));
    if !out_snap.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `out_snap` is writable.
        unsafe {
            *out_snap = MnSpanSnap {
                span: s.map_or(ptr::null(), |x| ptr::from_ref(x).cast()),
                dirty: 0,
                inflight: 0,
                prev_extra_flags: prev,
            };
        }
    }
    0
}

/// Begins a `ClearUnorderedAccessView{Uint,Float}` call, claiming a CPU span or snapshotting it for handoff.
///
/// # Safety
/// `out_snap` must be valid and writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_clear_uav_begin(cpu_ptr: u64, out_snap: *mut MnSpanSnap) -> u8 {
    clear_uav_begin_with(cpu_ptr, out_snap, fast_flags(), desc_thread_id())
}

/// Completes a `ClearUnorderedAccessView{Uint,Float}` call, restoring thread-local record flags and
/// releasing the span reader inflight claim.
///
/// # Safety
/// `snap` must point to the `MnSpanSnap` initialized by [`mn_proxy_clear_uav_begin`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_clear_uav_end(snap: *const MnSpanSnap, claimed: u8) {
    if snap.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `snap` points to a valid `MnSpanSnap`.
    let sn = unsafe { &*snap };
    EXTRA_RECORD_FLAGS.with(|c| c.set(sn.prev_extra_flags));
    if claimed != 0 && !sn.span.is_null() {
        // SAFETY: [Category 3/4 — Dereference] `sn.span` points into static `SPANS`.
        let sp = unsafe { &*sn.span.cast::<HeapSpan>() };
        stamp_state(&sp.reader_state, 0, false, true);
    }
}

#[cfg(test)]
pub(crate) fn reset_spans_for_test() {
    let mut free_list = SPANS_FREE.lock().unwrap_or_else(|e| e.into_inner());
    free_list.clear();
    NSPANS.store(0, Ordering::SeqCst);
    for inc in &INCS {
        inc.store(0, Ordering::SeqCst);
    }
    EPOCH_SEQ.store(1, Ordering::SeqCst);
    DRAINED_EPOCH.store(0, Ordering::SeqCst);
    SPAN_GEN.fetch_add(1, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::registry::mn_proxy_out;
    use crate::proxy::registry::mn_proxy_release;
    use crate::proxy::registry::test_helpers::*;
    use crate::proxy::test_lock;

    #[test]
    fn cpu_span_async_claim_handoff_and_cas_reset() {
        let _guard = test_lock();
        install_mock_callbacks();
        reset_spans_for_test();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let cpu_heap =
            unsafe { mn_proxy_out(500, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let gpu_heap =
            unsafe { mn_proxy_out(501, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        unsafe {
            mn_proxy_heap_start_record(
                cpu_heap,
                0x1_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                0,
                32,
            );
            mn_proxy_heap_start_record(
                gpu_heap,
                0x2_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                32,
            );
        }
        let mut cached_start = 0usize;
        assert_eq!(
            unsafe { mn_proxy_heap_start_cached(gpu_heap, &raw mut cached_start) },
            1
        );
        assert_eq!(cached_start, 0x2_0000);

        // Overflowing count must return None, never wrap.
        assert!(span_of(
            0x1_0000,
            u64::MAX / 4,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        )
        .is_none());

        // Thread 1 writes into CPU heap asynchronously (flags = 0).
        let mut dummy_param = 0u64;
        call_descriptor_write_with(
            122,
            0x1_0020,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut dummy_param).cast(),
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        let cpu_span = span_of(0x1_0020, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV).unwrap();
        assert_eq!(cpu_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 1);
        assert_eq!(span_inflight(cpu_span), 0);

        // Thread 2 writes into the same CPU heap -> forces HANDOFF and advances DRAINED_EPOCH.
        call_descriptor_write_with(
            122,
            0x1_0040,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert!(!needs_handoff_state(cpu_span.writer_state.load(Ordering::SeqCst), 2));

        // Now Thread 2 can resume async writes into the drained CPU heap.
        call_descriptor_write_with(
            122,
            0x1_0040,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(cpu_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 2);

        // CopyDescriptorsSimple from thread 2's CPU heap to visible GPU heap by thread 2 runs async (0).
        copy_descriptors_simple_impl(
            gpu_heap,
            4,
            0x2_0000,
            0x1_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            129,
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(cpu_span.reader_state.load(Ordering::SeqCst) & STATE_TID_MASK, 2);

        // Cross-thread CopyDescriptorsSimple by thread 3 triggers HANDOFF (writer_state owned by 2) and drains.
        copy_descriptors_simple_impl(
            gpu_heap,
            4,
            0x2_0000,
            0x1_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            129,
            0,
            3,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert!(!needs_handoff_state(cpu_span.writer_state.load(Ordering::SeqCst), 3));

        // ClearUAV begin/end claims CPU span reader_state for thread 5 and restores extra_record_flags.
        let mut snap = MnSpanSnap::default();
        let claimed = clear_uav_begin_with(0x1_0000, &raw mut snap, MN_D3D_ARG_SYNC, 5);
        assert_eq!(claimed, 1);
        assert_eq!(extra_record_flags(), MN_D3D_ARG_SYNC);
        unsafe { mn_proxy_clear_uav_end(&raw const snap, claimed) };
        assert_eq!(extra_record_flags(), 0);
        assert_eq!(span_inflight(cpu_span), 0);

        unsafe {
            assert_eq!(mn_proxy_release(cpu_heap), 0);
            assert_eq!(mn_proxy_release(gpu_heap), 0);
        }
    }

    #[test]
    fn transient_descriptor_heaps_recycle_span_slots_past_max_spans() {
        let _guard = test_lock();
        install_mock_callbacks();
        reset_spans_for_test();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let mut dummy_param = 0u64;

        for i in 0..5000u64 {
            let heap =
                unsafe { mn_proxy_out(10_000 + i, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
            let base = 0x1000_0000u64 + i * 0x1_0000;
            unsafe {
                mn_proxy_heap_start_record(
                    heap,
                    base,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    16,
                    0,
                    32,
                );
            }
            call_descriptor_write_with(
                122,
                base + 64,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                (&raw mut dummy_param).cast(),
                0,
                1,
            );
            assert_eq!(
                LAST_CALL_FLAGS.load(Ordering::Relaxed),
                0,
                "heap {i} lost async SPANS slot"
            );
            assert!(
                span_of(base + 64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV).is_some(),
                "heap {i} missing SPANS entry"
            );
            unsafe {
                assert_eq!(mn_proxy_release(heap), 0);
            }
        }
    }

    #[test]
    fn reused_address_on_lower_recycled_slot_invalidates_tls_hint_and_stale_inflight_slot() {
        let _guard = test_lock();
        install_mock_callbacks();
        reset_spans_for_test();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;

        // Allocate slot 0 ([0x3_0000, 0x3_0200)) and slot 1 ([0x1_0000, 0x1_0200), non-visible).
        let heap0 =
            unsafe { mn_proxy_out(20_000, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let heap1 =
            unsafe { mn_proxy_out(20_001, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        unsafe {
            mn_proxy_heap_start_record(
                heap0,
                0x3_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                0,
                32,
            );
            mn_proxy_heap_start_record(
                heap1,
                0x1_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                0,
                32,
            );
            assert_eq!((*(*heap0).obj.cast::<MnObj>()).span_idx.load(Ordering::Acquire), 0);
            assert_eq!((*(*heap1).obj.cast::<MnObj>()).span_idx.load(Ordering::Acquire), 1);
        }

        // Prime LAST_SPAN on this thread with stale slot 1 (visible == false).
        let s1 = span_of(0x1_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV).unwrap();
        assert!(!s1.visible.load(Ordering::Acquire));

        // Simulate active inflight == 1 on slot 1 while releasing heap0 (free -> slot 0) and heap1.
        SPANS[1].writer_state.store(1u64 << STATE_INFLIGHT_SHIFT, Ordering::Release);
        unsafe {
            assert_eq!(mn_proxy_release(heap0), 0);
            assert_eq!(mn_proxy_release(heap1), 0);
        }
        // Stale slot 1 must no longer match despite inflight == 1.
        assert!(span_of(0x1_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV).is_none());

        // Create heap2 at the exact same address [0x1_0000, 0x1_0200) with SHADER_VISIBLE=true.
        // It pops lower recycled slot 0 < stale_idx 1 without bumping NSPANS.
        let heap2 =
            unsafe { mn_proxy_out(20_002, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        unsafe {
            mn_proxy_heap_start_record(
                heap2,
                0x1_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                32,
            );
            assert_eq!((*(*heap2).obj.cast::<MnObj>()).span_idx.load(Ordering::Acquire), 0);
        }

        let s2 = span_of(0x1_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV).unwrap();
        assert!(core::ptr::eq(s2, &SPANS[0]));
        assert!(s2.visible.load(Ordering::Acquire));

        SPANS[1].writer_state.store(0, Ordering::Release);
        unsafe {
            assert_eq!(mn_proxy_release(heap2), 0);
        }
    }

    #[test]
    fn rtv_and_dsv_async_writes_copies_and_descriptor_read_guards() {
        let _guard = test_lock();
        install_mock_callbacks();
        reset_spans_for_test();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let rtv_a =
            unsafe { mn_proxy_out(30_000, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let rtv_b =
            unsafe { mn_proxy_out(30_001, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let dsv_h =
            unsafe { mn_proxy_out(30_002, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        unsafe {
            mn_proxy_heap_start_record(rtv_a, 0xA_0000, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 8, 0, 16);
            mn_proxy_heap_start_record(rtv_b, 0xB_0000, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 8, 0, 16);
            mn_proxy_heap_start_record(dsv_h, 0xC_0000, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 8, 0, 16);
        }
        assert_eq!(mn_proxy_descriptor_inc(D3D12_DESCRIPTOR_HEAP_TYPE_RTV), 16);
        assert_eq!(mn_proxy_descriptor_inc(D3D12_DESCRIPTOR_HEAP_TYPE_DSV), 16);

        let rtv_a_span = span_of(0xA_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV).unwrap();
        let rtv_b_span = span_of(0xB_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV).unwrap();
        let dsv_span = span_of(0xC_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_DSV).unwrap();

        let mut dummy_param = 0u64;
        // Thread 1 writes RTV and DSV asynchronously (flags = 0).
        call_descriptor_write_with(
            125,
            0xA_0010,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            (&raw mut dummy_param).cast(),
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(rtv_a_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 1);

        call_descriptor_write_with(
            126,
            0xC_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            (&raw mut dummy_param).cast(),
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(dsv_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 1);

        // Same-thread CPU->CPU CopyDescriptorsSimple (RTV -> RTV) & CopyDescriptors run async.
        copy_descriptors_simple_impl(
            rtv_a,
            2,
            0xB_0000,
            0xA_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            129,
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(span_inflight(rtv_a_span), 0);
        assert_eq!(span_inflight(rtv_b_span), 0);
        assert_eq!(rtv_b_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 1);
        assert_eq!(rtv_a_span.reader_state.load(Ordering::SeqCst) & STATE_TID_MASK, 1);

        let dst_arr = [0xB_0020usize, 0xB_0040usize];
        let src_arr = [0xA_0010usize, 0xA_0020usize];
        let sz_arr = [1u32, 2u32];
        unsafe {
            copy_descriptors_impl(
                rtv_a,
                2,
                dst_arr.as_ptr(),
                sz_arr.as_ptr(),
                2,
                src_arr.as_ptr(),
                sz_arr.as_ptr(),
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                128,
                0,
                1,
            );
        }
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);

        // Same-thread OMSetRenderTargets-style multi-span read guard (2 RTVs in rtv_b + 1 DSV) stays async.
        {
            let _rg = descriptor_reads_guard_with(
                &[
                    (0xB_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
                    (0xB_0010, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
                    (0xC_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_DSV),
                ],
                0,
                1,
            );
            assert_eq!(extra_record_flags(), 0);
            // rtv_b was deduplicated so inflight == 1 (not 2), dsv_span inflight == 1.
            assert_eq!(span_inflight(rtv_b_span), 1);
            assert_eq!(span_inflight(dsv_span), 1);
        }
        assert_eq!(extra_record_flags(), 0);
        assert_eq!(span_inflight(rtv_b_span), 0);
        assert_eq!(span_inflight(dsv_span), 0);

        // Thread 2 writes to rtv_a -> forces HANDOFF and drains rtv_a + rtv_b + dsv_span.
        call_descriptor_write_with(
            125,
            0xA_0010,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert!(!needs_handoff_state(rtv_a_span.writer_state.load(Ordering::SeqCst), 2));

        // Thread 2 claims rtv_a cleanly, and Thread 1 re-writes rtv_b so rtv_b is owned by thread 1.
        call_descriptor_write_with(
            125,
            0xA_0010,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(rtv_a_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 2);

        call_descriptor_write_with(
            125,
            0xB_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            (&raw mut dummy_param).cast(),
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(rtv_b_span.writer_state.load(Ordering::SeqCst) & STATE_TID_MASK, 1);

        // Thread 2 attempts CopyDescriptors(rtv_b <- rtv_a) where rtv_b is dirty by thread 1 ->
        // must force HANDOFF, leave inflight == 0, and drain both spans!
        copy_descriptors_simple_impl(
            rtv_b,
            1,
            0xB_0000,
            0xA_0010,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            129,
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert_eq!(span_inflight(rtv_a_span), 0);
        assert_eq!(span_inflight(rtv_b_span), 0);
        assert!(!needs_handoff_state(rtv_a_span.writer_state.load(Ordering::SeqCst), 2));
        assert!(!needs_handoff_state(rtv_b_span.writer_state.load(Ordering::SeqCst), 2));

        // Thread 1 writes DSV, then cross-thread DSV read guard on thread 2 sees dsv_span owned by
        // thread 1 -> forces HANDOFF; dispatching cb_d3d_call with HANDOFF drains epoch cleanly.
        call_descriptor_write_with(
            126,
            0xC_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            (&raw mut dummy_param).cast(),
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        {
            let _rg =
                descriptor_reads_guard_with(&[(0xC_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_DSV)], 0, 2);
            assert_eq!(extra_record_flags(), MN_D3D_ARG_HANDOFF);
            cb_d3d_call(0, extra_record_flags(), ptr::null_mut());
        }
        assert_eq!(extra_record_flags(), 0);
        assert!(!needs_handoff_state(dsv_span.writer_state.load(Ordering::SeqCst), 2));

        // Subsequent same-thread DSV write by thread 2 resumes async operation.
        call_descriptor_write_with(
            126,
            0xC_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);

        unsafe {
            assert_eq!(mn_proxy_release(rtv_a), 0);
            assert_eq!(mn_proxy_release(rtv_b), 0);
            assert_eq!(mn_proxy_release(dsv_h), 0);
        }
    }

    #[test]
    fn four_concurrent_readers_do_not_handoff_and_writer_conflicts() {
        let _guard = test_lock();
        install_mock_callbacks();
        reset_spans_for_test();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let cpu_heap =
            unsafe { mn_proxy_out(40_000, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        let vis_heap =
            unsafe { mn_proxy_out(40_001, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        unsafe {
            mn_proxy_heap_start_record(
                cpu_heap,
                0xD_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                0,
                32,
            );
            mn_proxy_heap_start_record(
                vis_heap,
                0xE_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                32,
            );
        }
        let cpu_span = span_of(0xD_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV).unwrap();

        // 4 concurrent readers on threads 1..=4 read cpu_heap -> vis_heap simultaneously.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let vis_addr = vis_heap as usize;
        let mut handles = Vec::new();
        for tid in 1u16..=4 {
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..8 {
                    let rg = descriptor_reads_guard_with(
                        &[(0xD_0000, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)],
                        0,
                        tid,
                    );
                    assert_eq!(extra_record_flags(), 0);
                    drop(rg);
                    copy_descriptors_simple_impl(
                        vis_addr as *mut MnProxy,
                        1,
                        0xE_0000 + usize::from(tid) * 32,
                        0xD_0000,
                        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        129,
                        0,
                        tid,
                    );
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(span_inflight(cpu_span), 0);
        assert_eq!(
            cpu_span.reader_state.load(Ordering::SeqCst) & STATE_TID_MASK,
            u64::from(MULTI_THREAD_TID)
        );
        assert_eq!(cpu_span.writer_state.load(Ordering::SeqCst), 0);

        // A subsequent writer (even on thread 1!) conflicts with MULTI_THREAD_TID in reader_state
        // and triggers HANDOFF.
        let mut dummy_param = 0u64;
        call_descriptor_write_with(
            122,
            0xD_0000,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut dummy_param).cast(),
            0,
            1,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert!(!needs_handoff_state(cpu_span.reader_state.load(Ordering::SeqCst), 1));

        unsafe {
            assert_eq!(mn_proxy_release(cpu_heap), 0);
            assert_eq!(mn_proxy_release(vis_heap), 0);
        }
    }
}
