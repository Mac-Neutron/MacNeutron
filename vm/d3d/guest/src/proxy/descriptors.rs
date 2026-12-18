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
pub const D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV: u32 = 0;
pub const D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER: u32 = 1;
pub const D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE: u32 = 1;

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
pub struct HeapSpan {
    pub start: AtomicU64,
    pub end: AtomicU64,
    pub visible: AtomicBool,
    pub inflight: AtomicU32,
    pub dirty: AtomicU64,
}

impl HeapSpan {
    const fn new() -> Self {
        Self {
            start: AtomicU64::new(0),
            end: AtomicU64::new(0),
            visible: AtomicBool::new(false),
            inflight: AtomicU32::new(0),
            dirty: AtomicU64::new(0),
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

#[derive(Clone, Copy, Default)]
struct SpanSnap<'a> {
    s: Option<&'a HeapSpan>,
    dirty: u64,
    inflight: u32,
}

static SPANS: [HeapSpan; MAX_SPANS] = [const { HeapSpan::new() }; MAX_SPANS];
static NSPANS: AtomicU32 = AtomicU32::new(0);
static SPAN_GEN: AtomicUsize = AtomicUsize::new(1);
static SPANS_FREE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static INCS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static DESC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static EXTRA_RECORD_FLAGS: Cell<u32> = const { Cell::new(0) };
}

#[inline]
pub(crate) fn extra_record_flags() -> u32 {
    EXTRA_RECORD_FLAGS.with(Cell::get)
}

fn desc_thread_id() -> u16 {
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);
    thread_local! {
        static TID: u16 = {
            let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            u16::try_from(n).unwrap_or(0)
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

fn try_claim_cpu_span(s: &HeapSpan, me: u16) -> bool {
    s.inflight.fetch_add(1, Ordering::SeqCst);
    let mut cur = s.dirty.load(Ordering::SeqCst);
    while (cur & 0xFFFF) == 0 || (cur & 0xFFFF) == u64::from(me) {
        let next = (DESC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed) << 16) | u64::from(me);
        match s
            .dirty
            .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
    s.inflight.fetch_sub(1, Ordering::SeqCst);
    false
}

fn snapshot_span(s: Option<&HeapSpan>) -> SpanSnap<'_> {
    let Some(sp) = s else {
        return SpanSnap::default();
    };
    if sp.visible.load(Ordering::Acquire) {
        return SpanSnap::default();
    }
    let d = sp.dirty.load(Ordering::SeqCst);
    let inf = sp.inflight.load(Ordering::SeqCst);
    SpanSnap {
        s: Some(sp),
        dirty: d,
        inflight: inf,
    }
}

fn finish_handoff_snap(sn: SpanSnap<'_>) {
    if let Some(sp) = sn.s {
        if sn.dirty != 0 && sn.inflight == 0 {
            let _ = sp
                .dirty
                .compare_exchange(sn.dirty, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    }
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
        if (heap_type == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
            || heap_type == D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)
            && flags_mode != MN_D3D_ARG_HANDOFF
            && me != 0
            && try_claim_cpu_span(sp, me)
        {
            cb_d3d_call(call_id, flags_mode, params);
            sp.inflight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
    }
    let sn = snapshot_span(s);
    cb_d3d_call(call_id, MN_D3D_ARG_HANDOFF, params);
    finish_handoff_snap(sn);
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
    if SPANS[idx].inflight.load(Ordering::Acquire) == 0 {
        SPANS[idx].start.store(0, Ordering::Relaxed);
        SPANS[idx].visible.store(false, Ordering::Relaxed);
        SPANS[idx].dirty.store(0, Ordering::Relaxed);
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
                    if SPANS[p].inflight.load(Ordering::Acquire) == 0 {
                        SPANS[p].start.store(0, Ordering::Relaxed);
                        SPANS[p].visible.store(false, Ordering::Relaxed);
                        SPANS[p].dirty.store(0, Ordering::Relaxed);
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
                SPANS[idx].inflight.store(0, Ordering::Relaxed);
                SPANS[idx].dirty.store(0, Ordering::Relaxed);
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
    let mut flags = flags_mode;
    let mut snaps: [SpanSnap<'static>; 8] = [SpanSnap::default(); 8];
    let mut nsnaps = 0usize;

    for i in 0..ndst as usize {
        if flags == MN_D3D_ARG_HANDOFF {
            break;
        }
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
        if !h.is_some_and(|sp| sp.visible.load(Ordering::Acquire)) {
            flags = MN_D3D_ARG_HANDOFF;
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
                let d = sp.dirty.load(Ordering::SeqCst);
                let dt = (d & 0xFFFF) as u16;
                if dt != 0 && (me == 0 || dt != me) {
                    flags = MN_D3D_ARG_HANDOFF;
                    let already = snaps[..nsnaps]
                        .iter()
                        .any(|sn| sn.s.is_some_and(|x| ptr::eq(x, sp)));
                    if !already && nsnaps < 8 {
                        snaps[nsnaps] = snapshot_span(Some(sp));
                        nsnaps += 1;
                    }
                }
            }
            _ => {
                flags = MN_D3D_ARG_HANDOFF;
            }
        }
    }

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
    cb_d3d_call(call_id, flags, (&raw mut p).cast());
    if flags == MN_D3D_ARG_HANDOFF {
        for sn in &snaps[..nsnaps] {
            finish_handoff_snap(*sn);
        }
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
    let mut flags = if d.is_some_and(|sp| sp.visible.load(Ordering::Acquire))
        && s.is_some_and(|sp| !sp.visible.load(Ordering::Acquire))
    {
        flags_mode
    } else {
        MN_D3D_ARG_HANDOFF
    };
    let mut sn = SpanSnap::default();
    if let Some(sp) = s {
        if !sp.visible.load(Ordering::Acquire) {
            let dv = sp.dirty.load(Ordering::SeqCst);
            let dt = (dv & 0xFFFF) as u16;
            if dt != 0 && (me == 0 || dt != me) {
                flags = MN_D3D_ARG_HANDOFF;
            }
            if flags == MN_D3D_ARG_HANDOFF {
                sn = snapshot_span(Some(sp));
            }
        }
    }
    let mut p = MnD3dPCopyDescriptorsSimple {
        self_: this as usize as u64,
        ret: 0,
        descriptor_count: count,
        dst_descriptor_range_offset: Align8Bytes((dst as u64).to_ne_bytes()),
        src_descriptor_range_offset: Align8Bytes((src as u64).to_ne_bytes()),
        descriptor_heap_type: heap_type,
    };
    cb_d3d_call(call_id, flags, (&raw mut p).cast());
    if flags == MN_D3D_ARG_HANDOFF {
        finish_handoff_snap(sn);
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

fn clear_uav_begin_with(cpu_ptr: u64, out_snap: *mut MnSpanSnap, flags_mode: u32, me: u16) -> u8 {
    let s = span_of(cpu_ptr, 1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let prev = extra_record_flags();
    if let Some(sp) = s {
        if !sp.visible.load(Ordering::Acquire)
            && flags_mode != MN_D3D_ARG_HANDOFF
            && me != 0
            && try_claim_cpu_span(sp, me)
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
    let sn = snapshot_span(s);
    EXTRA_RECORD_FLAGS.with(|c| c.set(MN_D3D_ARG_HANDOFF));
    if !out_snap.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `out_snap` is writable.
        unsafe {
            *out_snap = MnSpanSnap {
                span: sn.s.map_or(ptr::null(), |x| ptr::from_ref(x).cast()),
                dirty: sn.dirty,
                inflight: sn.inflight,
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
/// releasing the span claim or CAS-clearing the dirty writer tag.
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
    if claimed != 0 {
        if !sn.span.is_null() {
            // SAFETY: [Category 3/4 — Dereference] `sn.span` points into static `SPANS`.
            let sp = unsafe { &*sn.span.cast::<HeapSpan>() };
            sp.inflight.fetch_sub(1, Ordering::SeqCst);
        }
    } else if !sn.span.is_null() {
        // SAFETY: [Category 3/4 — Dereference] `sn.span` points into static `SPANS`.
        let sp = unsafe { &*sn.span.cast::<HeapSpan>() };
        finish_handoff_snap(SpanSnap {
            s: Some(sp),
            dirty: sn.dirty,
            inflight: sn.inflight,
        });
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
        assert_eq!(cpu_span.dirty.load(Ordering::SeqCst) & 0xFFFF, 1);
        assert_eq!(cpu_span.inflight.load(Ordering::SeqCst), 0);

        // Thread 2 writes into the same CPU heap -> forces HANDOFF and CAS-resets dirty to 0.
        call_descriptor_write_with(
            122,
            0x1_0040,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert_eq!(cpu_span.dirty.load(Ordering::SeqCst), 0);

        // Now Thread 2 can resume async writes into the clean CPU heap.
        call_descriptor_write_with(
            122,
            0x1_0040,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut dummy_param).cast(),
            0,
            2,
        );
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);
        assert_eq!(cpu_span.dirty.load(Ordering::SeqCst) & 0xFFFF, 2);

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

        // Cross-thread CopyDescriptorsSimple by thread 3 triggers HANDOFF and cleans dirty.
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
        assert_eq!(cpu_span.dirty.load(Ordering::SeqCst), 0);

        // ClearUAV begin/end claims CPU span for same thread and restores extra_record_flags.
        let mut snap = MnSpanSnap::default();
        let claimed = clear_uav_begin_with(0x1_0000, &raw mut snap, MN_D3D_ARG_SYNC, 5);
        assert_eq!(claimed, 1);
        assert_eq!(extra_record_flags(), MN_D3D_ARG_SYNC);
        unsafe { mn_proxy_clear_uav_end(&raw const snap, claimed) };
        assert_eq!(extra_record_flags(), 0);
        assert_eq!(cpu_span.inflight.load(Ordering::SeqCst), 0);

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
        SPANS[1].inflight.store(1, Ordering::Release);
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

        SPANS[1].inflight.store(0, Ordering::Release);
        unsafe {
            assert_eq!(mn_proxy_release(heap2), 0);
        }
    }
}
