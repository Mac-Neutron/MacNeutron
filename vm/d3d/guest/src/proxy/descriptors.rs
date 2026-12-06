//! Descriptor heap span tracking, CAS async vs handoff routing, and UAV clear flag scoping.

use core::cell::Cell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
static SPANS_LOCK: Mutex<()> = Mutex::new(());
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

/// Finds the newest registered heap span containing `[h, h + (count - 1) * inc]`.
pub(crate) fn span_of(h: u64, count: u64, heap_type: u32) -> Option<&'static HeapSpan> {
    let inc = if heap_type < 4 {
        INCS[heap_type as usize].load(Ordering::Acquire)
    } else {
        0
    };
    if inc == 0 || count == 0 {
        return None;
    }
    let mut i = NSPANS.load(Ordering::Acquire) as usize;
    while i > 0 {
        i -= 1;
        let sp = &SPANS[i];
        let start = sp.start.load(Ordering::Relaxed);
        let end = sp.end.load(Ordering::Relaxed);
        if h >= start && h < end {
            let span_end = (count - 1)
                .checked_mul(u64::from(inc))
                .and_then(|off| h.checked_add(off));
            return match span_end {
                Some(last) if last < end => Some(sp),
                _ => None,
            };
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
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard.heap_start != 0 {
        // SAFETY: [Category 3/6 — Dereference] `ret_ptr` is non-null and writable.
        unsafe { *ret_ptr = guard.heap_start as usize };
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
    if start_ptr != 0 && resolved_inc != 0 {
        if let Some(end_ptr) = u64::from(num_descriptors)
            .checked_mul(u64::from(resolved_inc))
            .and_then(|byte_len| start_ptr.checked_add(byte_len))
        {
            let _lock = SPANS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let n = NSPANS.load(Ordering::Relaxed) as usize;
            if n < MAX_SPANS {
                SPANS[n].start.store(start_ptr, Ordering::Relaxed);
                SPANS[n].end.store(end_ptr, Ordering::Relaxed);
                SPANS[n].visible.store(
                    (heap_flags & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE) != 0,
                    Ordering::Relaxed,
                );
                SPANS[n].inflight.store(0, Ordering::Relaxed);
                SPANS[n].dirty.store(0, Ordering::Relaxed);
                NSPANS.store((n + 1) as u32, Ordering::Release);
            }
        }
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and its `MnObj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.heap_start = start_ptr;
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
    let _lock = SPANS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    NSPANS.store(0, Ordering::SeqCst);
    for inc in &INCS {
        inc.store(0, Ordering::SeqCst);
    }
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
        let heap = unsafe { mn_proxy_out(500, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        unsafe {
            mn_proxy_heap_start_record(
                heap,
                0x1_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                0,
                32,
            );
            mn_proxy_heap_start_record(
                heap,
                0x2_0000,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                16,
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                32,
            );
        }
        let mut cached_start = 0usize;
        assert_eq!(
            unsafe { mn_proxy_heap_start_cached(heap, &raw mut cached_start) },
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
            heap,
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
            heap,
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
            assert_eq!(mn_proxy_release(heap), 0);
        }
    }
}
