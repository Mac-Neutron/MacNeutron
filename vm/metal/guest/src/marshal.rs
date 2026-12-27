//! Guest-side record marshaller and scratch blob manager (`vm/metal/wm/marshal.c`).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, transmute};
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::cmdlist::{mn_wm_node_payload, mn_wm_nodes};
use crate::galloc::{mn_galloc, mn_ghold, mn_glookup, mn_gptr, mn_gunhold};
use crate::ghandles::{
    mn_gh_alloc, mn_gh_attach, mn_gh_attached, mn_gh_drop, mn_gh_pool_push, mn_gh_release,
    mn_gh_retain,
};
use crate::slots::{
    mn_wm_constants_emit, mn_wm_enumerate_pack, mn_wm_enumerate_unpack, mn_wm_enumerate_unwind,
    mn_wm_sm50_pack, mn_wm_sm50_unpack,
};
use crate::types::{
    mn_gh_tag, mn_gh_value, AlignU64, MnBlob, MnHandle, MnNotify, MnWmCall, MnWmField, MnWmNested,
    MnWmOut, MnWmRegion, MnWmRhdr, MnWmTables, NtStatus, UnixcallGenericObjCmdNoret,
    UnixcallGenericObjPtrNoret, UnixcallMtlDeviceNewBuffer, UnixcallMtlDeviceNewHeap,
    UnixcallMtlHeapNewBuffer, UnixcallMtlTextureReplaceRegion, WmtBufferInfo, WmtHeapInfo,
    WmtLayerProps, WmtcmdBase, MN_GH_PTR, MN_GH_REGION, MN_HK_POOL, MN_NOTIFY_BYTES, MN_RH_BLOB,
    MN_RH_INLINE, MN_RH_NONE, MN_RH_SCRATCH, MN_SP_ENUMERATE, MN_SP_LAYER, MN_SP_RELEASE,
    MN_SP_RETAIN, MN_SP_SM50, MN_STATUS_BUFFER_TOO_SMALL, MN_STATUS_INVALID_HANDLE,
    MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_SUPPORTED, MN_STATUS_UNSUCCESSFUL, WMF_ARRAY,
    WMF_BLOB_PTR, WMF_DEREF, WMF_HANDLE_IN, WMF_HANDLE_OUT, WMF_IN, WMF_INOUT, WMF_OUT, WMF_STR_IN,
    WMF_UNION, WMF_WSTR_IN, WMT_STORAGE_MEMORYLESS, WMT_STORAGE_PRIVATE,
};
#[cfg(test)]
use crate::types::{MN_SP_NONE, MN_WM_REFUSED};

const NO_SLOT: u32 = u32::MAX;
const MAX_DEPTH: i32 = 4;

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mn_wm_texture_format: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mn_wm_guest_handle: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[cfg(all(target_os = "linux", feature = "transport"))]
mod tr_api {
    pub(super) use crate::transport::{mn_blob_alloc, mn_blob_free};
}

#[cfg(all(not(test), not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::MnBlob;
    use core::ffi::c_int;
    extern "C" {
        pub(super) fn mn_blob_alloc(size: u64, b: *mut MnBlob) -> c_int;
        pub(super) fn mn_blob_free(b: *mut MnBlob) -> c_int;
    }
}

#[cfg(all(test, not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::{AlignU64, MnBlob, MN_PAGE};
    use core::ffi::c_int;
    use core::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(100);
    static FREED: AtomicU64 = AtomicU64::new(0);

    /// Test-only: how many blobs `mn_blob_free` has released since the last reset.
    pub(super) fn freed_count() -> u64 {
        FREED.load(Ordering::Relaxed)
    }
    pub(super) fn reset_freed() {
        FREED.store(0, Ordering::Relaxed);
    }

    pub(super) unsafe fn mn_blob_alloc(size: u64, b: *mut MnBlob) -> c_int {
        let sz = size.div_ceil(MN_PAGE as u64) * (MN_PAGE as u64);
        // SAFETY: Test-only zeroed allocation.
        let p = unsafe { libc::calloc(1, sz as usize) };
        if p.is_null() {
            return -libc::ENOMEM;
        }
        // SAFETY: `b` is valid.
        unsafe {
            *b = MnBlob {
                gem: 1,
                blob_id: AlignU64(NEXT_ID.fetch_add(1, Ordering::Relaxed)),
                size: AlignU64(sz),
                ptr: p,
                low: 0,
            };
        }
        0
    }

    pub(super) unsafe fn mn_blob_free(b: *mut MnBlob) -> c_int {
        FREED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `b.ptr` came from `libc::calloc` above.
        unsafe {
            libc::free((*b).ptr);
        }
        0
    }
}

#[cfg(not(test))]
mod calls_api {
    use crate::types::{MnWmCall, MnWmNested, MN_WM_SLOTS};
    extern "C" {
        static mn_wm_calls: [MnWmCall; MN_WM_SLOTS];
        static mn_wm_nested: MnWmNested;
        fn mn_wm_region_extent(
            format: u32,
            width: u64,
            height: u64,
            depth: u64,
            bytes_per_row: u64,
            bytes_per_image: u64,
        ) -> u64;
    }

    #[inline]
    pub(super) fn call_desc(slot: usize) -> &'static MnWmCall {
        // SAFETY: `mn_wm_calls` is exported by `calls.c` with `MN_WM_SLOTS` entries.
        unsafe { &mn_wm_calls[slot] }
    }

    #[inline]
    pub(super) unsafe fn nested_ptr(idx: usize) -> *const MnWmNested {
        // SAFETY: `idx` is bounded by `calls.c` descriptor tables.
        unsafe { (&raw const mn_wm_nested).add(idx) }
    }

    #[inline]
    pub(super) unsafe fn region_extent(
        format: u32,
        width: u64,
        height: u64,
        depth: u64,
        bytes_per_row: u64,
        bytes_per_image: u64,
    ) -> u64 {
        // SAFETY: Calls `calls.c`'s `mn_wm_region_extent`.
        unsafe { mn_wm_region_extent(format, width, height, depth, bytes_per_row, bytes_per_image) }
    }
}

#[cfg(test)]
mod calls_api {
    use crate::types::{
        MnWmCall, MnWmNested, MN_SP_NONE, MN_STATUS_NOT_IMPLEMENTED, MN_WM_REFUSED, MN_WM_SLOTS,
    };
    use core::ptr;

    static TEST_CALLS: [MnWmCall; MN_WM_SLOTS] = [MnWmCall {
        name: ptr::null(),
        params_size: 0,
        mode: MN_WM_REFUSED,
        special: MN_SP_NONE,
        nfields: 0,
        refuse_status: MN_STATUS_NOT_IMPLEMENTED,
        fields: ptr::null(),
        tables: ptr::null(),
    }; MN_WM_SLOTS];

    static TEST_NESTED: MnWmNested = MnWmNested {
        nfields: 0,
        fields: ptr::null(),
    };

    #[inline]
    pub(super) fn call_desc(slot: usize) -> &'static MnWmCall {
        &TEST_CALLS[slot]
    }

    #[inline]
    pub(super) unsafe fn nested_ptr(_idx: usize) -> *const MnWmNested {
        &raw const TEST_NESTED
    }

    #[inline]
    pub(super) unsafe fn region_extent(
        _format: u32,
        _width: u64,
        _height: u64,
        _depth: u64,
        _bytes_per_row: u64,
        _bytes_per_image: u64,
    ) -> u64 {
        u64::MAX
    }
}

pub(crate) fn wm_call_desc(slot: usize) -> &'static MnWmCall {
    calls_api::call_desc(slot)
}

#[inline]
const fn pad8(n: u64) -> u64 {
    (n.wrapping_add(7)) & !7u64
}

#[inline]
const fn is_ptr(kind: u8) -> bool {
    matches!(
        kind,
        WMF_IN | WMF_OUT | WMF_INOUT | WMF_STR_IN | WMF_BLOB_PTR | WMF_WSTR_IN
    )
}

#[inline]
unsafe fn ptr_read<T: Copy>(src: *const u8) -> T {
    let mut v = core::mem::MaybeUninit::<T>::uninit();
    // SAFETY: Caller guarantees `src` is readable for `size_of::<T>()` bytes.
    unsafe {
        ptr::copy_nonoverlapping(src, v.as_mut_ptr().cast::<u8>(), size_of::<T>());
        v.assume_init()
    }
}

unsafe fn wstr_len(p: *const u8) -> u64 {
    let wchar = crate::types::MN_WM_GUEST_WCHAR;
    let mut n = 0u64;
    loop {
        let mut u = 0u32;
        // SAFETY: Caller guarantees `p` is a NUL-terminated wide string in guest units.
        unsafe {
            ptr::copy_nonoverlapping(p.add(n as usize), (&raw mut u).cast::<u8>(), wchar);
        }
        if u == 0 {
            return n + wchar as u64;
        }
        n += wchar as u64;
    }
}

unsafe fn read_count(base: *const u8, f: &MnWmField) -> u64 {
    // SAFETY: Caller guarantees `base` is valid for field offsets in `f`.
    unsafe {
        let mut at = base.add(f.count_offset as usize);
        if (f.flags & WMF_DEREF) != 0 {
            at = ptr_read::<*const u8>(at);
            if at.is_null() {
                return 0;
            }
        }
        match f.count_width {
            1 => *at as u64,
            2 => ptr_read::<u16>(at) as u64,
            4 => ptr_read::<u32>(at) as u64,
            _ => ptr_read::<u64>(at),
        }
    }
}

unsafe fn region_len(base: *const u8, f: &MnWmField, ptr: *const u8) -> u64 {
    // SAFETY: Caller guarantees `base` and `ptr` are valid when `ptr` is non-null.
    unsafe {
        if f.kind == WMF_STR_IN {
            return (libc::strlen(ptr.cast::<c_char>()) as u64) + 1;
        }
        if f.kind == WMF_WSTR_IN {
            return wstr_len(ptr);
        }
        if (f.flags & WMF_ARRAY) == 0 {
            return f.size as u64;
        }
        let n = read_count(base, f);
        if f.size != 0 && n > (u32::MAX / f.size) as u64 {
            u64::MAX
        } else {
            n * (f.size as u64)
        }
    }
}

unsafe fn nested_of(t: *const MnWmTables, f: &MnWmField) -> *const MnWmNested {
    if f.nested == 0 || f.kind == WMF_UNION {
        return ptr::null();
    }
    let idx = (f.nested - 1) as usize;
    // SAFETY: `t` is valid if non-null; `idx` is 1-based index into descriptor tables.
    unsafe {
        if !t.is_null() {
            (*t).nested.add(idx)
        } else {
            calls_api::nested_ptr(idx)
        }
    }
}

unsafe fn variant_of(t: *const MnWmTables, f: &MnWmField, base: *const u8) -> *const MnWmNested {
    // SAFETY: `t` and `base` are valid per caller contract.
    unsafe {
        if t.is_null() || (*t).unions.is_null() || f.nested == 0 {
            return ptr::null();
        }
        let u = &*(*t).unions.add((f.nested - 1) as usize);
        let d = read_count(base, f);
        for i in 0..(u.nvalues as usize) {
            if *u.values.add(i) as u64 == d {
                let n = *u.nested.add(i);
                return if n != 0 {
                    (*t).nested.add((n - 1) as usize)
                } else {
                    ptr::null()
                };
            }
        }
        ptr::null()
    }
}

#[repr(C)]
struct ListenerQueue {
    blob: MnBlob,
}

/// Returns the notify queue and blob id for listener handle `h`, or `NULL`.
///
/// # Safety
/// `blob_id` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_listener_queue(h: MnHandle, blob_id: *mut u64) -> *mut MnNotify {
    let att = mn_gh_attached(h);
    if mn_gh_tag(att) != MN_GH_PTR {
        return ptr::null_mut();
    }
    let l = (mn_gh_value(att) as usize) as *const ListenerQueue;
    // SAFETY: `MN_GH_PTR` value on a listener handle is a valid `ListenerQueue`.
    unsafe {
        *blob_id = (*l).blob.blob_id.0;
        (*l).blob.ptr.cast::<MnNotify>()
    }
}

struct Scratch {
    cur: MnBlob,
    /// G1: blobs superseded by a growth, kept until `mn_wm_scratch_done`. Freeing one
    /// mid-pack would be a synchronous ring call (`mn_blob_free` -> `MN_OP_BLOB_RELEASE`)
    /// that clobbers an uncommitted direct-pack slot, so `scratch_alloc` only retires.
    retired: Vec<MnBlob>,
    used: u64,
}

impl Scratch {
    const ZERO: Self = Self {
        cur: MnBlob {
            gem: 0,
            blob_id: AlignU64(0),
            size: AlignU64(0),
            ptr: ptr::null_mut(),
            low: 0,
        },
        retired: Vec::new(),
        used: 0,
    };
}

thread_local! {
    static SCR: RefCell<Scratch> = const { RefCell::new(Scratch::ZERO) };
}

unsafe fn scratch_alloc(len: u64, blob: &mut u64, off: &mut u64) -> *mut u8 {
    // SAFETY: Manages thread-local scratch blobs via `tr_api`; `mn_blob_alloc` never
    // re-enters `SCR`, and no blob is freed while this borrow is held.
    unsafe {
        SCR.with(|cell| {
            let mut s = cell.borrow_mut();
            let mut at = (s.used.wrapping_add(63)) & !63u64;
            if s.cur.ptr.is_null() || at > s.cur.size.0 || len > s.cur.size.0 - at {
                let mut size = s.cur.size.0.saturating_mul(2);
                if size < len.saturating_add(64) {
                    size = len.saturating_add(64);
                }
                if size < (4u64 << 20) {
                    size = 4u64 << 20;
                }
                let mut b = MnBlob::default();
                if tr_api::mn_blob_alloc(size, &raw mut b) != 0 {
                    return ptr::null_mut();
                }
                // Retire (never free) the superseded blob: its region data may still be
                // referenced by the record being packed.
                if !s.cur.ptr.is_null() {
                    let old = s.cur;
                    s.retired.push(old);
                }
                s.cur = b;
                at = 0;
            }
            s.used = at + len;
            *blob = s.cur.blob_id.0;
            *off = at;
            s.cur.ptr.cast::<u8>().add(at as usize)
        })
    }
}

/// Resets thread-local scratch blob state in a forked child process.
#[unsafe(no_mangle)]
pub extern "C" fn mn_wm_forget() {
    let retired = SCR.with(|c| {
        let mut s = c.borrow_mut();
        s.cur = Scratch::ZERO.cur;
        s.used = 0;
        core::mem::take(&mut s.retired)
    });
    // The child never closes the parent's GEM handles; leak the descriptors instead.
    core::mem::forget(retired);
}

/// Marks the current thread's scratch blob allocations reusable and frees superseded blobs.
#[unsafe(no_mangle)]
pub extern "C" fn mn_wm_scratch_done() {
    let retired = SCR.with(|c| {
        let mut s = c.borrow_mut();
        s.used = 0;
        core::mem::take(&mut s.retired)
    });
    // SAFETY: Freed outside the `SCR` borrow; each blob came from `tr_api::mn_blob_alloc`,
    // and `mn_blob_free`'s ring call cannot re-enter `SCR`.
    for mut b in retired {
        unsafe {
            tr_api::mn_blob_free(&raw mut b);
        }
    }
}

/// Appends `n` bytes from `p` (padded to 8 bytes with zeroes) into record buffer `o`.
///
/// # Safety
/// `o` must be valid and `p` must have `n` readable bytes if `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_emit(o: *mut MnWmOut, p: *const c_void, n: u64) -> NtStatus {
    // SAFETY: Caller guarantees `o` and `p` are valid.
    unsafe {
        let o = &mut *o;
        if n > (o.cap - o.len) as u64 {
            return MN_STATUS_BUFFER_TOO_SMALL;
        }
        let dst = o.buf.add(o.len as usize);
        if n != 0 {
            ptr::copy_nonoverlapping(p.cast::<u8>(), dst, n as usize);
        }
        let padded = pad8(n);
        if padded > n {
            ptr::write_bytes(dst.add(n as usize), 0, (padded - n) as usize);
        }
        o.len += padded as u32;
        0
    }
}

unsafe fn emit_hdr(o: *mut MnWmOut, len: u64, how: u32) -> NtStatus {
    if len > u32::MAX as u64 {
        return MN_STATUS_BUFFER_TOO_SMALL;
    }
    let h = MnWmRhdr {
        len: len as u32,
        how,
    };
    // SAFETY: `h` is a valid stack struct.
    unsafe { mn_wm_emit(o, (&raw const h).cast(), size_of::<MnWmRhdr>() as u64) }
}

/// Emits a `MN_RH_NONE` region header.
///
/// # Safety
/// `o` must be a valid `MnWmOut`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_emit_none(o: *mut MnWmOut) -> NtStatus {
    // SAFETY: Caller guarantees `o` is valid.
    unsafe { emit_hdr(o, 0, MN_RH_NONE) }
}

unsafe fn emit_data_at(
    o: *mut MnWmOut,
    ptr: *const c_void,
    len: u64,
    kind: u8,
    copy: Option<&mut *mut u8>,
) -> NtStatus {
    if let Some(c) = copy.as_ref() {
        let _ = c;
    }
    let mut copy_slot = ptr::null_mut();
    // SAFETY: `o` and `ptr` (when non-null) are valid per caller contract.
    unsafe {
        if ptr.is_null() {
            if let Some(c) = copy {
                *c = ptr::null_mut();
            }
            return emit_hdr(o, 0, MN_RH_NONE);
        }
        let back = kind == WMF_OUT || kind == WMF_INOUT;
        let mut src: *const c_void = ptr::null();
        let o_ref = &mut *o;
        let threshold = if back {
            crate::types::MN_WM_SCRATCH_OUT
        } else {
            crate::types::MN_WM_SCRATCH_IN
        };
        if len > threshold {
            let mut v = [AlignU64(0); 2];
            let mut b_id = 0u64;
            let mut off = 0u64;
            let sp = scratch_alloc(len, &mut b_id, &mut off);
            if sp.is_null() {
                if let Some(c) = copy {
                    *c = ptr::null_mut();
                }
                return MN_STATUS_UNSUCCESSFUL;
            }
            v[0] = AlignU64(b_id);
            v[1] = AlignU64(off);
            if kind != WMF_OUT {
                ptr::copy_nonoverlapping(ptr.cast::<u8>(), sp, len as usize);
                copy_slot = sp;
            }
            o_ref.sync = 1;
            src = sp.cast();
            let s = emit_hdr(o, len, MN_RH_SCRATCH);
            if s != 0 {
                if let Some(c) = copy {
                    *c = copy_slot;
                }
                return s;
            }
            let s = mn_wm_emit(o, v.as_ptr().cast(), size_of::<[AlignU64; 2]>() as u64);
            if s != 0 {
                if let Some(c) = copy {
                    *c = copy_slot;
                }
                return s;
            }
        } else {
            let s = emit_hdr(o, len, MN_RH_INLINE);
            if s != 0 {
                if let Some(c) = copy {
                    *c = ptr::null_mut();
                }
                return s;
            }
            let at = o_ref.len;
            if kind != WMF_OUT {
                let s = mn_wm_emit(o, ptr, len);
                if s != 0 {
                    if let Some(c) = copy {
                        *c = ptr::null_mut();
                    }
                    return s;
                }
                copy_slot = o_ref.buf.add(at as usize);
            }
        }
        if let Some(c) = copy {
            *c = copy_slot;
        }
        if back {
            if (o_ref.nregions as usize) == crate::types::MN_WM_MAX_REGIONS {
                return MN_STATUS_BUFFER_TOO_SMALL;
            }
            let idx = o_ref.nregions as usize;
            o_ref.nregions += 1;
            o_ref.regions[idx].write(MnWmRegion {
                ptr: ptr.cast_mut(),
                scratch: src,
                len: len as u32,
                kind,
            });
        }
        0
    }
}

/// Emits a data region (`WMF_IN`, `WMF_OUT`, `WMF_INOUT`, `WMF_STR_IN`).
///
/// # Safety
/// `o` must be valid, and `ptr` must be valid for `len` bytes if non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_emit_data(
    o: *mut MnWmOut,
    ptr: *const c_void,
    len: u64,
    kind: u8,
) -> NtStatus {
    // SAFETY: Caller guarantees `o` and `ptr` are valid.
    unsafe { emit_data_at(o, ptr, len, kind, None) }
}

unsafe fn emit_reserve(o: *mut MnWmOut, len: u64, dst: &mut *mut u8) -> NtStatus {
    // SAFETY: `o` is valid per caller contract.
    unsafe {
        let o_ref = &mut *o;
        if len > crate::types::MN_WM_SCRATCH_IN {
            let mut v = [AlignU64(0); 2];
            let mut b_id = 0u64;
            let mut off = 0u64;
            let sp = scratch_alloc(len, &mut b_id, &mut off);
            *dst = sp;
            if sp.is_null() {
                return MN_STATUS_UNSUCCESSFUL;
            }
            v[0] = AlignU64(b_id);
            v[1] = AlignU64(off);
            o_ref.sync = 1;
            let s = emit_hdr(o, len, MN_RH_SCRATCH);
            if s != 0 {
                return s;
            }
            return mn_wm_emit(o, v.as_ptr().cast(), size_of::<[AlignU64; 2]>() as u64);
        }
        let s = emit_hdr(o, len, MN_RH_INLINE);
        if s != 0 {
            return s;
        }
        let padded = pad8(len);
        if padded > (o_ref.cap - o_ref.len) as u64 {
            return MN_STATUS_BUFFER_TOO_SMALL;
        }
        let d = o_ref.buf.add(o_ref.len as usize);
        *dst = d;
        if padded > len {
            ptr::write_bytes(d.add(len as usize), 0, (padded - len) as usize);
        }
        o_ref.len += padded as u32;
        0
    }
}

unsafe fn emit_list(slot: u32, head: *const WmtcmdBase, o: *mut MnWmOut) -> NtStatus {
    let mut ntypes = 0u32;
    // SAFETY: `mn_wm_nodes` returns a static descriptor table.
    let tab = unsafe { mn_wm_nodes(slot, &raw mut ntypes) };
    let mut count = 0u64;
    let mut nodes = 0u64;
    let mut payloads = 0u64;

    // SAFETY: Caller guarantees `head` is a valid command list.
    unsafe {
        let mut n = head;
        while !n.is_null() {
            count += 1;
            let cmd_type = (*n).cmd_type;
            if count > crate::types::MN_WM_MAX_NODES as u64
                || (cmd_type as u32) >= ntypes
                || (*tab.add(cmd_type as usize)).size == 0
            {
                return MN_STATUS_INVALID_PARAMETER;
            }
            let t = &*tab.add(cmd_type as usize);
            nodes += pad8(t.size as u64);
            payloads += pad8(mn_wm_node_payload(t, n.cast()));
            n = (*n).next.as_const_ptr().cast::<WmtcmdBase>();
        }
        if count == 0 {
            return emit_hdr(o, 0, MN_RH_NONE);
        }
        let total = 8 + nodes + payloads;
        let mut at = 8u64;
        let mut pat = 8 + nodes;
        let mut w: *mut u8 = ptr::null_mut();
        let s = emit_reserve(o, total, &mut w);
        if s != 0 {
            return s;
        }
        let c32 = count as u32;
        let zero = 0u32;
        ptr::copy_nonoverlapping((&raw const c32).cast::<u8>(), w, 4);
        ptr::copy_nonoverlapping((&raw const zero).cast::<u8>(), w.add(4), 4);

        let mut n = head;
        while !n.is_null() && count > 0 {
            count -= 1;
            let t = &*tab.add((*n).cmd_type as usize);
            let psize = pad8(t.size as u64);
            if psize > 8 + nodes - at {
                return MN_STATUS_INVALID_PARAMETER;
            }
            ptr::copy_nonoverlapping(n.cast::<u8>(), w.add(at as usize), t.size as usize);
            if psize > t.size as u64 {
                ptr::write_bytes(
                    w.add(at as usize + t.size as usize),
                    0,
                    (psize - t.size as u64) as usize,
                );
            }
            ptr::write_bytes(w.add(at as usize + 8), 0, 8);
            if t.payload != 0 {
                let len = mn_wm_node_payload(t, n.cast());
                let mut off = u64::MAX;
                let src = ptr_read::<*const u8>(n.cast::<u8>().add(t.payload as usize));
                if len != 0 {
                    let plen = pad8(len);
                    if src.is_null() || plen > total - pat {
                        return MN_STATUS_INVALID_PARAMETER;
                    }
                    ptr::copy_nonoverlapping(src, w.add(pat as usize), len as usize);
                    if plen > len {
                        ptr::write_bytes(
                            w.add(pat as usize + len as usize),
                            0,
                            (plen - len) as usize,
                        );
                    }
                    off = pat;
                    pat += plen;
                }
                ptr::copy_nonoverlapping(
                    (&raw const off).cast::<u8>(),
                    w.add(at as usize + t.payload as usize),
                    8,
                );
            }
            at += psize;
            n = (*n).next.as_const_ptr().cast::<WmtcmdBase>();
        }
        0
    }
}

unsafe fn emit_hold(o: *mut MnWmOut, len: u64, blob: u64, off: u64, region: u64) -> NtStatus {
    // SAFETY: Caller guarantees `o` is valid.
    unsafe {
        let o_ref = &mut *o;
        if (o_ref.nholds as usize) == crate::types::MN_WM_MAX_HOLDS {
            return MN_STATUS_INVALID_PARAMETER;
        }
        let v = [AlignU64(blob), AlignU64(off), AlignU64(region)];
        let s = emit_hdr(o, len, MN_RH_BLOB);
        if s != 0 {
            return s;
        }
        let s = mn_wm_emit(o, v.as_ptr().cast(), size_of::<[AlignU64; 3]>() as u64);
        if s != 0 {
            return s;
        }
        mn_ghold(region);
        let idx = o_ref.nholds as usize;
        o_ref.nholds += 1;
        o_ref.holds[idx].write(AlignU64(region));
        0
    }
}

unsafe fn pack_fields(
    o: *mut MnWmOut,
    t: *const MnWmTables,
    fields: *const MnWmField,
    n: u32,
    base: *const u8,
    copy: *mut u8,
    depth: i32,
) -> NtStatus {
    if depth > MAX_DEPTH {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `fields`, `base`, `copy`, and `t` are valid per caller contract.
    unsafe {
        for i in 0..(n as usize) {
            let f = &*fields.add(i);
            if f.kind == WMF_UNION {
                let v = variant_of(t, f, base);
                if !v.is_null() {
                    let s = pack_fields(
                        o,
                        t,
                        (*v).fields,
                        (*v).nfields as u32,
                        base.add(f.offset as usize),
                        if copy.is_null() {
                            ptr::null_mut()
                        } else {
                            copy.add(f.offset as usize)
                        },
                        depth + 1,
                    );
                    if s != 0 {
                        return s;
                    }
                }
                continue;
            }
            if f.kind == WMF_HANDLE_IN && !t.is_null() && !copy.is_null() {
                let cb = mn_wm_guest_handle.load(Ordering::Acquire);
                if !cb.is_null() {
                    let guest_handle: unsafe extern "C" fn(u64, *mut MnHandle) -> c_int =
                        transmute(cb);
                    let v = ptr_read::<u64>(base.add(f.offset as usize));
                    let mut h = 0u64;
                    if guest_handle(v, &raw mut h) != 0 {
                        return MN_STATUS_INVALID_HANDLE;
                    }
                    ptr::copy_nonoverlapping(
                        (&raw const h).cast::<u8>(),
                        copy.add(f.offset as usize),
                        size_of::<MnHandle>(),
                    );
                    continue;
                }
            }
            if !is_ptr(f.kind) {
                continue;
            }
            let ptr = ptr_read::<*const u8>(base.add(f.offset as usize));
            let len = if !ptr.is_null() {
                region_len(base, f, ptr)
            } else {
                0
            };
            if f.kind == WMF_BLOB_PTR {
                let s = if ptr.is_null() {
                    emit_hdr(o, 0, MN_RH_NONE)
                } else {
                    let mut id = 0u64;
                    let mut blob = 0u64;
                    let mut off = 0u64;
                    if mn_glookup(
                        ptr.cast(),
                        if len != 0 { len } else { 1 },
                        &raw mut id,
                        &raw mut blob,
                        &raw mut off,
                    ) != 0
                        || !off.is_multiple_of(crate::types::MN_PAGE as u64)
                    {
                        MN_STATUS_INVALID_PARAMETER
                    } else {
                        emit_hold(o, len, blob, off, id)
                    }
                };
                if s != 0 {
                    return s;
                }
                continue;
            }
            let mut at: *mut u8 = ptr::null_mut();
            let s = emit_data_at(o, ptr.cast(), len, f.kind, Some(&mut at));
            if s != 0 {
                return s;
            }
            let nest = if !ptr.is_null() {
                nested_of(t, f)
            } else {
                ptr::null()
            };
            let elem = if (f.flags & WMF_ARRAY) != 0 {
                f.size as u64
            } else {
                len
            };
            if !nest.is_null() && elem != 0 {
                for e in 0..(len / elem) {
                    let elem_copy = if !at.is_null() {
                        at.add((e * elem) as usize)
                    } else {
                        ptr::null_mut()
                    };
                    let s = pack_fields(
                        o,
                        t,
                        (*nest).fields,
                        (*nest).nfields as u32,
                        ptr.add((e * elem) as usize),
                        elem_copy,
                        depth + 1,
                    );
                    if s != 0 {
                        return s;
                    }
                }
            }
        }
        0
    }
}

unsafe fn guest_special(slot: u32, params: *mut u8, o: *mut MnWmOut) -> NtStatus {
    // SAFETY: Caller guarantees `params` and `o` match `slot`'s parameter layout.
    unsafe {
        match slot {
            18 => {
                let a = &*params.cast::<UnixcallMtlDeviceNewBuffer>();
                let info = a.info.as_ptr().cast::<WmtBufferInfo>();
                if info.is_null() {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                let info = &mut *info;
                let st = info.options.0 & 0xf0;
                if !info.memory.as_ptr().is_null()
                    || st == WMT_STORAGE_PRIVATE
                    || st == WMT_STORAGE_MEMORYLESS
                {
                    return 0;
                }
                let mut r = Default::default();
                if mn_galloc(info.length.0, &raw mut r) != 0 {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                if (*o).nouts == 0 {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                mn_gh_attach((*o).outs[0].assume_init().0, MN_GH_REGION | r.id.0);
                info.memory.set_ptr(r.ptr);
                0
            }
            138 => {
                let a = &*params.cast::<UnixcallMtlDeviceNewHeap>();
                let info = a.info.as_const_ptr().cast::<WmtHeapInfo>();
                if info.is_null() {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                let info = &*info;
                let st = info.options.0 & 0xf0;
                if st == WMT_STORAGE_PRIVATE || st == WMT_STORAGE_MEMORYLESS {
                    return emit_hdr(o, 0, MN_RH_NONE);
                }
                let mut r = Default::default();
                let mut id = 0u64;
                let mut blob = 0u64;
                let mut off = 0u64;
                if mn_galloc(info.size.0, &raw mut r) != 0
                    || mn_glookup(r.ptr, 1, &raw mut id, &raw mut blob, &raw mut off) != 0
                {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                if (*o).nouts == 0 {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                mn_gh_attach((*o).outs[0].assume_init().0, MN_GH_REGION | r.id.0);
                emit_hold(o, r.len.0, blob, off, r.id.0)
            }
            141 | 142 => {
                let heap = ptr_read::<MnHandle>(params);
                let att = mn_gh_attached(heap);
                if mn_gh_tag(att) != MN_GH_REGION {
                    return if slot == 141 {
                        emit_hdr(o, 0, MN_RH_NONE)
                    } else {
                        0
                    };
                }
                if slot == 142 {
                    return MN_STATUS_NOT_SUPPORTED;
                }
                let a = &*params.cast::<UnixcallMtlHeapNewBuffer>();
                let info = a.info.as_ptr().cast::<WmtBufferInfo>();
                let base = mn_gptr(mn_gh_value(att)).cast::<u8>();
                if info.is_null() || base.is_null() {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                (*o).fix = (&raw mut (*info).memory).cast();
                (*o).fix_value = AlignU64(base.add(a.offset.0 as usize) as usize as u64);
                emit_hold(o, 0, 0, 0, mn_gh_value(att))
            }
            36..=38 => {
                let a = &*params.cast::<UnixcallGenericObjCmdNoret>();
                emit_list(slot, a.cmd_head.as_const_ptr().cast::<WmtcmdBase>(), o)
            }
            108 => {
                let mut l = Box::new(ListenerQueue {
                    blob: MnBlob::default(),
                });
                if tr_api::mn_blob_alloc(MN_NOTIFY_BYTES as u64, &raw mut l.blob) != 0 {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                ptr::write_bytes(l.blob.ptr.cast::<u8>(), 0, MN_NOTIFY_BYTES);
                let id = l.blob.blob_id.0;
                let raw_l = Box::into_raw(l);
                if (*o).nouts == 0 {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                mn_gh_attach(
                    (*o).outs[0].assume_init().0,
                    MN_GH_PTR | (raw_l as usize as u64),
                );
                mn_wm_emit_data(o, (&raw const id).cast(), size_of::<u64>() as u64, WMF_IN)
            }
            98 => mn_wm_constants_emit(params.cast(), o),
            71 => {
                let a = &*params.cast::<UnixcallGenericObjPtrNoret>();
                let props = a.arg.as_ptr().cast::<WmtLayerProps>();
                if props.is_null() {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                (*o).fix = (&raw mut (*props).device).cast();
                (*o).fix_value = (*props).device;
                0
            }
            73 | 110 | 160 => {
                let h = ptr_read::<MnHandle>(params);
                if mn_gh_release(h) < 0 {
                    MN_STATUS_INVALID_HANDLE
                } else {
                    0
                }
            }
            45 | 145 => {
                let a = &*params.cast::<UnixcallMtlTextureReplaceRegion>();
                let tf_ptr = mn_wm_texture_format.load(Ordering::Acquire);
                let fmt = if !tf_ptr.is_null() {
                    let tf_fn: unsafe extern "C" fn(MnHandle) -> u32 = transmute(tf_ptr);
                    tf_fn(a.texture.0)
                } else {
                    0
                };
                let ext = if fmt != 0 {
                    calls_api::region_extent(
                        fmt,
                        a.size.width.0,
                        a.size.height.0,
                        a.size.depth.0,
                        a.bytes_per_row.0,
                        a.bytes_per_image.0,
                    )
                } else {
                    u64::MAX
                };
                if ext == u64::MAX {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                mn_wm_emit_data(
                    o,
                    if ext != 0 {
                        a.data.as_const_ptr()
                    } else {
                        ptr::null()
                    },
                    ext,
                    if slot == 45 { WMF_IN } else { WMF_OUT },
                )
            }
            _ => 0,
        }
    }
}

/// Unwinds handles, holds, and scratch memory after a failed or aborted call.
///
/// # Safety
/// `out` must point to a valid `MnWmOut` populated by `mn_wm_pack*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_unwind(out: *const MnWmOut, reached_host: c_int) {
    // SAFETY: Caller guarantees `out` is valid.
    unsafe {
        let out = &*out;
        let nouts = (out.nouts as usize).min(crate::types::MN_WM_MAX_OUTS);
        for i in 0..nouts {
            mn_gh_drop(out.outs[i].assume_init().0);
            let out_at = out.out_at[i].assume_init();
            if !out_at.is_null() {
                ptr::write_bytes(out_at.cast::<u8>(), 0, size_of::<MnHandle>());
            }
        }
        mn_wm_enumerate_unwind();
        if reached_host == 0 {
            let nholds = (out.nholds as usize).min(crate::types::MN_WM_MAX_HOLDS);
            for hold in out.holds.iter().take(nholds) {
                mn_gunhold(hold.assume_init().0);
            }
        }
        mn_wm_scratch_done();
    }
}

unsafe fn pack_inner(
    c: *const MnWmCall,
    slot: u32,
    params: *mut c_void,
    out: *mut MnWmOut,
) -> NtStatus {
    // SAFETY: Caller guarantees `c`, `params`, and `out` are valid.
    unsafe {
        let c_ref = &*c;
        let out_ref = &mut *out;
        out_ref.len = 0;
        out_ref.nouts = 0;
        out_ref.nregions = 0;
        out_ref.nholds = 0;
        out_ref.fix = ptr::null_mut();
        out_ref.sync = i32::from(c_ref.mode == crate::types::MN_WM_SYNC);

        if c_ref.mode == crate::types::MN_WM_REFUSED || c_ref.mode == crate::types::MN_WM_LOCAL {
            return c_ref.refuse_status;
        }
        if c_ref.special == MN_SP_RETAIN || c_ref.special == MN_SP_RELEASE {
            let h = ptr_read::<MnHandle>(params.cast());
            let r = if c_ref.special == MN_SP_RETAIN {
                mn_gh_retain(h)
            } else {
                mn_gh_release(h)
            };
            if r < 0 {
                return MN_STATUS_INVALID_HANDLE;
            }
            return mn_wm_emit(out, (&raw const h).cast(), size_of::<MnHandle>() as u64);
        }
        if c_ref.special == MN_SP_SM50 {
            return mn_wm_sm50_pack(slot, params, out);
        }
        if c_ref.special == MN_SP_ENUMERATE {
            return mn_wm_enumerate_pack(params, out);
        }
        for i in 0..(c_ref.nfields as usize) {
            let f = &*c_ref.fields.add(i);
            if f.kind != WMF_HANDLE_OUT {
                continue;
            }
            let h = if (out_ref.nouts as usize) < crate::types::MN_WM_MAX_OUTS {
                mn_gh_alloc(crate::types::MnOwn(f.own as u32))
            } else {
                0
            };
            if h == 0 {
                mn_wm_unwind(out, 0);
                return MN_STATUS_UNSUCCESSFUL;
            }
            if f.hkind as u32 == MN_HK_POOL {
                mn_gh_pool_push(h);
            }
            let idx = out_ref.nouts as usize;
            out_ref.nouts += 1;
            let dst = params.cast::<u8>().add(f.offset as usize);
            out_ref.out_at[idx].write(dst.cast());
            out_ref.outs[idx].write(AlignU64(h));
            ptr::copy_nonoverlapping((&raw const h).cast::<u8>(), dst, size_of::<MnHandle>());
        }
        let at = out_ref.len;
        let mut s = mn_wm_emit(out, params, c_ref.params_size as u64);
        if s == 0 && slot != NO_SLOT {
            s = guest_special(slot, params.cast(), out);
        }
        if s == 0 {
            s = pack_fields(
                out,
                c_ref.tables,
                c_ref.fields,
                c_ref.nfields as u32,
                params.cast(),
                out_ref.buf.add(at as usize),
                0,
            );
        }
        if s != 0 {
            mn_wm_unwind(out, 0);
        }
        s
    }
}

/// Builds `slot`'s record from `params`.
///
/// # Safety
/// `params` and `out` must be valid for `slot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_pack(slot: u32, params: *mut c_void, out: *mut MnWmOut) -> NtStatus {
    if (slot as usize) >= crate::types::MN_WM_SLOTS {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `slot < MN_WM_SLOTS` and caller guarantees `params` and `out`.
    unsafe { pack_inner(calls_api::call_desc(slot as usize), slot, params, out) }
}

/// Builds a record described by an external call table (`mn_d3d_calls`).
///
/// # Safety
/// `c`, `params`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_pack_call(
    c: *const MnWmCall,
    params: *mut c_void,
    out: *mut MnWmOut,
) -> NtStatus {
    // SAFETY: Caller guarantees `c`, `params`, and `out` are valid.
    unsafe { pack_inner(c, NO_SLOT, params, out) }
}

/// Copies output regions from a reply buffer starting at `pos` back into guest buffers.
///
/// # Safety
/// `out` and `r` (of `len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_copy_back(
    out: *const MnWmOut,
    r: *const u8,
    len: u32,
    mut pos: u64,
) -> NtStatus {
    // SAFETY: Caller guarantees `out` and `r` are valid.
    unsafe {
        let out = &*out;
        let nregions = (out.nregions as usize).min(crate::types::MN_WM_MAX_REGIONS);
        for reg in out.regions.iter().take(nregions) {
            let reg = reg.assume_init_ref();
            if (len as u64) < pos || (len as u64) - pos < size_of::<MnWmRhdr>() as u64 {
                return MN_STATUS_UNSUCCESSFUL;
            }
            let h = ptr_read::<MnWmRhdr>(r.add(pos as usize));
            pos += size_of::<MnWmRhdr>() as u64;
            let n = h.len.min(reg.len);
            if h.how == MN_RH_INLINE {
                if (h.len as u64) > (len as u64) - pos {
                    return MN_STATUS_UNSUCCESSFUL;
                }
                if n != 0 {
                    ptr::copy_nonoverlapping(r.add(pos as usize), reg.ptr.cast::<u8>(), n as usize);
                }
                pos += pad8(h.len as u64);
            } else if h.how == MN_RH_SCRATCH && !reg.scratch.is_null() && n != 0 {
                ptr::copy_nonoverlapping(
                    reg.scratch.cast::<u8>(),
                    reg.ptr.cast::<u8>(),
                    n as usize,
                );
            }
        }
        0
    }
}

/// Unpacks a synchronous reply described by `c` into `params`.
///
/// # Safety
/// `c`, `params`, `out`, and `reply` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_unpack_call(
    c: *const MnWmCall,
    params: *mut c_void,
    out: *const MnWmOut,
    reply: *const c_void,
    len: u32,
) -> NtStatus {
    // SAFETY: Caller guarantees all pointers and `len` are valid.
    unsafe {
        let c = &*c;
        let out_ref = &*out;
        let r = reply.cast::<u8>();
        let pos = pad8(c.params_size as u64);
        if (len as u64) < pos {
            mn_wm_unwind(out, 1);
            return MN_STATUS_UNSUCCESSFUL;
        }
        if c.params_size != 0 {
            ptr::copy_nonoverlapping(r, params.cast::<u8>(), c.params_size as usize);
        }
        let mut first = 0u64;
        let mut k = 0usize;
        let nouts = (out_ref.nouts as usize).min(crate::types::MN_WM_MAX_OUTS);
        for i in 0..(c.nfields as usize) {
            let f = &*c.fields.add(i);
            if f.kind != WMF_HANDLE_OUT {
                continue;
            }
            let h = ptr_read::<MnHandle>(params.cast::<u8>().add(f.offset as usize));
            if h == 0 && k < nouts {
                mn_gh_drop(out_ref.outs[k].assume_init().0);
            }
            if k == 0 {
                first = h;
            }
            k += 1;
        }
        let s = mn_wm_copy_back(out, r, len, pos);
        if !out_ref.fix.is_null() && (first != 0 || c.special == MN_SP_LAYER) {
            ptr::copy_nonoverlapping(
                (&raw const out_ref.fix_value).cast::<u8>(),
                out_ref.fix.cast::<u8>(),
                size_of::<AlignU64>(),
            );
        }
        mn_wm_scratch_done();
        s
    }
}

/// Unpacks a synchronous reply for `slot` into `params`.
///
/// # Safety
/// `params`, `out`, and `reply` (`len` bytes) must be valid for `slot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_unpack(
    slot: u32,
    params: *mut c_void,
    out: *const MnWmOut,
    reply: *const c_void,
    len: u32,
) -> NtStatus {
    let c = calls_api::call_desc(slot as usize);
    // SAFETY: Caller guarantees `params`, `out`, and `reply` are valid.
    unsafe {
        if c.special == MN_SP_SM50 {
            return mn_wm_sm50_unpack(slot, params, out, reply, len);
        }
        if c.special == MN_SP_ENUMERATE {
            return mn_wm_enumerate_unpack(params, out, reply, len);
        }
        mn_wm_unpack_call(c, params, out, reply, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MnWmField, MN_WM_QUEUED, MN_WM_SYNC, WMF_HANDLE_OUT, WMF_IN, WMF_OUT};

    #[repr(C)]
    struct DummyParams {
        handle_out: AlignU64,
        in_ptr: *const u8,
        out_ptr: *mut u8,
    }

    #[test]
    fn pack_and_unpack_roundtrip() {
        let mut out_buf = [0u8; 4];
        let in_data = [10u8, 20, 30, 40];
        let mut params = DummyParams {
            handle_out: AlignU64(0),
            in_ptr: in_data.as_ptr(),
            out_ptr: out_buf.as_mut_ptr(),
        };
        let fields = [
            MnWmField {
                offset: core::mem::offset_of!(DummyParams, handle_out) as u16,
                kind: WMF_HANDLE_OUT,
                hkind: 1,
                own: 0,
                flags: 0,
                size: 0,
                count_offset: 0,
                count_width: 0,
                nested: 0,
            },
            MnWmField {
                offset: core::mem::offset_of!(DummyParams, in_ptr) as u16,
                kind: WMF_IN,
                hkind: 0,
                own: 0,
                flags: 0,
                size: 4,
                count_offset: 0,
                count_width: 0,
                nested: 0,
            },
            MnWmField {
                offset: core::mem::offset_of!(DummyParams, out_ptr) as u16,
                kind: WMF_OUT,
                hkind: 0,
                own: 0,
                flags: 0,
                size: 4,
                count_offset: 0,
                count_width: 0,
                nested: 0,
            },
        ];
        let call = MnWmCall {
            name: c"dummy".as_ptr(),
            params_size: size_of::<DummyParams>() as u32,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: fields.len() as u16,
            refuse_status: 0,
            fields: fields.as_ptr(),
            tables: ptr::null(),
        };

        let mut rec = [0u8; 256];
        let mut out = MnWmOut::new(rec.as_mut_ptr(), rec.len() as u32);

        // SAFETY: Valid descriptors and buffers.
        unsafe {
            assert_eq!(
                mn_wm_pack_call(&raw const call, (&raw mut params).cast(), &raw mut out),
                0
            );
            assert_ne!(params.handle_out.0, 0);
            assert_eq!(out.nouts, 1);
            assert_eq!(out.nregions, 1);
            assert_eq!(out.sync, 1);

            // Build simulated reply: params + inline out region [1, 2, 3, 4].
            let mut reply = [0u8; 128];
            let psize = pad8(call.params_size as u64) as usize;
            ptr::copy_nonoverlapping(
                (&raw const params).cast::<u8>(),
                reply.as_mut_ptr(),
                call.params_size as usize,
            );
            let rh = MnWmRhdr {
                len: 4,
                how: MN_RH_INLINE,
            };
            ptr::copy_nonoverlapping(
                (&raw const rh).cast::<u8>(),
                reply.as_mut_ptr().add(psize),
                size_of::<MnWmRhdr>(),
            );
            reply[psize + 8..psize + 12].copy_from_slice(&[1, 2, 3, 4]);

            assert_eq!(
                mn_wm_unpack_call(
                    &raw const call,
                    (&raw mut params).cast(),
                    &raw const out,
                    reply.as_ptr().cast(),
                    (psize + 16) as u32
                ),
                0
            );
            assert_eq!(out_buf, [1, 2, 3, 4]);
            assert_eq!(mn_gh_release(params.handle_out.0), 1);
        }

        // Refused call returns refuse_status without packing.
        let refused = MnWmCall {
            name: c"refused".as_ptr(),
            params_size: 8,
            mode: MN_WM_REFUSED,
            special: MN_SP_NONE,
            nfields: 0,
            refuse_status: MN_STATUS_BUFFER_TOO_SMALL,
            fields: ptr::null(),
            tables: ptr::null(),
        };
        let mut rec2 = [0u8; 64];
        out.buf = rec2.as_mut_ptr();
        out.cap = rec2.len() as u32;
        unsafe {
            assert_eq!(
                mn_wm_pack_call(&raw const refused, (&raw mut params).cast(), &raw mut out),
                MN_STATUS_BUFFER_TOO_SMALL
            );
        }
        let _ = MN_WM_QUEUED;
    }

    // G1: a scratch growth must never free a blob mid-pack — `mn_blob_free` is a
    // synchronous ring call that would clobber an uncommitted direct-pack slot.
    // Superseded blobs are retired and freed only by `mn_wm_scratch_done`.
    #[cfg(not(all(target_os = "linux", feature = "transport")))]
    #[test]
    fn scratch_alloc_defers_blob_free_until_scratch_done() {
        tr_api::reset_freed();
        // SAFETY: The test owns the thread-local scratch lifecycle.
        unsafe {
            let mut blob = 0u64;
            let mut off = 0u64;
            // First alloc: a 4 MiB blob A; write a recognizable pattern into it.
            let a = scratch_alloc(3_000_000, &mut blob, &mut off);
            assert!(!a.is_null());
            assert_eq!(blob, SCR.with(|c| c.borrow().cur.blob_id.0));
            ptr::write_bytes(a, 0x5A, 1024);
            assert_eq!(tr_api::freed_count(), 0);

            // Growth 1 (A -> 8 MiB): A is retired, still mapped, data intact.
            let a2 = scratch_alloc(2_000_000, &mut blob, &mut off);
            assert!(!a2.is_null());
            assert_ne!(a2, a);
            assert_eq!(tr_api::freed_count(), 0, "growth freed a blob mid-pack");
            assert_eq!(
                core::slice::from_raw_parts(a, 1024).iter().filter(|&&x| x == 0x5A).count(),
                1024,
                "retired blob was unmapped"
            );

            // Growth 2 (-> 16 MiB): B is retired too; still zero frees.
            let _b2 = scratch_alloc(9_000_000, &mut blob, &mut off);
            assert_eq!(tr_api::freed_count(), 0, "second growth freed a blob mid-pack");
            assert_eq!(SCR.with(|c| c.borrow().retired.len()), 2);

            // `mn_wm_scratch_done` releases exactly the two retired blobs.
            mn_wm_scratch_done();
            assert_eq!(tr_api::freed_count(), 2);
            assert_eq!(SCR.with(|c| c.borrow().retired.len()), 0);
            assert_eq!(SCR.with(|c| c.borrow().used), 0);

            // Idempotent: nothing left to free.
            mn_wm_scratch_done();
            assert_eq!(tr_api::freed_count(), 2);

            // `mn_wm_forget` (forked child) must not free the retained blob either.
            let _c = scratch_alloc(1000, &mut blob, &mut off);
            mn_wm_forget();
            assert_eq!(tr_api::freed_count(), 2, "forget freed a parent blob");
            assert!(SCR.with(|c| c.borrow().cur.ptr.is_null()));
        }
    }
}
