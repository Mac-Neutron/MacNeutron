//! Host-side memory management, emulated heaps, residency sets, and notify queues
//! (`vm/metal/wm/host/memory.m`).

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject};
use objc2::{class, define_class, msg_send, AnyThread, ClassType, DefinedClass, Message};

use crate::ring::MN_PAGE;

use super::invoke::mn_wm_invoke;
use super::present::mn_wm_present_special;
use super::types::{
    MnNotify, MnNotifyRec, MnNotifyq, MnWmCtx, MnWmHold, MnWmState, NtStatus, ObjHandle,
    UnixcallGenericObjNoret, UnixcallMtlBufferUpdateContents, UnixcallMtlDeviceNewBuffer,
    UnixcallMtlDeviceNewHeap, UnixcallMtlHeapNewBuffer, UnixcallMtlHeapNewTexture,
    UnixcallMtlResidencySetAddAllocations, UnixcallMtlTextureReplaceRegion, WmUnixFn,
    WmtBufferInfo, WmtHeapInfo, WmtMemoryPointer, MN_HK_HEAP_EMU, MN_NOTIFY_BYTES,
    MN_NOTIFY_REGION_FREE, MN_NOTIFY_SLOTS, MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_IMPLEMENTED,
    MN_STATUS_NOT_SUPPORTED,
};

const BACKLOG_MAX: usize = 1 << 20;
const MTL_STORAGE_MODE_PRIVATE: usize = 2;
const MTL_TEXTURE_TYPE_2D_MULTISAMPLE: usize = 4;
const MTL_TEXTURE_TYPE_CUBE: usize = 5;
const MTL_TEXTURE_TYPE_CUBE_ARRAY: usize = 6;
const MTL_TEXTURE_TYPE_3D: usize = 7;
const MTL_TEXTURE_TYPE_2D_MULTISAMPLE_ARRAY: usize = 8;
const OBJC_ASSOCIATION_RETAIN_NONATOMIC: usize = 1;

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "Metal", kind = "framework")]
extern "C" {}

extern "C" {
    fn objc_setAssociatedObject(
        object: *mut AnyObject,
        key: *const c_void,
        value: *mut AnyObject,
        policy: usize,
    );
    fn objc_getAssociatedObject(object: *mut AnyObject, key: *const c_void) -> *mut AnyObject;
}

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
    fn mn_executor_notified(ctx_id: u32, blob_id: u64);

    fn mn_wm_format_block(format: u32, bytes: *mut u32, w: *mut u32, h: *mut u32) -> c_int;
    fn mn_wm_region_extent(
        format: u32,
        width: u64,
        height: u64,
        depth: u64,
        bytes_per_row: u64,
        bytes_per_image: u64,
    ) -> u64;

    fn mn_objc_try_call(
        fn_ptr: WmUnixFn,
        params: *mut c_void,
        slot: u32,
        err_status: NtStatus,
        log_err: c_int,
    ) -> NtStatus;
}

#[cfg(test)]
unsafe fn mn_executor_blob_hold(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: Unit tests delegate directly to the Rust executor module.
    unsafe { crate::executor::blob_hold(ctx_id, blob_id, offset, len, hold) }
}

#[cfg(test)]
unsafe fn mn_executor_blob_release(hold: *mut c_void) {
    // SAFETY: Unit tests delegate directly to the Rust executor module.
    unsafe { crate::executor::blob_release(hold) };
}

#[cfg(test)]
unsafe fn mn_executor_notified(ctx_id: u32, blob_id: u64) {
    crate::executor::notified(ctx_id, blob_id);
}

#[cfg(test)]
unsafe fn mn_wm_format_block(format: u32, bytes: *mut u32, w: *mut u32, h: *mut u32) -> c_int {
    // Minimal test stub matching calls.c for RGBA8Unorm (70) and BC1 (130).
    let (b, bw, bh) = match format {
        70..=75 | 80..=81 => (4, 1, 1),
        130..=131 => (8, 4, 4),
        _ => return -1,
    };
    // SAFETY: Test caller passes valid pointers.
    unsafe {
        *bytes = b;
        *w = bw;
        *h = bh;
    }
    0
}

#[cfg(test)]
unsafe fn mn_wm_region_extent(
    format: u32,
    width: u64,
    height: u64,
    depth: u64,
    bytes_per_row: u64,
    bytes_per_image: u64,
) -> u64 {
    let (mut bytes, mut bw, mut bh) = (0u32, 0u32, 0u32);
    // SAFETY: Valid stack locals.
    if unsafe { mn_wm_format_block(format, &raw mut bytes, &raw mut bw, &raw mut bh) } != 0 {
        return u64::MAX;
    }
    if width == 0 || height == 0 || depth == 0 {
        return 0;
    }
    if width > u32::MAX as u64 || height > u32::MAX as u64 || depth > u32::MAX as u64 {
        return u64::MAX;
    }
    let rows = height.div_ceil(bh as u64);
    let row_bytes = width.div_ceil(bw as u64) * (bytes as u64);
    if bytes_per_row < row_bytes {
        return u64::MAX;
    }
    let image = (rows - 1) * bytes_per_row + row_bytes;
    if depth > 1 && bytes_per_image < image {
        return u64::MAX;
    }
    (depth - 1) * bytes_per_image + image
}

#[cfg(test)]
unsafe fn mn_objc_try_call(
    fn_ptr: WmUnixFn,
    params: *mut c_void,
    _slot: u32,
    _err_status: NtStatus,
    _log_err: c_int,
) -> NtStatus {
    // SAFETY: Unit tests call `fn_ptr` directly without `objc_try_call.o`.
    unsafe { fn_ptr(params) }
}

#[inline]
fn lock_mu<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
const fn storage_mode_bits(options: u64) -> u64 {
    options & 0xf0
}

#[inline]
const fn pages(n: u64) -> Option<u64> {
    let page = MN_PAGE as u64;
    match n.checked_add(page - 1) {
        Some(v) => Some((v / page) * page),
        None => None,
    }
}

// ---- Notify queues ----

struct NotifyqImpl {
    refs: AtomicI32,
    ctx_id: u32,
    blob_id: u64,
    n: *mut MnNotify,
    hold: *mut c_void,
    backlog: Mutex<Vec<MnNotifyRec>>,
}

// SAFETY: `NotifyqImpl` synchronizes `backlog` via `Mutex` and `refs` via `AtomicI32`;
// `n` points to a guest notify blob held via `hold` until last reference drops.
unsafe impl Send for NotifyqImpl {}
// SAFETY: Shared across listener/host threads via atomics and mutex.
unsafe impl Sync for NotifyqImpl {}

static NOTIFY_LOCK: Mutex<()> = Mutex::new(());

/// Releases a reference to `q`, freeing it and dropping its blob hold on the last reference.
///
/// # Safety
/// `q` must be null or a valid pointer returned by `mn_notifyq_new`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_notifyq_put(q: *mut MnNotifyq) {
    if q.is_null() {
        return;
    }
    let qi = q.cast::<NotifyqImpl>();
    // SAFETY: Caller passes a live `NotifyqImpl` reference.
    if unsafe { (*qi).refs.fetch_sub(1, Ordering::SeqCst) } != 1 {
        return;
    }
    // SAFETY: Refcount reached zero; exclusive ownership to drop and release blob hold.
    let boxed = unsafe { Box::from_raw(qi) };
    // SAFETY: `boxed.hold` came from `mn_executor_blob_hold`.
    unsafe { mn_executor_blob_release(boxed.hold) };
}

fn q_get(c: *mut MnWmCtx) -> *mut MnNotifyq {
    if c.is_null() {
        return ptr::null_mut();
    }
    let _guard = lock_mu(&NOTIFY_LOCK);
    // SAFETY: `c` is a valid context pointer; `NOTIFY_LOCK` serializes attach/end/get.
    let q = unsafe { (*c).notify.load(Ordering::Relaxed) };
    if !q.is_null() {
        // SAFETY: `q` is kept alive by `c`'s reference while `NOTIFY_LOCK` is held.
        unsafe {
            (*q.cast::<NotifyqImpl>())
                .refs
                .fetch_add(1, Ordering::SeqCst)
        };
    }
    q
}

/// # Safety
/// `n` must point to a valid `MnNotify` blob while the queue is held.
unsafe fn q_write(n: *mut MnNotify, r: MnNotifyRec) -> bool {
    // SAFETY: `n` points to a valid held `MnNotify` mapping.
    let nref = unsafe { &*n };
    let head = nref.head.load(Ordering::Relaxed);
    let tail = nref.tail.load(Ordering::Acquire);
    if head.wrapping_sub(tail) >= MN_NOTIFY_SLOTS as u64 {
        return false;
    }
    let idx = (head % (MN_NOTIFY_SLOTS as u64)) as usize;
    // SAFETY: `idx < MN_NOTIFY_SLOTS`, and `head` is serialized by `qi.backlog` mutex.
    unsafe { ptr::write((&raw mut (*n).recs[idx]), r) };
    nref.head.store(head.wrapping_add(1), Ordering::Release);
    true
}

/// Appends a notify record to `q` (or its backlog if full) and wakes any guest waiter.
///
/// # Safety
/// `q` must be null or a valid pointer returned by `mn_notifyq_new`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_notifyq_post(q: *mut MnNotifyq, msg_type: u32, value: u64) {
    if q.is_null() {
        return;
    }
    // SAFETY: Caller passes a live `NotifyqImpl`.
    let qi = unsafe { &*q.cast::<NotifyqImpl>() };
    {
        let mut backlog = lock_mu(&qi.backlog);
        let mut i = 0usize;
        // SAFETY: `qi.n` is held while `qi` is alive.
        while i < backlog.len() && unsafe { q_write(qi.n, backlog[i]) } {
            i += 1;
        }
        if i > 0 {
            backlog.drain(..i);
        }
        let rec = MnNotifyRec {
            msg_type,
            reserved: 0,
            value,
        };
        // SAFETY: `qi.n` is held while `qi` is alive.
        if !backlog.is_empty() || !unsafe { q_write(qi.n, rec) } {
            if backlog.len() < BACKLOG_MAX {
                backlog.push(rec);
            } else {
                eprintln!("mn-winemetal: notify queue full, a record lost");
            }
        }
    }
    // SAFETY: Calls executor notification hook for `(ctx_id, blob_id)`.
    unsafe { mn_executor_notified(qi.ctx_id, qi.blob_id) };
}

/// Allocates a new refcounted notify queue over `blob_id` in context `c` (refs = 1).
///
/// # Safety
/// `c` must point to a valid `MnWmCtx`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_notifyq_new(c: *mut MnWmCtx, blob_id: u64) -> *mut MnNotifyq {
    if c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `c` is valid per caller.
    let ctx_id = unsafe { (*c).ctx_id };
    let mut hold = ptr::null_mut();
    // SAFETY: Holds `[0, MN_NOTIFY_BYTES)` of `blob_id`.
    let n =
        unsafe { mn_executor_blob_hold(ctx_id, blob_id, 0, MN_NOTIFY_BYTES as u64, &raw mut hold) }
            .cast::<MnNotify>();
    if n.is_null() {
        return ptr::null_mut();
    }
    let qi = Box::new(NotifyqImpl {
        refs: AtomicI32::new(1),
        ctx_id,
        blob_id,
        n,
        hold,
        backlog: Mutex::new(Vec::new()),
    });
    Box::into_raw(qi).cast::<MnNotifyq>()
}

/// Attaches `blob_id` as context `c`'s region-free notify queue.
///
/// # Safety
/// `c` must point to a valid `MnWmCtx`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_notify_attach(
    c: *mut MnWmCtx,
    blob_id: u64,
    listener: u64,
) -> NtStatus {
    if c.is_null() || listener != 0 {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `c` is valid.
    let q = unsafe { mn_notifyq_new(c, blob_id) };
    if q.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let old = {
        let _guard = lock_mu(&NOTIFY_LOCK);
        // SAFETY: `c` is valid and `NOTIFY_LOCK` serializes `c->notify`.
        unsafe { (*c).notify.swap(q, Ordering::SeqCst) }
    };
    // SAFETY: Releases previous queue reference if one was attached.
    unsafe { mn_notifyq_put(old) };
    0
}

/// Detaches and drops context `c`'s notify queue reference.
///
/// # Safety
/// `c` must be null or point to a valid `MnWmCtx`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_ctx_end(c: *mut MnWmCtx) {
    if c.is_null() {
        return;
    }
    let q = {
        let _guard = lock_mu(&NOTIFY_LOCK);
        // SAFETY: `c` is valid and `NOTIFY_LOCK` serializes `c->notify`.
        unsafe { (*c).notify.swap(ptr::null_mut(), Ordering::SeqCst) }
    };
    // SAFETY: Drops context's reference (live holders keep their own refs until dealloc).
    unsafe { mn_notifyq_put(q) };
}

/// Releases an unused blob hold and immediately notifies the guest that its region is free.
///
/// # Safety
/// `c` and `h` must be valid pointers (`c` may be null if no context notify queue exists).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_drop_hold(c: *mut MnWmCtx, h: *mut MnWmHold) {
    if h.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `h` points to a valid `MnWmHold`.
    let href = unsafe { &mut *h };
    if !href.hold.is_null() {
        // SAFETY: `href.hold` came from `mn_executor_blob_hold`.
        unsafe { mn_executor_blob_release(href.hold) };
    }
    let q = q_get(c);
    // SAFETY: `q` is null or a retained `MnNotifyq`.
    unsafe {
        mn_notifyq_post(q, MN_NOTIFY_REGION_FREE, href.region);
        mn_notifyq_put(q);
    }
    href.hold = ptr::null_mut();
    href.taken = 1;
}

// ---- Holders and emulated heaps ----

static HOLDER_KEY: u8 = 0;

struct SendTablePtr(usize);
static HEAPS_LOCK: Mutex<Option<SendTablePtr>> = Mutex::new(None);

struct HeapTrackState {
    sets: Vec<Retained<AnyObject>>,
    subs: Retained<AnyObject>,
}

struct MNHeapIvars {
    device: Retained<AnyObject>,
    base: *mut u8,
    size: u64,
    region: u64,
    hold: *mut c_void,
    q: *mut MnNotifyq,
    sync: Mutex<HeapTrackState>,
}

impl Drop for MNHeap {
    fn drop(&mut self) {
        {
            let guard = lock_mu(&HEAPS_LOCK);
            if let Some(ref table) = *guard {
                let heaps = table.0 as *mut AnyObject;
                if !heaps.is_null() {
                    let self_ptr: *const MNHeap = self;
                    // SAFETY: `heaps` is a valid weak `NSHashTable` protected by `HEAPS_LOCK`.
                    unsafe {
                        let _: () = msg_send![heaps, removeObject: self_ptr];
                    }
                }
            }
        }
        let iv = self.ivars();
        // SAFETY: `iv.hold` came from `mn_executor_blob_hold`, and `iv.q` is null or retained.
        unsafe {
            mn_executor_blob_release(iv.hold);
            mn_notifyq_post(iv.q, MN_NOTIFY_REGION_FREE, iv.region);
            mn_notifyq_put(iv.q);
        }
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[ivars = MNHeapIvars]
    struct MNHeap;
);

struct MNHolderIvars {
    hold: *mut c_void,
    heap: Option<Retained<MNHeap>>,
    region: u64,
    q: *mut MnNotifyq,
    sets: Mutex<Vec<Retained<AnyObject>>>,
}

impl Drop for MNHolder {
    fn drop(&mut self) {
        let iv = self.ivars();
        if !iv.hold.is_null() {
            // SAFETY: `iv.hold` came from `mn_executor_blob_hold`.
            unsafe { mn_executor_blob_release(iv.hold) };
        }
        // SAFETY: `iv.q` is null or a retained `MnNotifyq`.
        unsafe {
            mn_notifyq_post(iv.q, MN_NOTIFY_REGION_FREE, iv.region);
            mn_notifyq_put(iv.q);
        }
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[ivars = MNHolderIvars]
    struct MNHolder;
);

/// # Safety
/// `obj` must be a valid Objective-C object pointer; `heap` must be null or a valid `MNHeap` pointer.
unsafe fn hold_on(
    obj: *mut AnyObject,
    hold: *mut c_void,
    heap: Option<&MNHeap>,
    region: u64,
    c: *mut MnWmCtx,
) -> Retained<MNHolder> {
    let heap_ret = heap.map(objc2::Message::retain);
    let this = MNHolder::alloc().set_ivars(MNHolderIvars {
        hold,
        heap: heap_ret,
        region,
        q: q_get(c),
        sets: Mutex::new(Vec::new()),
    });
    // SAFETY: `super(this)` invokes `-[NSObject init]`.
    let h: Retained<MNHolder> = unsafe { msg_send![super(this), init] };
    // SAFETY: `obj` is a valid ObjC object and `HOLDER_KEY` has static storage address.
    unsafe {
        objc_setAssociatedObject(
            obj,
            (&raw const HOLDER_KEY).cast::<c_void>(),
            Retained::as_ptr(&h).cast_mut().cast::<AnyObject>(),
            OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
    }
    h
}

/// Removes an emulated-heap buffer from its tracked residency sets right before last release.
///
/// # Safety
/// `obj` must be null or a valid Objective-C object pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_will_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    // SAFETY: `obj` is a live ObjC object before `NSObject_release`.
    let raw = unsafe {
        objc_getAssociatedObject(
            obj.cast::<AnyObject>(),
            (&raw const HOLDER_KEY).cast::<c_void>(),
        )
    };
    if raw.is_null() {
        return;
    }
    // SAFETY: `raw` is an `MNHolder` retained via `OBJC_ASSOCIATION_RETAIN_NONATOMIC`.
    let holder = unsafe { &*(raw.cast::<MNHolder>()) };
    let Some(ref heap) = holder.ivars().heap else {
        return;
    };
    let sets: Vec<Retained<AnyObject>> = {
        let _heap_guard = lock_mu(&heap.ivars().sync);
        let mut hsets = lock_mu(&holder.ivars().sets);
        core::mem::take(&mut *hsets)
    };
    for set in sets {
        // SAFETY: `set` is a valid `id<MTLResidencySet>` and `obj` is a valid `id<MTLAllocation>`.
        unsafe {
            let _: () = msg_send![&*set, removeAllocation: obj.cast::<AnyObject>()];
            let _: () = msg_send![&*set, commit];
        }
    }
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 18.
unsafe fn new_buffer(k: *mut MnWmState) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallMtlDeviceNewBuffer>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` points to `UnixcallMtlDeviceNewBuffer`.
    let info = unsafe { (*a).info.ptr.cast::<WmtBufferInfo>() };
    let x = if state.nholds != 0 {
        Some(&mut state.holds[0])
    } else {
        None
    };
    if x.is_none() || info.is_null() {
        // SAFETY: Metal's own memory path.
        return unsafe { mn_wm_invoke(18, a.cast::<c_void>()) };
    }
    let Some(x) = x else {
        return MN_STATUS_INVALID_PARAMETER;
    };
    // SAFETY: `info` was verified non-null.
    let info_ref = unsafe { &mut *info };
    let st = storage_mode_bits(info_ref.options);
    if st == 32 || st == 48 || x.ptr.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let Some(rounded) = pages(info_ref.length) else {
        return MN_STATUS_INVALID_PARAMETER;
    };
    let length = info_ref.length;
    info_ref.length = rounded;
    // SAFETY: `a` is valid for slot 18.
    let s = unsafe { mn_wm_invoke(18, a.cast::<c_void>()) };
    info_ref.length = length;
    // SAFETY: `a` is valid for slot 18.
    let ret = unsafe { (*a).ret };
    if s == 0 && ret != 0 {
        // SAFETY: `ret` is a newly created `id<MTLBuffer>`.
        unsafe {
            let _holder = hold_on(
                ret as usize as *mut AnyObject,
                x.hold,
                None,
                x.region,
                state.c,
            );
        }
        x.taken = 1;
    }
    s
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 138.
unsafe fn new_heap(k: *mut MnWmState) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallMtlDeviceNewHeap>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let x = state.prefix_hold;
    if x.is_null() {
        // SAFETY: Private heap goes directly to winemetal.
        return unsafe { mn_wm_invoke(138, a.cast::<c_void>()) };
    }
    // SAFETY: `a` and `x` are non-null.
    let (info, x_ref, dev_raw) = unsafe {
        (
            (*a).info.ptr.cast::<WmtHeapInfo>(),
            &mut *x,
            (*a).device as usize as *mut AnyObject,
        )
    };
    if info.is_null()
        || x_ref.ptr.is_null()
        || unsafe { (*info).size } > x_ref.len
        || dev_raw.is_null()
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `dev_raw` is a valid `id<MTLDevice>`; `NSHashTable weakObjectsHashTable` returns an autoreleased table.
    let (dev_ret, subs_ret): (Retained<AnyObject>, Retained<AnyObject>) = unsafe {
        let d = (&*dev_raw).retain();
        let subs: Retained<AnyObject> = msg_send![class!(NSHashTable), weakObjectsHashTable];
        (d, subs)
    };
    let this = MNHeap::alloc().set_ivars(MNHeapIvars {
        device: dev_ret,
        base: x_ref.ptr,
        size: x_ref.len,
        region: x_ref.region,
        hold: x_ref.hold,
        q: q_get(state.c),
        sync: Mutex::new(HeapTrackState {
            sets: Vec::new(),
            subs: subs_ret,
        }),
    });
    // SAFETY: `super(this)` invokes `-[NSObject init]`.
    let h: Retained<MNHeap> = unsafe { msg_send![super(this), init] };
    x_ref.taken = 1;
    {
        let mut guard = lock_mu(&HEAPS_LOCK);
        if guard.is_none() {
            // SAFETY: Allocates and retains a weak `NSHashTable` for all emulated heaps.
            let tbl: Retained<AnyObject> =
                unsafe { msg_send![class!(NSHashTable), weakObjectsHashTable] };
            *guard = Some(SendTablePtr(Retained::into_raw(tbl) as usize));
        }
        if let Some(ref table) = *guard {
            let tbl_ptr = table.0 as *mut AnyObject;
            // SAFETY: `tbl_ptr` is a valid `NSHashTable` protected by `HEAPS_LOCK`.
            unsafe {
                let _: () = msg_send![tbl_ptr, addObject: &*h];
            }
        }
    }
    let h_raw = Retained::into_raw(h);
    // SAFETY: `a` is valid.
    unsafe { (*a).ret = h_raw as usize as u64 };
    state.out_kind[0] = MN_HK_HEAP_EMU.0 as u8;
    0
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 141.
unsafe fn heap_buffer(k: *mut MnWmState) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallMtlHeapNewBuffer>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let x = state.prefix_hold;
    // SAFETY: `a` is valid.
    let heap_obj = unsafe { (*a).heap } as usize as *mut AnyObject;
    let is_emulated = if heap_obj.is_null() {
        false
    } else {
        // SAFETY: `heap_obj` is a valid ObjC object translated from the handle table.
        let res: Bool = unsafe { msg_send![heap_obj, isKindOfClass: MNHeap::class()] };
        res.as_bool()
    };
    if !is_emulated {
        return if !x.is_null() {
            MN_STATUS_INVALID_PARAMETER
        } else {
            // SAFETY: Real Metal heap goes directly to winemetal.
            unsafe { mn_wm_invoke(141, a.cast::<c_void>()) }
        };
    }
    if x.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `heap_obj` was verified to be an `MNHeap`, `x` and `a` are non-null.
    let (h, x_ref, info, off) = unsafe {
        (
            &*(heap_obj.cast::<MNHeap>()),
            &mut *x,
            (*a).info.ptr.cast::<WmtBufferInfo>(),
            (*a).offset,
        )
    };
    if info.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `info` was verified non-null.
    let info_ref = unsafe { &mut *info };
    let Some(span) = pages(info_ref.length) else {
        return MN_STATUS_INVALID_PARAMETER;
    };
    let h_iv = h.ivars();
    if span == 0 || (off % MN_PAGE as u64) != 0 || off > h_iv.size || span > h_iv.size - off {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `off <= h_iv.size` keeps pointer arithmetic inside the mapped heap region.
    let mem_ptr = unsafe { h_iv.base.add(off as usize) }.cast::<c_void>();
    let mut bi = WmtBufferInfo {
        length: span,
        options: info_ref.options,
        memory: WmtMemoryPointer { ptr: mem_ptr },
        gpu_address: 0,
    };
    let mut nb = UnixcallMtlDeviceNewBuffer {
        device: Retained::as_ptr(&h_iv.device) as usize as u64,
        info: WmtMemoryPointer {
            ptr: (&raw mut bi).cast::<c_void>(),
        },
        ret: 0,
    };
    // SAFETY: Calls slot 18 (`MTLDevice_newBuffer`) over heap memory.
    let s = unsafe { mn_wm_invoke(18, (&raw mut nb).cast::<c_void>()) };
    let buf = nb.ret as usize as *mut AnyObject;
    if s != 0 || buf.is_null() {
        return s;
    }
    // SAFETY: `buf` is a newly created `MTLBuffer`.
    let holder = unsafe { hold_on(buf, ptr::null_mut(), Some(h), x_ref.region, state.c) };
    x_ref.taken = 1;
    {
        let h_state = lock_mu(&h_iv.sync);
        // SAFETY: `h_state.subs` is a weak `NSHashTable` and `buf` is a valid `MTLBuffer`.
        unsafe {
            let _: () = msg_send![&*h_state.subs, addObject: buf];
        }
        {
            let mut hsets = lock_mu(&holder.ivars().sets);
            *hsets = h_state.sets.clone();
        }
        for set in &h_state.sets {
            // SAFETY: `set` is a valid `id<MTLResidencySet>` and `buf` is an `id<MTLAllocation>`.
            unsafe {
                let _: () = msg_send![&**set, addAllocation: buf];
                let _: () = msg_send![&**set, commit];
            }
        }
    }
    drop(holder);
    // SAFETY: `a` is valid.
    unsafe { (*a).ret = nb.ret };
    info_ref.gpu_address = bi.gpu_address;
    info_ref.memory = bi.memory;
    0
}

unsafe fn track_set(buf: *mut AnyObject, set: *mut AnyObject, add: bool) {
    if buf.is_null() || set.is_null() {
        return;
    }
    // SAFETY: `buf` is a live ObjC object.
    let raw = unsafe { objc_getAssociatedObject(buf, (&raw const HOLDER_KEY).cast::<c_void>()) };
    if raw.is_null() {
        return;
    }
    // SAFETY: `raw` is an `MNHolder`.
    let holder = unsafe { &*(raw.cast::<MNHolder>()) };
    let mut hsets = lock_mu(&holder.ivars().sets);
    if add {
        if !hsets.iter().any(|s| ptr::eq(Retained::as_ptr(s), set)) {
            // SAFETY: `set` is a live `id<MTLResidencySet>`.
            hsets.push(unsafe { (&*set).retain() });
        }
    } else {
        hsets.retain(|s| !ptr::eq(Retained::as_ptr(s), set));
    }
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 133 or 134.
unsafe fn residency(k: *mut MnWmState, add: bool) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallMtlResidencySetAddAllocations>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    let (set, v, count) = unsafe {
        (
            (*a).set as usize as *mut AnyObject,
            (*a).allocations.ptr.cast::<ObjHandle>().cast_mut(),
            (*a).count,
        )
    };
    let mut kept = 0u64;
    if !v.is_null() {
        for i in 0..count {
            // SAFETY: `i < count` within `allocations`.
            let handle_val = unsafe { *v.add(i as usize) };
            let o = handle_val as usize as *mut AnyObject;
            if o.is_null() {
                continue;
            }
            // SAFETY: `o` is a live ObjC object translated from the handle table.
            let is_heap: Bool = unsafe { msg_send![o, isKindOfClass: MNHeap::class()] };
            if !is_heap.as_bool() {
                // SAFETY: `kept <= i < count`.
                unsafe { *v.add(kept as usize) = handle_val };
                kept += 1;
                continue;
            }
            // SAFETY: `o` was verified to be an `MNHeap`.
            let h = unsafe { &*(o.cast::<MNHeap>()) };
            let mut h_state = lock_mu(&h.ivars().sync);
            if !set.is_null() {
                if add {
                    if !h_state
                        .sets
                        .iter()
                        .any(|s| ptr::eq(Retained::as_ptr(s), set))
                    {
                        // SAFETY: `set` is a valid `id<MTLResidencySet>`.
                        h_state.sets.push(unsafe { (&*set).retain() });
                    }
                } else {
                    h_state.sets.retain(|s| !ptr::eq(Retained::as_ptr(s), set));
                }
            }
            // SAFETY: `h_state.subs` is a weak `NSHashTable`; `allObjects` gives a safe snapshot.
            let subs_all: Retained<AnyObject> = unsafe { msg_send![&*h_state.subs, allObjects] };
            // SAFETY: `subs_all` is an `NSArray`.
            let nsubs: usize = unsafe { msg_send![&*subs_all, count] };
            for j in 0..nsubs {
                // SAFETY: `j < nsubs`.
                let buf: *mut AnyObject = unsafe { msg_send![&*subs_all, objectAtIndex: j] };
                if !set.is_null() {
                    // SAFETY: `set` and `buf` are valid Metal objects.
                    unsafe {
                        if add {
                            let _: () = msg_send![set, addAllocation: buf];
                        } else {
                            let _: () = msg_send![set, removeAllocation: buf];
                        }
                        track_set(buf, set, add);
                    }
                }
            }
        }
    }
    // SAFETY: `a` is valid.
    unsafe { (*a).count = kept };
    if kept != 0 && !set.is_null() {
        // SAFETY: Passes filtered allocations to winemetal.
        unsafe { mn_wm_invoke(state.slot, a.cast::<c_void>()) }
    } else {
        0
    }
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 135.
unsafe fn residency_clear(k: *mut MnWmState) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &*k };
    let a = state.p.cast::<UnixcallGenericObjNoret>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    let set = unsafe { (*a).handle } as usize as *mut AnyObject;
    let all: Option<Retained<AnyObject>> = {
        let guard = lock_mu(&HEAPS_LOCK);
        guard.as_ref().map(|t| {
            let tbl = t.0 as *mut AnyObject;
            // SAFETY: `tbl` is a valid `NSHashTable` protected by `HEAPS_LOCK`.
            unsafe { msg_send![tbl, allObjects] }
        })
    };
    if let Some(arr) = all {
        // SAFETY: `arr` is an `NSArray` of retained `MNHeap` instances.
        let count: usize = unsafe { msg_send![&*arr, count] };
        for i in 0..count {
            // SAFETY: `i < count`.
            let h_ptr: *mut MNHeap = unsafe { msg_send![&*arr, objectAtIndex: i] };
            if h_ptr.is_null() {
                continue;
            }
            // SAFETY: `h_ptr` is retained by `arr`.
            let h = unsafe { &*h_ptr };
            let mut h_state = lock_mu(&h.ivars().sync);
            h_state.sets.retain(|s| !ptr::eq(Retained::as_ptr(s), set));
            // SAFETY: `h_state.subs` is an `NSHashTable`.
            let subs_all: Retained<AnyObject> = unsafe { msg_send![&*h_state.subs, allObjects] };
            // SAFETY: `subs_all` is an `NSArray`.
            let nsubs: usize = unsafe { msg_send![&*subs_all, count] };
            for j in 0..nsubs {
                // SAFETY: `j < nsubs`.
                let buf: *mut AnyObject = unsafe { msg_send![&*subs_all, objectAtIndex: j] };
                // SAFETY: `buf` and `set` are valid ObjC objects.
                unsafe { track_set(buf, set, false) };
            }
        }
    }
    // SAFETY: Invokes slot 135 (`MTLResidencySet_removeAllAllocations`).
    unsafe { mn_wm_invoke(135, a.cast::<c_void>()) }
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 107.
unsafe fn update_contents(k: *mut MnWmState) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let a = unsafe { (*k).p.cast::<UnixcallMtlBufferUpdateContents>() };
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    let aref = unsafe { &*a };
    let b = aref.buffer as usize as *mut AnyObject;
    if b.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `b` is a valid `id<MTLBuffer>`.
    let (storage_mode, buf_len): (usize, u64) =
        unsafe { (msg_send![b, storageMode], msg_send![b, length]) };
    if storage_mode == MTL_STORAGE_MODE_PRIVATE
        || aref.offset > buf_len
        || aref.length > buf_len - aref.offset
        || (aref.length != 0 && aref.data.ptr.is_null())
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Bounds verified; invoke slot 107.
    unsafe { mn_wm_invoke(107, a.cast::<c_void>()) }
}

/// # Safety
/// `k` must point to a valid `MnWmState` for slot 45 or 145.
unsafe fn texture_data(k: *mut MnWmState) -> NtStatus {
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallMtlTextureReplaceRegion>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    let aref = unsafe { &mut *a };
    let t = aref.texture as usize as *mut AnyObject;
    if t.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `t` is a valid `id<MTLTexture>`.
    let (storage_mode, fmt_usize): (usize, usize) =
        unsafe { (msg_send![t, storageMode], msg_send![t, pixelFormat]) };
    if storage_mode == MTL_STORAGE_MODE_PRIVATE {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let fmt = fmt_usize as u32;
    let mut bytes = 0u32;
    let mut bw = 0u32;
    let mut bh = 0u32;
    // SAFETY: `calls.c` format helpers read valid pointers.
    let ext = unsafe {
        mn_wm_region_extent(
            fmt,
            aref.size.width,
            aref.size.height,
            aref.size.depth,
            aref.bytes_per_row,
            aref.bytes_per_image,
        )
    };
    // SAFETY: `bytes`, `bw`, `bh` are valid stack pointers.
    let blk_err = unsafe { mn_wm_format_block(fmt, &raw mut bytes, &raw mut bw, &raw mut bh) };
    if ext == u64::MAX
        || ext != state.data_len as u64
        || (ext != 0 && state.data.is_null())
        || blk_err != 0
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    if ext == 0 {
        return 0;
    }
    // SAFETY: `t` is a valid `id<MTLTexture>`.
    let (tex_type, mip_count, width, height, depth, array_len): (
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
    ) = unsafe {
        (
            msg_send![t, textureType],
            msg_send![t, mipmapLevelCount],
            msg_send![t, width],
            msg_send![t, height],
            msg_send![t, depth],
            msg_send![t, arrayLength],
        )
    };
    if tex_type == MTL_TEXTURE_TYPE_2D_MULTISAMPLE
        || tex_type == MTL_TEXTURE_TYPE_2D_MULTISAMPLE_ARRAY
        || aref.level >= mip_count as u64
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let lvl = aref.level as u32;
    let lw = (width as u64).checked_shr(lvl).unwrap_or(0).max(1);
    let lh = (height as u64).checked_shr(lvl).unwrap_or(0).max(1);
    let ld = if tex_type == MTL_TEXTURE_TYPE_3D {
        (depth as u64).checked_shr(lvl).unwrap_or(0).max(1)
    } else {
        1
    };
    let slices = if tex_type == MTL_TEXTURE_TYPE_3D {
        1
    } else {
        (array_len as u64)
            * if tex_type == MTL_TEXTURE_TYPE_CUBE || tex_type == MTL_TEXTURE_TYPE_CUBE_ARRAY {
                6
            } else {
                1
            }
    };
    if aref.slice >= slices
        || aref.origin.x > lw
        || aref.size.width > lw - aref.origin.x
        || aref.origin.y > lh
        || aref.size.height > lh - aref.origin.y
        || aref.origin.z > ld
        || aref.size.depth > ld - aref.origin.z
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let bw64 = bw as u64;
    let bh64 = bh as u64;
    if (aref.origin.x % bw64) != 0
        || (aref.origin.y % bh64) != 0
        || ((aref.size.width % bw64) != 0 && aref.origin.x + aref.size.width != lw)
        || ((aref.size.height % bh64) != 0 && aref.origin.y + aref.size.height != lh)
    {
        return MN_STATUS_INVALID_PARAMETER;
    }
    aref.data.ptr = state.data.cast::<c_void>();
    // SAFETY: Bounds verified; invoke slot 45 or 145.
    unsafe { mn_wm_invoke(state.slot, a.cast::<c_void>()) }
}

unsafe extern "C-unwind" fn special_inner(raw: *mut c_void) -> NtStatus {
    let k = raw.cast::<MnWmState>();
    // SAFETY: `k` was validated non-null by `mn_wm_special`.
    let slot = unsafe { (*k).slot };
    // SAFETY: Dispatches to the matching special slot handler; all pointers validated per slot.
    unsafe {
        match slot {
            18 => new_buffer(k),
            138 => new_heap(k),
            141 => heap_buffer(k),
            142 => {
                let p = (*k).p.cast::<UnixcallMtlHeapNewTexture>();
                if p.is_null() {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                let heap_obj = (*p).heap as usize as *mut AnyObject;
                let is_emu = !heap_obj.is_null() && {
                    let b: Bool = msg_send![heap_obj, isKindOfClass: MNHeap::class()];
                    b.as_bool()
                };
                if is_emu {
                    MN_STATUS_NOT_SUPPORTED
                } else {
                    mn_wm_invoke(142, p.cast::<c_void>())
                }
            }
            133 | 134 => residency(k, slot == 133),
            135 => residency_clear(k),
            107 => update_contents(k),
            45 | 145 => texture_data(k),
            36..=38 => super::cmdlist::mn_wm_encode(k),
            104 | 108 | 109 | 110 | 146 => super::events::mn_wm_listener_special(k),
            47 | 48 | 71 | 73 | 160 => mn_wm_present_special(k),
            91 => super::slots::mn_wm_enumerate(k),
            98 => super::slots::mn_wm_constants(k),
            54 | 112 | 113 | 115 | 117 | 119 => super::slots::mn_wm_paths(k),
            74..=88 => super::slots::mn_wm_sm50(k),
            _ => MN_STATUS_NOT_IMPLEMENTED,
        }
    }
}

/// Executes a special winemetal slot on the host, catching Objective-C exceptions.
///
/// # Safety
/// `k` must point to a valid `MnWmState` prepared by the marshaller.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_special(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `k` is non-null.
    let slot = unsafe { (*k).slot };
    // SAFETY: `mn_objc_try_call` runs `special_inner(k)` inside `@try / @catch`.
    unsafe {
        mn_objc_try_call(
            special_inner,
            k.cast::<c_void>(),
            slot,
            MN_STATUS_INVALID_PARAMETER,
            1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::MN_RING_BLOB_BYTES;
    use core::sync::atomic::AtomicU64;

    #[test]
    fn notifyq_attach_post_backlog_and_drop_hold() {
        let _guard = super::super::tests::test_lock();
        // Allocate a real mmap blob and register it in executor for `mn_notifyq_new`.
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

        static TEST_OPS: core::sync::atomic::AtomicPtr<crate::executor::MnDxmtOps> =
            core::sync::atomic::AtomicPtr::new(ptr::null_mut());
        unsafe extern "C" fn set_ops(o: *const crate::executor::MnDxmtOps) {
            TEST_OPS.store(o.cast_mut(), Ordering::SeqCst);
        }
        unsafe extern "C" fn fence_done(_c: u32, _r: u32, _f: u64) {}

        // SAFETY: Mock dxmt callbacks for notify queue blob test.
        unsafe {
            crate::executor::start_with_dxmt(None, ptr::null(), set_ops, fence_done);
            let ops = &*TEST_OPS.load(Ordering::SeqCst);
            ops.context_create.unwrap()(ops.ctx, 99);
            ops.blob_created.unwrap()(ops.ctx, 99, 501, p, MN_RING_BLOB_BYTES as u64);
        }

        let mut ctx = MnWmCtx {
            ctx_id: 99,
            ht: ptr::null_mut(),
            failures: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            notify: core::sync::atomic::AtomicPtr::new(ptr::null_mut()),
            d3d_removed: core::sync::atomic::AtomicU32::new(0),
            refused_said: core::sync::atomic::AtomicU32::new(0),
            nil_present_logs: core::sync::atomic::AtomicU32::new(0),
        };

        // listener != 0 is refused.
        // SAFETY: Valid `ctx` pointer.
        assert_eq!(
            unsafe { mn_wm_notify_attach(&raw mut ctx, 501, 1) },
            MN_STATUS_INVALID_PARAMETER
        );
        // Attach succeeds.
        // SAFETY: Valid `ctx` pointer and registered `blob_id = 501`.
        assert_eq!(unsafe { mn_wm_notify_attach(&raw mut ctx, 501, 0) }, 0);

        let mut hold = MnWmHold {
            hold: ptr::null_mut(),
            ptr: ptr::null_mut(),
            blob: 0,
            offset: 0,
            len: 0,
            region: 0xdead_beef,
            taken: 0,
        };
        // SAFETY: `ctx` and `hold` are valid.
        unsafe { mn_wm_drop_hold(&raw mut ctx, &raw mut hold) };
        assert_eq!(hold.taken, 1);

        // SAFETY: `p` holds `MnNotify` at offset 0.
        let n = unsafe { &*p.cast::<MnNotify>() };
        assert_eq!(n.head.load(Ordering::Acquire), 1);
        assert_eq!(n.recs[0].msg_type, MN_NOTIFY_REGION_FREE);
        assert_eq!(n.recs[0].value, 0xdead_beef);

        // Overflow into backlog, then drain on next post after advancing tail.
        let q = ctx.notify.load(Ordering::Relaxed);
        for i in 1..=(MN_NOTIFY_SLOTS + 3) {
            // SAFETY: `q` is retained by `ctx`.
            unsafe { mn_notifyq_post(q, MN_NOTIFY_REGION_FREE, i as u64) };
        }
        assert_eq!(n.head.load(Ordering::Acquire), MN_NOTIFY_SLOTS as u64);
        n.tail.store(10, Ordering::Release);
        // SAFETY: `q` is retained by `ctx`.
        unsafe { mn_notifyq_post(q, MN_NOTIFY_REGION_FREE, 9999) };
        assert_eq!(n.head.load(Ordering::Acquire), MN_NOTIFY_SLOTS as u64 + 5);

        // SAFETY: Cleanup context and blob.
        unsafe {
            mn_wm_ctx_end(&raw mut ctx);
            let ops = &*TEST_OPS.load(Ordering::SeqCst);
            ops.context_destroy.unwrap()(ops.ctx, 99);
            ops.blob_destroyed.unwrap()(ops.ctx, 99, 501, p, MN_RING_BLOB_BYTES as u64);
        }
    }
}
