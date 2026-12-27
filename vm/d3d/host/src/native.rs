//! Native DXMT COM helpers, own stubs, fast D3D12 trampolines, and COM identity map (`vm/d3d/host/native.cpp`).

use core::ffi::{c_int, c_void};
use core::hash::{BuildHasher, Hasher};
#[cfg(not(test))]
use core::mem::transmute;
use core::mem::{size_of, transmute_copy};
use core::ptr;
use core::sync::atomic::{AtomicI32, Ordering};
use std::collections::HashMap;
use std::sync::RwLock;

use mn_d3d_guest::formats::{data_fits, res_of, subresources, D3d11Box, MnRes};
use mn_metal_host::wm::marshal::TableInvokeFn;

use crate::types::MN_D3D_MASK_WORDS;

#[repr(C)]
#[derive(Clone, Copy)]
struct MnD3dSub {
    offset: u32,
    pitch: u32,
    slice: u32,
    size: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MnD3dPiece {
    id: u64,
    blob: u64,
    offset: u64,
    row_pitch: u32,
    depth_pitch: u32,
}

#[cfg(not(test))]
use core::ffi::c_char;

#[cfg(not(test))]
use crate::dispatch::{
    current_call_id, mn_d3d_current_ctx, mn_d3d_not_in_dxmt, mn_d3d_result,
    tables::mn_not_impl,
};
#[cfg(not(test))]
use crate::events::{
    mn_d3d_event_relay, mn_d3d_event_relay_fence, mn_d3d_event_relay_multi, mn_d3d_fence_new,
    mn_d3d_fence_relay, mn_d3d_fence_set, mn_d3d_relay_done,
};
#[cfg(not(test))]
use crate::memory::{mn_d3d_arena_fits, mn_d3d_arena_of, mn_d3d_memory_largest, mn_d3d_memory_want};

const E_FAIL: i32 = -2147467259_i32; // 0x80004005
const E_INVALIDARG: i32 = -2147024809_i32; // 0x80070057
const E_OUTOFMEMORY: i32 = -2147024882_i32; // 0x8007000E
const MN_D3D_MAX_OBJECTS: usize = 128;
const D3D12_FEATURE_FEATURE_LEVELS: u32 = 2;
const D3D12_MULTIPLE_FENCE_WAIT_FLAG_ANY: u32 = 1;

#[cfg(feature = "d3d-loopback")]
const GUEST_WCHAR: usize = 4;
#[cfg(not(feature = "d3d-loopback"))]
const GUEST_WCHAR: usize = 2;

// Little-endian IID bytes (`Data1`, `Data2`, `Data3` LE, then `Data4`).
const IID_ID3D10_BLOB: [u8; 16] = [
    0x08, 0xfb, 0xa5, 0x8b, 0x95, 0x51, 0xe2, 0x40, 0xac, 0x58, 0x0d, 0x98, 0x9c, 0x3a, 0x01, 0x02,
];
const IID_ID3D11_BUFFER: [u8; 16] = [
    0x85, 0x0b, 0x57, 0x48, 0xee, 0xd1, 0xcd, 0x4f, 0xa2, 0x50, 0xeb, 0x35, 0x07, 0x22, 0xb0, 0x37,
];
const IID_ID3D11_TEXTURE1D: [u8; 16] = [
    0x27, 0x5c, 0xfb, 0xf8, 0xb3, 0xc6, 0x75, 0x4f, 0xa4, 0xc8, 0x43, 0x9a, 0xf2, 0xef, 0x56, 0x4c,
];
const IID_ID3D11_TEXTURE2D: [u8; 16] = [
    0xf2, 0xaa, 0x15, 0x6f, 0x08, 0xd2, 0x89, 0x4e, 0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c,
];
const IID_ID3D11_TEXTURE3D: [u8; 16] = [
    0x6e, 0x86, 0x7e, 0x03, 0x6d, 0xf5, 0x57, 0x43, 0xa8, 0xaf, 0x9d, 0xab, 0xbe, 0x6e, 0x25, 0x0e,
];
const IID_ID3D11_TEXTURE2D1: [u8; 16] = [
    0x63, 0xf2, 0x21, 0x51, 0xdf, 0x1e, 0xb6, 0x43, 0x9c, 0x7c, 0x7f, 0x6f, 0x34, 0x6e, 0xd7, 0xbe,
];
const IID_ID3D11_TEXTURE3D1: [u8; 16] = [
    0x64, 0x83, 0x71, 0x0c, 0x22, 0x69, 0x3f, 0x48, 0xaf, 0x6f, 0x30, 0x0c, 0xf7, 0x13, 0xc4, 0x7e,
];
const IID_ID3D10_BUFFER: [u8; 16] = [
    0x02, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
const IID_ID3D10_TEXTURE1D: [u8; 16] = [
    0x03, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
const IID_ID3D10_TEXTURE2D: [u8; 16] = [
    0x04, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
const IID_ID3D10_TEXTURE3D: [u8; 16] = [
    0x05, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];

#[cfg(not(test))]
#[repr(C)]
struct MnD3dIface {
    _name: *const c_char,
    iid: [u8; 16],
    nfamily: u16,
    family: *const u8,
    _base: i16,
}

#[cfg(not(test))]
extern "C" {
    static mn_d3d_ifaces: [MnD3dIface; 0];
    fn mn_d3d_iface_of(iid: *const c_void) -> c_int;
}

// ---- Inline FxHash for zero-dependency COM identity map ----

#[derive(Default)]
struct FxHasher(u64);

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            self.mix(w);
            i += 8;
        }
        if i < bytes.len() {
            let mut tail = [0u8; 8];
            tail[..bytes.len() - i].copy_from_slice(&bytes[i..]);
            self.mix(u64::from_ne_bytes(tail));
        }
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }
}

#[derive(Clone, Copy, Default)]
struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;
    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FxHasher(0)
    }
}

#[derive(Clone, Copy)]
struct Identity {
    ctx_id: u32,
    handle: u64,
    bindings: u32,
}

const IDENTITY_SHARDS: usize = 64;

#[repr(align(128))]
struct IdentityShard(RwLock<Option<HashMap<usize, Identity, FxBuildHasher>>>);

impl IdentityShard {
    const fn new() -> Self {
        Self(RwLock::new(None))
    }
}

// H9: shard the COM identity map by pointer so a QI-binding write only blocks lookups for
// keys sharing its shard (mirrors the executor's `BlobShard` pattern). Untouched shards
// stay allocation-free (`None`).
static IDENTITIES: [IdentityShard; IDENTITY_SHARDS] =
    [const { IdentityShard::new() }; IDENTITY_SHARDS];

#[inline]
fn identity_shard_index(key: usize) -> usize {
    let mut x = key as u64;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    (x as usize) & (IDENTITY_SHARDS - 1)
}

#[inline]
fn identity_shard(key: usize) -> &'static IdentityShard {
    &IDENTITIES[identity_shard_index(key)]
}

// ---- COM vtable call helpers ----

#[inline]
unsafe fn vslot<F: Copy>(obj: *mut c_void, slot: usize) -> F {
    debug_assert_eq!(size_of::<F>(), size_of::<*const c_void>());
    // SAFETY: Caller guarantees `obj` is a live COM interface pointer with >= `slot + 1` vtable entries.
    unsafe {
        let vtbl = *obj.cast::<*const *const c_void>();
        transmute_copy::<*const c_void, F>(&*vtbl.add(slot))
    }
}

#[inline]
#[cfg(not(test))]
unsafe fn not_impl_hit() -> bool {
    let p = mn_not_impl.load(Ordering::Acquire);
    if p.is_null() {
        return false;
    }
    // SAFETY: `p` is `winemetal.dylib`'s `bool (*)(void)` `MTLD3DNotImplemented`.
    let f: unsafe extern "C" fn() -> bool = unsafe { transmute(p) };
    unsafe { f() }
}

#[inline]
#[cfg(test)]
unsafe fn not_impl_hit() -> bool {
    false
}

#[inline]
#[cfg(not(test))]
unsafe fn record_hr(ret: &mut u64, hr: i32) {
    *ret = 0;
    // SAFETY: Writing 4 bytes (`i32`) into the low half of `u64` matches C `memcpy(&a->ret, &r, sizeof r)`.
    unsafe {
        ptr::copy_nonoverlapping((&raw const hr).cast::<u8>(), (ret as *mut u64).cast::<u8>(), size_of::<i32>());
        mn_d3d_result(hr);
    }
}

#[inline]
#[cfg(test)]
unsafe fn record_hr(ret: &mut u64, hr: i32) {
    *ret = (hr as u32) as u64;
}

// ---- Core COM lifecycle, identity map, blob, answers, getters ----

/// Releases a native COM interface pointer via `IUnknown::Release` (slot 2).
///
/// # Safety
/// `obj` must be a valid non-null COM object pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_native_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    // SAFETY: Slot 2 is `IUnknown::Release`.
    let release: unsafe extern "C" fn(*mut c_void) -> u32 = unsafe { vslot(obj, 2) };
    unsafe { release(obj) };
}

/// Returns the guest handle first bound to native pointer `obj` in `ctx_id`, or `0`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_identity_of(ctx_id: u32, obj: *mut c_void) -> u64 {
    if obj.is_null() {
        return 0;
    }
    let key = obj as usize;
    let guard = identity_shard(key).0.read().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref().and_then(|m| m.get(&key)) {
        Some(id) if id.ctx_id == ctx_id => id.handle,
        _ => 0,
    }
}

/// Records or increments the guest binding count for native pointer `obj`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_identity_add(ctx_id: u32, obj: *mut c_void, handle: u64) {
    if obj.is_null() {
        return;
    }
    let key = obj as usize;
    let mut guard = identity_shard(key).0.write().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(|| HashMap::with_hasher(FxBuildHasher));
    let entry = map.entry(key).or_insert(Identity {
        ctx_id,
        handle,
        bindings: 0,
    });
    entry.bindings = entry.bindings.saturating_add(1);
}

/// Decrements a binding reference for native pointer `obj`, removing it when the count hits zero.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_identity_drop(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let key = obj as usize;
    let mut guard = identity_shard(key).0.write().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = guard.as_mut() {
        if let Some(entry) = map.get_mut(&key) {
            entry.bindings = entry.bindings.saturating_sub(1);
            if entry.bindings == 0 {
                map.remove(&key);
            }
        }
    }
}

/// Queries a native COM object for `iid` (16-byte GUID) via `IUnknown::QueryInterface` (slot 0).
///
/// # Safety
/// `obj` must be a valid COM pointer, `iid` 16 readable bytes, `out` writable.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_native_query(
    obj: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: Slot 0 is `IUnknown::QueryInterface`. C++ `REFIID` (`const GUID &`) is a pointer at the ABI level.
    let qi: unsafe extern "C" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32 =
        unsafe { vslot(obj, 0) };
    unsafe { qi(obj, iid, out) }
}

/// Returns the byte pointer and size of `obj` if it answers `ID3D10Blob`, or null otherwise.
///
/// # Safety
/// `obj` must be a valid COM object and `size` writable.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_native_blob(obj: *mut c_void, size: *mut u64) -> *const c_void {
    let mut blob = ptr::null_mut();
    if unsafe { mn_d3d_native_query(obj, IID_ID3D10_BLOB.as_ptr(), &raw mut blob) } < 0
        || blob.is_null()
    {
        return ptr::null();
    }
    // SAFETY: `ID3D10Blob`: `GetBufferPointer` is slot 3, `GetBufferSize` is slot 4.
    let get_ptr: unsafe extern "C" fn(*mut c_void) -> *const c_void = unsafe { vslot(blob, 3) };
    let get_size: unsafe extern "C" fn(*mut c_void) -> usize = unsafe { vslot(blob, 4) };
    let sz = unsafe { get_size(blob) };
    let bytes = unsafe { get_ptr(blob) };
    unsafe {
        *size = sz as u64;
        mn_d3d_native_release(blob);
    }
    bytes
}

/// Resolves an array of native COM interface pointers returned by a D3D11/D3D10 getter into their
/// guest handles and releases each getter reference.
///
/// # Safety
/// `objs` must hold at least `min(n, 128)` elements; `out` must be null or writable for `min(n, 128)` `u64`s.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_objects_out(
    objs: *const *mut c_void,
    n: u32,
    out: *mut u64,
) {
    #[cfg(not(test))]
    let ctx = mn_d3d_current_ctx();
    #[cfg(test)]
    let ctx = 0u32;
    let count = (n as usize).min(MN_D3D_MAX_OBJECTS);
    for i in 0..count {
        // SAFETY: `i < count <= n`.
        let obj = unsafe { *objs.add(i) };
        let h = if obj.is_null() {
            0
        } else {
            mn_d3d_identity_of(ctx, obj)
        };
        if !out.is_null() {
            // SAFETY: Guest output array holds `u64` handles; use unaligned write to avoid alignment assumptions.
            unsafe { ptr::write_unaligned(out.add(i), h) };
        }
        if !obj.is_null() {
            unsafe { mn_d3d_native_release(obj) };
        }
    }
}

/// Probes every interface in `iface`'s family on `obj`, recording answer masks in `out[0..8]` and
/// any pre-existing guest handle in `out[8]`.
///
/// # Safety
/// `obj` must be a valid COM pointer and `out` writable for 9 `u64` elements.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_answers(obj: *mut c_void, iface: c_int, out: *mut u64) {
    // SAFETY: Caller provides writable `out[0..9]`.
    let out = unsafe { core::slice::from_raw_parts_mut(out, 9) };
    out.fill(0);
    #[cfg(not(test))]
    let ctx = mn_d3d_current_ctx();
    #[cfg(test)]
    let ctx = 0u32;
    out[2 * MN_D3D_MASK_WORDS] = mn_d3d_identity_of(ctx, obj);
    #[cfg(not(test))]
    {
        if iface < 0 {
            return;
        }
        // SAFETY: `iface` is a valid index into generated `mn_d3d_ifaces`.
        let f = unsafe { &*(&raw const mn_d3d_ifaces).cast::<MnD3dIface>().add(iface as usize) };
        for i in 0..usize::from(f.nfamily) {
            // SAFETY: `i < f.nfamily` and every `k` indexes `mn_d3d_ifaces`.
            let k = usize::from(unsafe { *f.family.add(i) });
            let iid_ptr = unsafe {
                (*(&raw const mn_d3d_ifaces).cast::<MnD3dIface>().add(k))
                    .iid
                    .as_ptr()
            };
            let mut q = ptr::null_mut();
            if unsafe { mn_d3d_native_query(obj, iid_ptr, &raw mut q) } < 0 || q.is_null() {
                continue;
            }
            out[k / 64] |= 1u64 << (k % 64);
            if q != obj {
                out[MN_D3D_MASK_WORDS + k / 64] |= 1u64 << (k % 64);
            }
            unsafe { mn_d3d_native_release(q) };
        }
    }
    #[cfg(test)]
    let _ = iface;
}

/// Reads `ID3D12Fence::GetCompletedValue` (slot 8) on native fence `obj`.
///
/// # Safety
/// `obj` must be null or a valid `ID3D12Fence *` (or `ID3D11Fence *`, whose slot 8 matches).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_completed(obj: *mut c_void) -> u64 {
    if obj.is_null() {
        return 0;
    }
    // SAFETY: Slot 8 is `GetCompletedValue` on both `ID3D12Fence` and `ID3D11Fence`.
    let get: unsafe extern "C" fn(*mut c_void) -> u64 = unsafe { vslot(obj, 8) };
    unsafe { get(obj) }
}

// ---- Params struct definitions for hand-written host stubs ----

#[repr(C)]
struct MnPMap12 {
    self_: u64,
    ret: u64,
    sub_resource: u32,
    read_range: u64,
    data: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPCreateFence12 {
    self_: u64,
    ret: u64,
    initial_value: u64,
    flags: u32,
    riid: u64,
    fence: u64,
    fence_ifaces: [u64; 9],
    aux: [u64; 2],
}

#[repr(C)]
struct MnPFenceSignal {
    self_: u64,
    ret: u64,
    value: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPQueueSignal {
    self_: u64,
    ret: u64,
    fence: u64,
    value: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPEnqueueResident {
    self_: u64,
    ret: u64,
    flags: u32,
    num_objects: u32,
    objects: u64,
    fence: u64,
    fence_value: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPSetEvent {
    self_: u64,
    ret: u64,
    value: u64,
    event: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPSetEventMulti {
    self_: u64,
    ret: u64,
    fences: u64,
    values: u64,
    fence_count: u32,
    flags: u32,
    event: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPCreateFence11 {
    self_: u64,
    ret: u64,
    initial_value: u64,
    flags: u32,
    iid: u64,
    fence: u64,
    fence_ifaces: [u64; 9],
    aux: [u64; 2],
}

#[repr(C)]
struct MnPContextSignal11 {
    self_: u64,
    ret: u64,
    fence: u64,
    value: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPFlush1 {
    self_: u64,
    ret: u64,
    context_type: u32,
    event: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPCheckFeature {
    self_: u64,
    ret: u64,
    feature: u32,
    feature_data: u64,
    feature_data_size: u32,
    aux: [u64; 2],
}

#[repr(C)]
struct D3d12FeatureDataFeatureLevels {
    num_feature_levels: u32,
    p_feature_levels_requested: *const u32,
    max_supported_feature_level: u32,
}

#[repr(C)]
struct MnPDesc {
    self_: u64,
    ret: u64,
    desc: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPCreate11 {
    self_: u64,
    ret: u64,
    desc: u64,
    initial_data: u64,
    out: u64,
    out_ifaces: [u64; 9],
    aux: [u64; 2],
}

#[repr(C)]
struct MnPUpdate {
    self_: u64,
    ret: u64,
    dst_resource: u64,
    dst_subresource: u32,
    dst_box: u64,
    src_data: u64,
    src_row_pitch: u32,
    src_depth_pitch: u32,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPUpdate1 {
    self_: u64,
    ret: u64,
    dst_resource: u64,
    dst_subresource: u32,
    dst_box: u64,
    src_data: u64,
    src_row_pitch: u32,
    src_depth_pitch: u32,
    copy_flags: u32,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPMap11 {
    self_: u64,
    ret: u64,
    resource: u64,
    subresource: u32,
    map_type: u32,
    map_flags: u32,
    mapped_resource: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPMap10Buffer {
    self_: u64,
    ret: u64,
    map_type: u32,
    map_flags: u32,
    out: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPMap10Tex {
    self_: u64,
    ret: u64,
    subresource: u32,
    map_type: u32,
    map_flags: u32,
    out: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnPGetPieces {
    self_: u64,
    ret: u64,
    resource: u64,
    subresource: u32,
    count: u32,
    pieces: u64,
    aux: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11SubresourceData {
    sys_mem: *const c_void,
    sys_mem_pitch: u32,
    sys_mem_slice_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11MappedSubresource {
    data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MtlD3d11Piece {
    id: u64,
    cpu: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11BufferDesc {
    byte_width: u32,
    tail: [u32; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture1dDesc {
    width: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    tail: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    tail: [u32; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture2dDesc1 {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    tail: [u32; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture3dDesc {
    width: u32,
    height: u32,
    depth: u32,
    mip_levels: u32,
    format: u32,
    tail: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture3dDesc1 {
    width: u32,
    height: u32,
    depth: u32,
    mip_levels: u32,
    format: u32,
    tail: [u32; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d10BufferDesc {
    byte_width: u32,
    tail: [u32; 4],
}

const _: () = {
    assert!(size_of::<D3d12FeatureDataFeatureLevels>() == 24);
    assert!(size_of::<D3d11SubresourceData>() == 16);
    assert!(size_of::<D3d11MappedSubresource>() == 16);
    assert!(size_of::<MtlD3d11Piece>() == 24);
    assert!(size_of::<D3d11BufferDesc>() == 24);
    assert!(size_of::<D3d11Texture1dDesc>() == 32);
    assert!(size_of::<D3d11Texture2dDesc>() == 44);
    assert!(size_of::<D3d11Texture2dDesc1>() == 48);
    assert!(size_of::<D3d11Texture3dDesc>() == 36);
    assert!(size_of::<D3d11Texture3dDesc1>() == 40);
    assert!(size_of::<D3d10BufferDesc>() == 20);
};

// ---- Map & Fence own stubs ----

/// Maps a native `ID3D12Resource` inside the guest's arena and writes `(blob_id, offset)`.
///
/// # Safety
/// `params` must point to a valid `mn_d3d_p_ID3D12Resource_Map` record.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_map_stub(params: *mut c_void) -> u32 {
    static SAID: AtomicI32 = AtomicI32::new(0);
    // SAFETY: Caller guarantees `params` layout matches `MnPMap12`.
    let a = unsafe { &mut *params.cast::<MnPMap12>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let at = a.data as usize as *mut u64;
    let mut ptr = ptr::null_mut();
    // SAFETY: `ID3D12Resource::Map` = slot 8, `Unmap` = slot 9.
    let map_fn: unsafe extern "C" fn(*mut c_void, u32, *const c_void, *mut *mut c_void) -> i32 =
        unsafe { vslot(self_ptr, 8) };
    let r = unsafe {
        map_fn(
            self_ptr,
            a.sub_resource,
            a.read_range as usize as *const c_void,
            if at.is_null() { ptr::null_mut() } else { &raw mut ptr },
        )
    };
    #[cfg(not(test))]
    let r = {
        let mut r = r;
        if r >= 0 && !at.is_null() {
            let (mut blob, mut off) = (0u64, 0u64);
            if unsafe { mn_d3d_arena_of(ptr, &raw mut blob, &raw mut off) } != 0 {
                if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
                    eprintln!("mn-d3d: error: ID3D12Resource::Map: memory outside the arenas");
                }
                let unmap_fn: unsafe extern "C" fn(*mut c_void, u32, *const c_void) =
                    unsafe { vslot(self_ptr, 9) };
                unsafe { unmap_fn(self_ptr, a.sub_resource, ptr::null()) };
                r = E_FAIL;
            } else {
                // SAFETY: Guest output is 16 bytes for `(blob_id, offset)`.
                unsafe {
                    ptr::write_unaligned(at, blob);
                    ptr::write_unaligned(at.add(1), off);
                }
            }
        }
        r
    };
    #[cfg(test)]
    let _ = (&SAID, ptr, E_FAIL);
    unsafe { record_hr(&mut a.ret, r) };
    0
}

#[inline]
#[cfg(not(test))]
unsafe fn raise_later(fence: *mut c_void, value: u64) {
    if fence.is_null() {
        return;
    }
    let relay = unsafe { mn_d3d_fence_relay(fence, value) };
    if !relay.is_null() {
        // SAFETY: `SetEventOnCompletion` is slot 9 on both `ID3D12Fence` and `ID3D11Fence`.
        let set_event: unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> i32 =
            unsafe { vslot(fence, 9) };
        unsafe {
            set_event(fence, value, relay);
            mn_d3d_relay_done(relay);
        }
    }
}

/// Creates a native `ID3D12Fence` and allocates its guest-visible mirror slot in `aux[0]`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12Device_CreateFence`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_create_fence_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPCreateFence12`.
    let a = unsafe { &mut *params.cast::<MnPCreateFence12>() };
    let dev = a.self_ as usize as *mut c_void;
    let riid = a.riid as usize as *const c_void;
    // SAFETY: `ID3D12Device::CreateFence` = slot 36.
    let create: unsafe extern "C" fn(*mut c_void, u64, u32, *const c_void, *mut *mut c_void) -> i32 =
        unsafe { vslot(dev, 36) };
    let mut fence_ptr = ptr::null_mut();
    let r = unsafe { create(dev, a.initial_value, a.flags, riid, &raw mut fence_ptr) };
    a.fence = fence_ptr as usize as u64;
    a.aux[0] = u64::MAX;
    #[cfg(not(test))]
    if r >= 0 && !fence_ptr.is_null() {
        unsafe {
            mn_d3d_answers(fence_ptr, mn_d3d_iface_of(riid), a.fence_ifaces.as_mut_ptr());
            a.aux[0] = mn_d3d_fence_new(mn_d3d_current_ctx(), fence_ptr, a.initial_value);
        }
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// CPU-signals a native `ID3D12Fence` and updates its mirror slot immediately.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12Fence_Signal`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_fence_signal_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPFenceSignal`.
    let a = unsafe { &mut *params.cast::<MnPFenceSignal>() };
    let fence = a.self_ as usize as *mut c_void;
    // SAFETY: `ID3D12Fence::Signal` = slot 10, `GetCompletedValue` = slot 8.
    let signal: unsafe extern "C" fn(*mut c_void, u64) -> i32 = unsafe { vslot(fence, 10) };
    let r = unsafe { signal(fence, a.value) };
    #[cfg(not(test))]
    if r >= 0 {
        let completed = unsafe { mn_d3d_fence_completed(fence) };
        unsafe { mn_d3d_fence_set(fence, completed) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// GPU-signals a native `ID3D12Fence` via `ID3D12CommandQueue::Signal` and installs a mirror relay.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12CommandQueue_Signal`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_queue_signal_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPQueueSignal`.
    let a = unsafe { &mut *params.cast::<MnPQueueSignal>() };
    let queue = a.self_ as usize as *mut c_void;
    let fence = a.fence as usize as *mut c_void;
    // SAFETY: `ID3D12CommandQueue::Signal` = slot 14.
    let signal: unsafe extern "C" fn(*mut c_void, *mut c_void, u64) -> i32 =
        unsafe { vslot(queue, 14) };
    let r = unsafe { signal(queue, fence, a.value) };
    #[cfg(not(test))]
    if r >= 0 {
        unsafe { raise_later(fence, a.value) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Forwards `ID3D12Device3::EnqueueMakeResident` and attaches a mirror relay to `fence`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12Device3_EnqueueMakeResident`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_enqueue_resident_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPEnqueueResident`.
    let a = unsafe { &mut *params.cast::<MnPEnqueueResident>() };
    let dev = a.self_ as usize as *mut c_void;
    let fence = a.fence as usize as *mut c_void;
    // SAFETY: `ID3D12Device3::EnqueueMakeResident` = slot 50.
    let enq: unsafe extern "C" fn(*mut c_void, u32, u32, *const *mut c_void, *mut c_void, u64) -> i32 =
        unsafe { vslot(dev, 50) };
    let r = unsafe {
        enq(
            dev,
            a.flags,
            a.num_objects,
            a.objects as usize as *const *mut c_void,
            fence,
            a.fence_value,
        )
    };
    #[cfg(not(test))]
    if r >= 0 {
        unsafe { raise_later(fence, a.fence_value) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Forwards `ID3D12Fence::SetEventOnCompletion` through a host relay event.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12Fence_SetEventOnCompletion`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_set_event_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPSetEvent`.
    let a = unsafe { &mut *params.cast::<MnPSetEvent>() };
    let fence = a.self_ as usize as *mut c_void;
    #[cfg(not(test))]
    let relay = if a.event != 0 {
        unsafe { mn_d3d_event_relay_fence(mn_d3d_current_ctx(), fence, a.value, a.event) }
    } else {
        ptr::null_mut()
    };
    #[cfg(test)]
    let relay: *mut c_void = ptr::null_mut();
    let r = if !relay.is_null() {
        // SAFETY: `ID3D12Fence::SetEventOnCompletion` = slot 9.
        let set_ev: unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> i32 =
            unsafe { vslot(fence, 9) };
        unsafe { set_ev(fence, a.value, relay) }
    } else {
        let _ = fence;
        E_INVALIDARG
    };
    #[cfg(not(test))]
    if !relay.is_null() {
        unsafe { mn_d3d_relay_done(relay) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Forwards `ID3D12Device1::SetEventOnMultipleFenceCompletion` through a host relay event.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12Device1_SetEventOnMultipleFenceCompletion`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_set_event_multi_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPSetEventMulti`.
    let a = unsafe { &mut *params.cast::<MnPSetEventMulti>() };
    let dev = a.self_ as usize as *mut c_void;
    let fences = a.fences as usize as *const *mut c_void;
    let values = a.values as usize as *const u64;
    #[cfg(not(test))]
    let relay = if a.event != 0 {
        unsafe {
            mn_d3d_event_relay_multi(
                mn_d3d_current_ctx(),
                fences,
                values,
                a.fence_count,
                c_int::from((a.flags & D3D12_MULTIPLE_FENCE_WAIT_FLAG_ANY) != 0),
                a.event,
            )
        }
    } else {
        ptr::null_mut()
    };
    #[cfg(test)]
    let relay: *mut c_void = ptr::null_mut();
    let r = if !relay.is_null() {
        // SAFETY: `ID3D12Device1::SetEventOnMultipleFenceCompletion` = slot 45.
        let set_multi: unsafe extern "C" fn(
            *mut c_void,
            *const *mut c_void,
            *const u64,
            u32,
            u32,
            *mut c_void,
        ) -> i32 = unsafe { vslot(dev, 45) };
        unsafe { set_multi(dev, fences, values, a.fence_count, a.flags, relay) }
    } else {
        let _ = (dev, fences, values, D3D12_MULTIPLE_FENCE_WAIT_FLAG_ANY);
        E_INVALIDARG
    };
    #[cfg(not(test))]
    if !relay.is_null() {
        unsafe { mn_d3d_relay_done(relay) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

// ---- D3D11 fence & flush stubs ----

/// Creates a native `ID3D11Fence` and allocates its mirror slot in `aux[0]`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11Device5_CreateFence`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_create_fence11_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPCreateFence11`.
    let a = unsafe { &mut *params.cast::<MnPCreateFence11>() };
    let dev = a.self_ as usize as *mut c_void;
    let iid = a.iid as usize as *const c_void;
    // SAFETY: `ID3D11Device5::CreateFence` = slot 68.
    let create: unsafe extern "C" fn(*mut c_void, u64, u32, *const c_void, *mut *mut c_void) -> i32 =
        unsafe { vslot(dev, 68) };
    let mut fence_ptr = ptr::null_mut();
    let r = unsafe { create(dev, a.initial_value, a.flags, iid, &raw mut fence_ptr) };
    a.fence = fence_ptr as usize as u64;
    a.aux[0] = u64::MAX;
    #[cfg(not(test))]
    if r >= 0 && !fence_ptr.is_null() {
        unsafe {
            mn_d3d_answers(fence_ptr, mn_d3d_iface_of(iid), a.fence_ifaces.as_mut_ptr());
            a.aux[0] = mn_d3d_fence_new(mn_d3d_current_ctx(), fence_ptr, a.initial_value);
        }
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// GPU-signals a native `ID3D11Fence` via `ID3D11DeviceContext4::Signal` and installs a mirror relay.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11DeviceContext4_Signal`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_context_signal_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPContextSignal11`.
    let a = unsafe { &mut *params.cast::<MnPContextSignal11>() };
    let ctx = a.self_ as usize as *mut c_void;
    let fence = a.fence as usize as *mut c_void;
    // SAFETY: `ID3D11DeviceContext4::Signal` = slot 147.
    let signal: unsafe extern "C" fn(*mut c_void, *mut c_void, u64) -> i32 =
        unsafe { vslot(ctx, 147) };
    let r = unsafe { signal(ctx, fence, a.value) };
    #[cfg(not(test))]
    if r >= 0 {
        unsafe { raise_later(fence, a.value) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Forwards `ID3D11Fence::SetEventOnCompletion` through a host relay event.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11Fence_SetEventOnCompletion`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_set_event11_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPSetEvent`.
    let a = unsafe { &mut *params.cast::<MnPSetEvent>() };
    let fence = a.self_ as usize as *mut c_void;
    #[cfg(not(test))]
    let relay = if a.event != 0 {
        unsafe { mn_d3d_event_relay_fence(mn_d3d_current_ctx(), fence, a.value, a.event) }
    } else {
        ptr::null_mut()
    };
    #[cfg(test)]
    let relay: *mut c_void = ptr::null_mut();
    let r = if !relay.is_null() {
        // SAFETY: `ID3D11Fence::SetEventOnCompletion` = slot 9.
        let set_ev: unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> i32 =
            unsafe { vslot(fence, 9) };
        unsafe { set_ev(fence, a.value, relay) }
    } else {
        let _ = fence;
        E_INVALIDARG
    };
    #[cfg(not(test))]
    if !relay.is_null() {
        unsafe { mn_d3d_relay_done(relay) };
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Forwards `ID3D11DeviceContext3::Flush1` with an optional host relay event.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11DeviceContext3_Flush1`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_flush1_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPFlush1`.
    let a = unsafe { &mut *params.cast::<MnPFlush1>() };
    let ctx = a.self_ as usize as *mut c_void;
    #[cfg(not(test))]
    let relay = if a.event != 0 {
        mn_d3d_event_relay(mn_d3d_current_ctx(), a.event)
    } else {
        ptr::null_mut()
    };
    #[cfg(test)]
    let relay: *mut c_void = ptr::null_mut();
    // SAFETY: `ID3D11DeviceContext3::Flush1` = slot 144.
    let flush1: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) = unsafe { vslot(ctx, 144) };
    unsafe { flush1(ctx, a.context_type, relay) };
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        {
            if !relay.is_null() {
                unsafe { mn_d3d_relay_done(relay) };
            }
            return unsafe { mn_d3d_not_in_dxmt(current_call_id(), ptr::null_mut()) };
        }
    }
    #[cfg(not(test))]
    if !relay.is_null() {
        unsafe { mn_d3d_relay_done(relay) };
    }
    0
}

// ---- CheckFeatureSupport & DXGI WCHAR descriptions ----

/// Forwards `ID3D12Device::CheckFeatureSupport`, fixing up `FEATURE_LEVELS` pointers safely.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D12Device_CheckFeatureSupport`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_check_feature_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPCheckFeature`.
    let a = unsafe { &mut *params.cast::<MnPCheckFeature>() };
    let dev = a.self_ as usize as *mut c_void;
    let data = a.feature_data as usize as *mut u8;
    let mut size = a.feature_data_size;
    if a.feature == D3D12_FEATURE_FEATURE_LEVELS {
        if data.is_null() || a.aux[0] != size_of::<D3d12FeatureDataFeatureLevels>() as u64 {
            unsafe { record_hr(&mut a.ret, E_INVALIDARG) };
            return 0;
        }
        // SAFETY: `data` has at least `size_of::<D3d12FeatureDataFeatureLevels>()` bytes (`aux[0]`).
        let levels = unsafe { &mut *data.cast::<D3d12FeatureDataFeatureLevels>() };
        let needed = (size_of::<D3d12FeatureDataFeatureLevels>() as u64)
            .saturating_add(4u64.saturating_mul(u64::from(levels.num_feature_levels)));
        if (size as u64) < needed {
            unsafe { record_hr(&mut a.ret, E_INVALIDARG) };
            return 0;
        }
        // SAFETY: Requested array follows immediately after `levels` inside `data`.
        levels.p_feature_levels_requested =
            unsafe { data.add(size_of::<D3d12FeatureDataFeatureLevels>()).cast::<u32>() };
        size = size_of::<D3d12FeatureDataFeatureLevels>() as u32;
    }
    // SAFETY: `ID3D12Device::CheckFeatureSupport` = slot 13.
    let check: unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32) -> i32 =
        unsafe { vslot(dev, 13) };
    let r = unsafe { check(dev, a.feature, data.cast::<c_void>(), size) };
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Converts a host DXGI description struct (UTF-32 `WCHAR` prefix + tail fields) into the guest
/// layout (UTF-16 `WCHAR` prefix under VM, or raw copy under `d3d-loopback`).
unsafe fn to_guest_desc(native: &[u8], wchars: usize, out: *mut u8) {
    if GUEST_WCHAR == 4 {
        // SAFETY: Caller guarantees `out` holds `native.len()` bytes.
        unsafe { ptr::copy_nonoverlapping(native.as_ptr(), out, native.len()) };
        return;
    }
    // SAFETY: Guest `WCHAR[wchars]` prefix is `2 * wchars` bytes in `out`.
    let dst_u16 = unsafe { core::slice::from_raw_parts_mut(out.cast::<u16>(), wchars) };
    dst_u16.fill(0);
    let mut k = 0usize;
    for i in 0..wchars {
        let mut c = u32::from_ne_bytes(native[i * 4..(i + 1) * 4].try_into().unwrap());
        if c == 0 {
            break;
        }
        if c >= 0x10000 && k + 2 < wchars {
            c -= 0x10000;
            dst_u16[k] = (0xd800 + (c >> 10)) as u16;
            dst_u16[k + 1] = (0xdc00 + (c & 0x3ff)) as u16;
            k += 2;
        } else if c < 0x10000 && k + 1 < wchars {
            dst_u16[k] = c as u16;
            k += 1;
        }
    }
    let tail_off = 4 * wchars;
    let tail_len = native.len() - tail_off;
    // SAFETY: Guest tail follows `2 * wchars` UTF-16 code units.
    unsafe {
        ptr::copy_nonoverlapping(native.as_ptr().add(tail_off), out.add(2 * wchars), tail_len);
    }
}

macro_rules! desc_stub {
    ($fn_name:ident, $slot:expr, $native_bytes:expr, $wchars:expr) => {
        /// Forwards a DXGI `GetDesc*` method and translates its wide string prefix to guest format.
        ///
        /// # Safety
        /// `params` must point to the corresponding `mn_d3d_p_*` struct.
        #[cfg_attr(not(test), unsafe(no_mangle))]
        pub unsafe extern "C" fn $fn_name(params: *mut c_void) -> u32 {
            // SAFETY: Caller guarantees `params` matches `MnPDesc`.
            let a = unsafe { &mut *params.cast::<MnPDesc>() };
            let self_ptr = a.self_ as usize as *mut c_void;
            #[repr(C, align(8))]
            struct Buf([u8; $native_bytes]);
            let mut native = Buf([0u8; $native_bytes]);
            let get_desc: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32 =
                unsafe { vslot(self_ptr, $slot) };
            let out_ptr = if a.desc == 0 {
                ptr::null_mut()
            } else {
                native.0.as_mut_ptr().cast::<c_void>()
            };
            let r = unsafe { get_desc(self_ptr, out_ptr) };
            if r >= 0 && a.desc != 0 {
                unsafe { to_guest_desc(&native.0, $wchars, a.desc as usize as *mut u8) };
            }
            unsafe { record_hr(&mut a.ret, r) };
            0
        }
    };
}

desc_stub!(mn_d3d_adapter_desc_stub, 8, 560, 128);
desc_stub!(mn_d3d_adapter_desc1_stub, 10, 568, 128);
desc_stub!(mn_d3d_adapter_desc2_stub, 11, 576, 128);
desc_stub!(mn_d3d_adapter_desc3_stub, 18, 576, 128);
desc_stub!(mn_d3d_output_desc_stub, 7, 160, 32);
desc_stub!(mn_d3d_output_desc1_stub, 27, 216, 32);

// ---- D3D11 / D3D10 resource descriptions, creation, updates, maps, pieces ----

unsafe fn unpacked(flat: *const u8, len: u64, res: &MnRes) -> Option<Vec<D3d11SubresourceData>> {
    if flat.is_null() || len < 8 {
        return None;
    }
    // SAFETY: `len >= 8` and `flat` is non-null.
    let n = unsafe { ptr::read_unaligned(flat.cast::<u32>()) };
    if n != subresources(res) || (len - 8) / (size_of::<MnD3dSub>() as u64) < u64::from(n) {
        return None;
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..usize::from(u16::try_from(n).ok()?) {
        // SAFETY: Bounds checked via `(len - 8) / size_of::<MnD3dSub>() >= n`.
        let sub = unsafe {
            ptr::read_unaligned(
                flat.add(8 + i * size_of::<MnD3dSub>()).cast::<MnD3dSub>(),
            )
        };
        let off = u64::from(sub.offset);
        if off > len || !data_fits(res, i as u32, None, sub.pitch, sub.slice, len - off) {
            return None;
        }
        out.push(D3d11SubresourceData {
            // SAFETY: `off <= len`.
            sys_mem: unsafe { flat.add(sub.offset as usize).cast::<c_void>() },
            sys_mem_pitch: sub.pitch,
            sys_mem_slice_pitch: sub.slice,
        });
    }
    Some(out)
}

#[inline]
fn described_buf11(d: &D3d11BufferDesc) -> MnRes {
    res_of(1, 0, d.byte_width, 1, 1, 1, 1)
}
#[inline]
fn described_tex1d(d: &D3d11Texture1dDesc) -> MnRes {
    res_of(2, d.format, d.width, 1, 1, d.mip_levels, d.array_size)
}
#[inline]
fn described_tex2d(d: &D3d11Texture2dDesc) -> MnRes {
    res_of(3, d.format, d.width, d.height, 1, d.mip_levels, d.array_size)
}
#[inline]
fn described_tex2d1(d: &D3d11Texture2dDesc1) -> MnRes {
    res_of(3, d.format, d.width, d.height, 1, d.mip_levels, d.array_size)
}
#[inline]
fn described_tex3d(d: &D3d11Texture3dDesc) -> MnRes {
    res_of(4, d.format, d.width, d.height, d.depth, d.mip_levels, 1)
}
#[inline]
fn described_tex3d1(d: &D3d11Texture3dDesc1) -> MnRes {
    res_of(4, d.format, d.width, d.height, d.depth, d.mip_levels, 1)
}
#[inline]
fn described_buf10(d: &D3d10BufferDesc) -> MnRes {
    res_of(1, 0, d.byte_width, 1, 1, 1, 1)
}

unsafe fn host_described<Desc: Copy>(
    res: *mut c_void,
    iid: &[u8; 16],
    slot: usize,
    to_res: fn(&Desc) -> MnRes,
) -> Option<MnRes> {
    let mut obj = ptr::null_mut();
    if unsafe { mn_d3d_native_query(res, iid.as_ptr(), &raw mut obj) } < 0 || obj.is_null() {
        return None;
    }
    // SAFETY: Caller specifies exact `GetDesc` vtable slot for this interface.
    let get_desc: unsafe extern "C" fn(*mut c_void, *mut Desc) = unsafe { vslot(obj, slot) };
    let mut desc = core::mem::MaybeUninit::<Desc>::zeroed();
    unsafe {
        get_desc(obj, desc.as_mut_ptr());
        mn_d3d_native_release(obj);
    }
    // SAFETY: `GetDesc` writes the entire struct.
    Some(to_res(unsafe { &desc.assume_init() }))
}

unsafe fn host_res11(res: *mut c_void) -> Option<MnRes> {
    unsafe {
        host_described(res, &IID_ID3D11_BUFFER, 10, described_buf11)
            .or_else(|| host_described(res, &IID_ID3D11_TEXTURE1D, 10, described_tex1d))
            .or_else(|| host_described(res, &IID_ID3D11_TEXTURE2D, 10, described_tex2d))
            .or_else(|| host_described(res, &IID_ID3D11_TEXTURE3D, 10, described_tex3d))
    }
}

unsafe fn host_res10(res: *mut c_void) -> Option<MnRes> {
    unsafe {
        host_described(res, &IID_ID3D10_BUFFER, 12, described_buf10)
            .or_else(|| host_described(res, &IID_ID3D10_TEXTURE1D, 12, described_tex1d))
            .or_else(|| host_described(res, &IID_ID3D10_TEXTURE2D, 12, described_tex2d))
            .or_else(|| host_described(res, &IID_ID3D10_TEXTURE3D, 12, described_tex3d))
    }
}

macro_rules! create_stub {
    ($fn_name:ident, $slot:expr, $desc_ty:ty, $to_res:expr, $iface_iid:expr) => {
        /// Forwards a D3D11/D3D10 resource creation call after validating packed subresource bounds.
        ///
        /// # Safety
        /// `params` must point to the corresponding `mn_d3d_p_*` struct.
        #[cfg_attr(not(test), unsafe(no_mangle))]
        pub unsafe extern "C" fn $fn_name(params: *mut c_void) -> u32 {
            // SAFETY: Caller guarantees `params` matches `MnPCreate11`.
            let a = unsafe { &mut *params.cast::<MnPCreate11>() };
            if a.desc == 0 {
                unsafe { record_hr(&mut a.ret, E_INVALIDARG) };
                return 0;
            }
            // SAFETY: `a.desc` is non-null and points to host copy of descriptor.
            let d = unsafe { ptr::read_unaligned(a.desc as usize as *const $desc_ty) };
            let subs = if a.initial_data != 0 {
                let res = $to_res(&d);
                let Some(v) = (unsafe { unpacked(a.initial_data as usize as *const u8, a.aux[0], &res) })
                else {
                    unsafe { record_hr(&mut a.ret, E_INVALIDARG) };
                    return 0;
                };
                Some(v)
            } else {
                None
            };
            let dev = a.self_ as usize as *mut c_void;
            let create: unsafe extern "C" fn(
                *mut c_void,
                *const $desc_ty,
                *const D3d11SubresourceData,
                *mut *mut c_void,
            ) -> i32 = unsafe { vslot(dev, $slot) };
            let init_ptr = subs.as_ref().map_or(ptr::null(), |v| v.as_ptr());
            let mut out_ptr = ptr::null_mut();
            let r = unsafe { create(dev, &raw const d, init_ptr, &raw mut out_ptr) };
            a.out = out_ptr as usize as u64;
            if unsafe { not_impl_hit() } {
                #[cfg(not(test))]
                return unsafe { mn_d3d_not_in_dxmt(current_call_id(), &raw mut a.ret) };
            }
            #[cfg(not(test))]
            {
                if r >= 0 && !out_ptr.is_null() {
                    let which = unsafe { mn_d3d_iface_of($iface_iid.as_ptr().cast::<c_void>()) };
                    unsafe { mn_d3d_answers(out_ptr, which, a.out_ifaces.as_mut_ptr()) };
                }
                a.aux[1] = mn_d3d_memory_largest();
            }
            #[cfg(test)]
            let _ = $iface_iid;
            unsafe { record_hr(&mut a.ret, r) };
            0
        }
    };
}

create_stub!(mn_d3d_create_buffer11_stub, 3, D3d11BufferDesc, described_buf11, IID_ID3D11_BUFFER);
create_stub!(mn_d3d_create_tex1d11_stub, 4, D3d11Texture1dDesc, described_tex1d, IID_ID3D11_TEXTURE1D);
create_stub!(mn_d3d_create_tex2d11_stub, 5, D3d11Texture2dDesc, described_tex2d, IID_ID3D11_TEXTURE2D);
create_stub!(mn_d3d_create_tex3d11_stub, 6, D3d11Texture3dDesc, described_tex3d, IID_ID3D11_TEXTURE3D);
create_stub!(mn_d3d_create_tex2d1_11_stub, 54, D3d11Texture2dDesc1, described_tex2d1, IID_ID3D11_TEXTURE2D1);
create_stub!(mn_d3d_create_tex3d1_11_stub, 55, D3d11Texture3dDesc1, described_tex3d1, IID_ID3D11_TEXTURE3D1);
create_stub!(mn_d3d_create_buffer10_stub, 71, D3d10BufferDesc, described_buf10, IID_ID3D10_BUFFER);
create_stub!(mn_d3d_create_tex1d10_stub, 72, D3d11Texture1dDesc, described_tex1d, IID_ID3D10_TEXTURE1D);
create_stub!(mn_d3d_create_tex2d10_stub, 73, D3d11Texture2dDesc, described_tex2d, IID_ID3D10_TEXTURE2D);
create_stub!(mn_d3d_create_tex3d10_stub, 74, D3d11Texture3dDesc, described_tex3d, IID_ID3D10_TEXTURE3D);

/// Validates and forwards `ID3D11DeviceContext::UpdateSubresource`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11DeviceContext_UpdateSubresource`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_update11_stub(params: *mut c_void) -> u32 {
    static SAID: AtomicI32 = AtomicI32::new(0);
    // SAFETY: Caller guarantees `params` matches `MnPUpdate`.
    let a = unsafe { &mut *params.cast::<MnPUpdate>() };
    let res = a.dst_resource as usize as *mut c_void;
    let mut b = D3d11Box::default();
    let has_box = a.dst_box != 0;
    if has_box {
        // SAFETY: `a.dst_box` holds `D3d11Box`.
        b = unsafe { ptr::read_unaligned(a.dst_box as usize as *const D3d11Box) };
    }
    let Some(r) = (if res.is_null() || a.src_data == 0 {
        None
    } else {
        unsafe { host_res11(res) }
    }) else {
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: ID3D11DeviceContext_UpdateSubresource: data short of what it updates, refused");
        }
        return 0;
    };
    if !data_fits(
        &r,
        a.dst_subresource,
        if has_box { Some(&b) } else { None },
        a.src_row_pitch,
        a.src_depth_pitch,
        a.aux[0],
    ) {
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: ID3D11DeviceContext_UpdateSubresource: data short of what it updates, refused");
        }
        return 0;
    }
    let ctx = a.self_ as usize as *mut c_void;
    // SAFETY: `ID3D11DeviceContext::UpdateSubresource` = slot 48.
    let update: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const D3d11Box,
        *const c_void,
        u32,
        u32,
    ) = unsafe { vslot(ctx, 48) };
    unsafe {
        update(
            ctx,
            res,
            a.dst_subresource,
            if has_box { &raw const b } else { ptr::null() },
            a.src_data as usize as *const c_void,
            a.src_row_pitch,
            a.src_depth_pitch,
        );
    }
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        return unsafe { mn_d3d_not_in_dxmt(current_call_id(), ptr::null_mut()) };
    }
    0
}

/// Validates and forwards `ID3D11DeviceContext1::UpdateSubresource1`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11DeviceContext1_UpdateSubresource1`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_update1_11_stub(params: *mut c_void) -> u32 {
    static SAID: AtomicI32 = AtomicI32::new(0);
    // SAFETY: Caller guarantees `params` matches `MnPUpdate1`.
    let a = unsafe { &mut *params.cast::<MnPUpdate1>() };
    let res = a.dst_resource as usize as *mut c_void;
    let mut b = D3d11Box::default();
    let has_box = a.dst_box != 0;
    if has_box {
        b = unsafe { ptr::read_unaligned(a.dst_box as usize as *const D3d11Box) };
    }
    let Some(r) = (if res.is_null() || a.src_data == 0 {
        None
    } else {
        unsafe { host_res11(res) }
    }) else {
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: ID3D11DeviceContext1_UpdateSubresource1: data short of what it updates, refused");
        }
        return 0;
    };
    if !data_fits(
        &r,
        a.dst_subresource,
        if has_box { Some(&b) } else { None },
        a.src_row_pitch,
        a.src_depth_pitch,
        a.aux[0],
    ) {
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: ID3D11DeviceContext1_UpdateSubresource1: data short of what it updates, refused");
        }
        return 0;
    }
    let ctx = a.self_ as usize as *mut c_void;
    // SAFETY: `ID3D11DeviceContext1::UpdateSubresource1` = slot 116.
    let update: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const D3d11Box,
        *const c_void,
        u32,
        u32,
        u32,
    ) = unsafe { vslot(ctx, 116) };
    unsafe {
        update(
            ctx,
            res,
            a.dst_subresource,
            if has_box { &raw const b } else { ptr::null() },
            a.src_data as usize as *const c_void,
            a.src_row_pitch,
            a.src_depth_pitch,
            a.copy_flags,
        );
    }
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        return unsafe { mn_d3d_not_in_dxmt(current_call_id(), ptr::null_mut()) };
    }
    0
}

/// Validates and forwards `ID3D10Device::UpdateSubresource`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D10Device_UpdateSubresource`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_update10_stub(params: *mut c_void) -> u32 {
    static SAID: AtomicI32 = AtomicI32::new(0);
    // SAFETY: Caller guarantees `params` matches `MnPUpdate`.
    let a = unsafe { &mut *params.cast::<MnPUpdate>() };
    let res = a.dst_resource as usize as *mut c_void;
    let mut b = D3d11Box::default();
    let has_box = a.dst_box != 0;
    if has_box {
        b = unsafe { ptr::read_unaligned(a.dst_box as usize as *const D3d11Box) };
    }
    let Some(r) = (if res.is_null() || a.src_data == 0 {
        None
    } else {
        unsafe { host_res10(res) }
    }) else {
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: ID3D10Device_UpdateSubresource: data short of what it updates, refused");
        }
        return 0;
    };
    if !data_fits(
        &r,
        a.dst_subresource,
        if has_box { Some(&b) } else { None },
        a.src_row_pitch,
        a.src_depth_pitch,
        a.aux[0],
    ) {
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: ID3D10Device_UpdateSubresource: data short of what it updates, refused");
        }
        return 0;
    }
    let dev = a.self_ as usize as *mut c_void;
    // SAFETY: `ID3D10Device::UpdateSubresource` = slot 34.
    let update: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const D3d11Box,
        *const c_void,
        u32,
        u32,
    ) = unsafe { vslot(dev, 34) };
    unsafe {
        update(
            dev,
            res,
            a.dst_subresource,
            if has_box { &raw const b } else { ptr::null() },
            a.src_data as usize as *const c_void,
            a.src_row_pitch,
            a.src_depth_pitch,
        );
    }
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        return unsafe { mn_d3d_not_in_dxmt(current_call_id(), ptr::null_mut()) };
    }
    0
}

#[cfg(not(test))]
unsafe fn room_for(alloc: u64) -> bool {
    if alloc == 0 || mn_d3d_arena_fits(mn_d3d_current_ctx(), alloc) != 0 {
        return true;
    }
    mn_d3d_memory_want(alloc);
    false
}

#[cfg(test)]
unsafe fn room_for(_alloc: u64) -> bool {
    true
}

#[cfg(not(test))]
unsafe fn located(ptr: *mut c_void, aux: &mut [u64; 2]) -> bool {
    if unsafe { mn_d3d_arena_of(ptr, &raw mut aux[0], &raw mut aux[1]) } == 0 {
        return true;
    }
    #[cfg(feature = "d3d-loopback")]
    {
        aux[0] = ptr as usize as u64;
        aux[1] = u64::MAX;
        true
    }
    #[cfg(not(feature = "d3d-loopback"))]
    {
        static SAID: AtomicI32 = AtomicI32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("mn-d3d: error: a D3D11 or D3D10 map: memory outside the arenas");
        }
        false
    }
}

#[cfg(test)]
unsafe fn located(_ptr: *mut c_void, _aux: &mut [u64; 2]) -> bool {
    false
}

/// Forwards `ID3D11DeviceContext::Map`, ensuring any rename stays inside guest arenas.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D11DeviceContext_Map`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_map11_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPMap11`.
    let a = unsafe { &mut *params.cast::<MnPMap11>() };
    let ctx = a.self_ as usize as *mut c_void;
    let res = a.resource as usize as *mut c_void;
    if !unsafe { room_for(a.aux[0]) } {
        return 0;
    }
    let mut m = D3d11MappedSubresource::default();
    // SAFETY: `ID3D11DeviceContext::Map` = slot 14, `Unmap` = slot 15.
    let map_fn: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u32,
        u32,
        u32,
        *mut D3d11MappedSubresource,
    ) -> i32 = unsafe { vslot(ctx, 14) };
    let mut r = unsafe {
        map_fn(
            ctx,
            res,
            a.subresource,
            a.map_type,
            a.map_flags,
            if a.mapped_resource == 0 {
                ptr::null_mut()
            } else {
                &raw mut m
            },
        )
    };
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        return unsafe { mn_d3d_not_in_dxmt(current_call_id(), &raw mut a.ret) };
    }
    if r >= 0 && a.mapped_resource != 0 {
        if !unsafe { located(m.data, &mut a.aux) } {
            let unmap_fn: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) =
                unsafe { vslot(ctx, 15) };
            unsafe { unmap_fn(ctx, res, a.subresource) };
            r = E_FAIL;
        } else {
            // SAFETY: Guest provided `D3D11_MAPPED_SUBRESOURCE` destination (16 bytes).
            unsafe { ptr::write_unaligned(a.mapped_resource as usize as *mut D3d11MappedSubresource, m) };
        }
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

/// Forwards `ID3D10Buffer::Map`, checking arena room and writing `(blob, offset)` into `aux`.
///
/// # Safety
/// `params` must point to `mn_d3d_p_ID3D10Buffer_Map`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_map10_buffer_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPMap10Buffer`.
    let a = unsafe { &mut *params.cast::<MnPMap10Buffer>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    if !unsafe { room_for(a.aux[0]) } {
        return 0;
    }
    let mut ptr_out: *mut c_void = ptr::null_mut();
    // SAFETY: `ID3D10Buffer::Map` = slot 10, `Unmap` = slot 11.
    let map_fn: unsafe extern "C" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
        unsafe { vslot(self_ptr, 10) };
    let mut r = unsafe {
        map_fn(
            self_ptr,
            a.map_type,
            a.map_flags,
            if a.out == 0 { ptr::null_mut() } else { &raw mut ptr_out },
        )
    };
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        return unsafe { mn_d3d_not_in_dxmt(current_call_id(), &raw mut a.ret) };
    }
    if r >= 0 && a.out != 0 {
        if !unsafe { located(ptr_out, &mut a.aux) } {
            let unmap_fn: unsafe extern "C" fn(*mut c_void) = unsafe { vslot(self_ptr, 11) };
            unsafe { unmap_fn(self_ptr) };
            r = E_FAIL;
        } else {
            unsafe { ptr::write_unaligned(a.out as usize as *mut *mut c_void, ptr_out) };
        }
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

macro_rules! map10_tex_stub {
    ($fn_name:ident, $out_ty:ty) => {
        /// Forwards `ID3D10Texture*::Map`, checking arena room and writing `(blob, offset)`.
        ///
        /// # Safety
        /// `params` must point to `MnPMap10Tex`.
        #[cfg_attr(not(test), unsafe(no_mangle))]
        pub unsafe extern "C" fn $fn_name(params: *mut c_void) -> u32 {
            // SAFETY: Caller guarantees `params` matches `MnPMap10Tex`.
            let a = unsafe { &mut *params.cast::<MnPMap10Tex>() };
            let self_ptr = a.self_ as usize as *mut c_void;
            if !unsafe { room_for(a.aux[0]) } {
                return 0;
            }
            let mut m = core::mem::MaybeUninit::<$out_ty>::zeroed();
            let map_fn: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut $out_ty) -> i32 =
                unsafe { vslot(self_ptr, 10) };
            let mut r = unsafe {
                map_fn(
                    self_ptr,
                    a.subresource,
                    a.map_type,
                    a.map_flags,
                    if a.out == 0 { ptr::null_mut() } else { m.as_mut_ptr() },
                )
            };
            if unsafe { not_impl_hit() } {
                #[cfg(not(test))]
                return unsafe { mn_d3d_not_in_dxmt(current_call_id(), &raw mut a.ret) };
            }
            if r >= 0 && a.out != 0 {
                // SAFETY: `Map` succeeded and wrote `$out_ty`, whose first word is `pData`.
                let m_val = unsafe { m.assume_init() };
                let pdata = unsafe { *(&raw const m_val).cast::<*mut c_void>() };
                if !unsafe { located(pdata, &mut a.aux) } {
                    let unmap_fn: unsafe extern "C" fn(*mut c_void, u32) =
                        unsafe { vslot(self_ptr, 11) };
                    unsafe { unmap_fn(self_ptr, a.subresource) };
                    r = E_FAIL;
                } else {
                    unsafe { ptr::write_unaligned(a.out as usize as *mut $out_ty, m_val) };
                }
            }
            unsafe { record_hr(&mut a.ret, r) };
            0
        }
    };
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d10MappedTex1D {
    p_data: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d10MappedTex2D {
    p_data: *mut c_void,
    row_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d10MappedTex3D {
    p_data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

map10_tex_stub!(mn_d3d_map10_tex1d_stub, D3d10MappedTex1D);
map10_tex_stub!(mn_d3d_map10_tex2d_stub, D3d10MappedTex2D);
map10_tex_stub!(mn_d3d_map10_tex3d_stub, D3d10MappedTex3D);

/// Forwards `IMTLD3D11ContextExt2::GetPieces`, translating native CPU pointers to arena offsets.
///
/// # Safety
/// `params` must point to `mn_d3d_p_IMTLD3D11ContextExt2_GetPieces`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_get_pieces_stub(params: *mut c_void) -> u32 {
    // SAFETY: Caller guarantees `params` matches `MnPGetPieces`.
    let a = unsafe { &mut *params.cast::<MnPGetPieces>() };
    let n = if a.count != 0 { a.count } else { 1 };
    let out = a.pieces as usize as *mut MnD3dPiece;
    if out.is_null() || a.count > 1024 || a.aux[0] < (n as u64) * (size_of::<MnD3dPiece>() as u64) {
        unsafe { record_hr(&mut a.ret, E_INVALIDARG) };
        return 0;
    }
    if a.count != 0 {
        if a.aux[1] > u64::MAX / u64::from(a.count) {
            unsafe { record_hr(&mut a.ret, E_OUTOFMEMORY) };
            return 0;
        }
        if !unsafe { room_for(u64::from(a.count) * a.aux[1]) } {
            return 0;
        }
    }
    let mut pieces = vec![MtlD3d11Piece::default(); n as usize];
    let ctx = a.self_ as usize as *mut c_void;
    // SAFETY: `IMTLD3D11ContextExt2::GetPieces` = slot 7.
    let get_pieces: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, *mut MtlD3d11Piece) -> i32 =
        unsafe { vslot(ctx, 7) };
    let r = unsafe {
        get_pieces(
            ctx,
            a.resource as usize as *mut c_void,
            a.subresource,
            a.count,
            pieces.as_mut_ptr(),
        )
    };
    if unsafe { not_impl_hit() } {
        #[cfg(not(test))]
        return unsafe { mn_d3d_not_in_dxmt(current_call_id(), &raw mut a.ret) };
    }
    if r >= 0 {
        for (i, piece) in pieces.iter().enumerate() {
            let mut at = [0u64; 2];
            if !unsafe { located(piece.cpu, &mut at) } {
                at = [0, 0];
            }
            // SAFETY: Guest allocated `n * size_of::<MnD3dPiece>()` bytes in `out`.
            unsafe {
                ptr::write_unaligned(
                    out.add(i),
                    MnD3dPiece {
                        id: piece.id,
                        blob: at[0],
                        offset: at[1],
                        row_pitch: piece.row_pitch,
                        depth_pitch: piece.depth_pitch,
                    },
                );
            }
        }
    }
    unsafe { record_hr(&mut a.ret, r) };
    0
}

// ---- Hot D3D12 fast COM vtable trampolines (skip MTLD3DNotImplemented TLS check) ----

#[repr(C)]
#[derive(Clone, Copy)]
struct FastCpuDescHandle {
    ptr: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FastGpuDescHandle {
    ptr: u64,
}

#[repr(C)]
struct FastPSelfOnly {
    self_: u64,
    ret: u64,
}

#[repr(C)]
struct FastP34 {
    self_: u64,
    ret: u64,
    allocator: u64,
    initial_state: u64,
}

#[repr(C)]
struct FastP36 {
    self_: u64,
    ret: u64,
    vtx: u32,
    inst: u32,
    start_vtx: u32,
    start_inst: u32,
}

#[repr(C)]
struct FastP37 {
    self_: u64,
    ret: u64,
    idx: u32,
    inst: u32,
    start_idx: u32,
    base_vtx: i32,
    start_inst: u32,
}

#[repr(C)]
struct FastP38 {
    self_: u64,
    ret: u64,
    x: u32,
    y: u32,
    z: u32,
}

#[repr(C)]
struct FastPU32 {
    self_: u64,
    ret: u64,
    v: u32,
}

#[repr(C)]
struct FastPU64 {
    self_: u64,
    ret: u64,
    p: u64,
}

#[repr(C)]
struct FastPU32Ptr {
    self_: u64,
    ret: u64,
    count: u32,
    ptr: u64,
}

#[repr(C)]
struct FastPRootTable {
    self_: u64,
    ret: u64,
    idx: u32,
    base_descriptor: u64,
}

#[repr(C)]
struct FastPRootConst {
    self_: u64,
    ret: u64,
    idx: u32,
    data: u32,
    dst_offset: u32,
}

#[repr(C)]
struct FastPRootAddr {
    self_: u64,
    ret: u64,
    idx: u32,
    address: u64,
}

#[repr(C)]
struct FastP68 {
    self_: u64,
    ret: u64,
    start_slot: u32,
    view_count: u32,
    views: u64,
}

#[repr(C)]
struct FastP70 {
    self_: u64,
    ret: u64,
    rt_count: u32,
    rts: u64,
    single_handle: i32,
    dsv: u64,
}

#[repr(C)]
struct FastP75 {
    self_: u64,
    ret: u64,
    resource: u64,
    region: u64,
}

#[repr(C)]
struct FastPQuery {
    self_: u64,
    ret: u64,
    heap: u64,
    qtype: u32,
    index: u32,
}

#[repr(C)]
struct FastP78 {
    self_: u64,
    ret: u64,
    heap: u64,
    qtype: u32,
    start_index: u32,
    query_count: u32,
    dst_buffer: u64,
    aligned_dst_offset: u64,
}

#[repr(C)]
struct FastP83 {
    self_: u64,
    ret: u64,
    sig: u64,
    max_count: u32,
    arg_buf: u64,
    arg_off: u64,
    cnt_buf: u64,
    cnt_off: u64,
}

#[repr(C)]
struct FastPRootConsts {
    self_: u64,
    ret: u64,
    idx: u32,
    count: u32,
    data: u64,
    dst_offset: u32,
}

#[repr(C)]
struct FastPDescView1 {
    self_: u64,
    ret: u64,
    desc: u64,
    descriptor: FastCpuDescHandle,
}

#[repr(C)]
struct FastPDescView2 {
    self_: u64,
    ret: u64,
    resource: u64,
    desc: u64,
    descriptor: FastCpuDescHandle,
}

#[repr(C)]
struct FastPDescView3 {
    self_: u64,
    ret: u64,
    resource: u64,
    counter_resource: u64,
    desc: u64,
    descriptor: FastCpuDescHandle,
}

#[repr(C)]
struct FastP128 {
    self_: u64,
    ret: u64,
    dst_count: u32,
    dst_offs: u64,
    dst_sizes: u64,
    src_count: u32,
    src_offs: u64,
    src_sizes: u64,
    heap_type: u32,
}

#[repr(C)]
struct FastP129 {
    self_: u64,
    ret: u64,
    count: u32,
    dst_off: u64,
    src_off: u64,
    heap_type: u32,
}

unsafe extern "C" fn fast_33(params: *mut c_void) -> u32 {
    let a = unsafe { &mut *params.cast::<FastPSelfOnly>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void) -> i32 = unsafe { vslot(self_ptr, 9) };
    let r = unsafe { f(self_ptr) };
    unsafe { record_hr(&mut a.ret, r) };
    0
}

unsafe extern "C" fn fast_34(params: *mut c_void) -> u32 {
    let a = unsafe { &mut *params.cast::<FastP34>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32 =
        unsafe { vslot(self_ptr, 10) };
    let r = unsafe {
        f(
            self_ptr,
            a.allocator as usize as *mut c_void,
            a.initial_state as usize as *mut c_void,
        )
    };
    unsafe { record_hr(&mut a.ret, r) };
    0
}

unsafe extern "C" fn fast_36(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP36>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) = unsafe { vslot(self_ptr, 12) };
    unsafe { f(self_ptr, a.vtx, a.inst, a.start_vtx, a.start_inst) };
    0
}

unsafe extern "C" fn fast_37(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP37>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, u32, i32, u32) =
        unsafe { vslot(self_ptr, 13) };
    unsafe { f(self_ptr, a.idx, a.inst, a.start_idx, a.base_vtx, a.start_inst) };
    0
}

unsafe extern "C" fn fast_38(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP38>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, u32) = unsafe { vslot(self_ptr, 14) };
    unsafe { f(self_ptr, a.x, a.y, a.z) };
    0
}

unsafe extern "C" fn fast_44(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU32>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32) = unsafe { vslot(self_ptr, 20) };
    unsafe { f(self_ptr, a.v) };
    0
}

unsafe extern "C" fn fast_45(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU32Ptr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, *const c_void) = unsafe { vslot(self_ptr, 21) };
    unsafe { f(self_ptr, a.count, a.ptr as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_46(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU32Ptr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, *const c_void) = unsafe { vslot(self_ptr, 22) };
    unsafe { f(self_ptr, a.count, a.ptr as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_47(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU64>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *const c_void) = unsafe { vslot(self_ptr, 23) };
    unsafe { f(self_ptr, a.p as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_48(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU32>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32) = unsafe { vslot(self_ptr, 24) };
    unsafe { f(self_ptr, a.v) };
    0
}

unsafe extern "C" fn fast_49(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU64>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) = unsafe { vslot(self_ptr, 25) };
    unsafe { f(self_ptr, a.p as usize as *mut c_void) };
    0
}

unsafe extern "C" fn fast_50(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU32Ptr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, *const c_void) = unsafe { vslot(self_ptr, 26) };
    unsafe { f(self_ptr, a.count, a.ptr as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_53(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU64>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) = unsafe { vslot(self_ptr, 29) };
    unsafe { f(self_ptr, a.p as usize as *mut c_void) };
    0
}

unsafe extern "C" fn fast_54(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU64>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) = unsafe { vslot(self_ptr, 30) };
    unsafe { f(self_ptr, a.p as usize as *mut c_void) };
    0
}

unsafe extern "C" fn fast_55(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootTable>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, FastGpuDescHandle) =
        unsafe { vslot(self_ptr, 31) };
    unsafe { f(self_ptr, a.idx, FastGpuDescHandle { ptr: a.base_descriptor }) };
    0
}

unsafe extern "C" fn fast_56(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootTable>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, FastGpuDescHandle) =
        unsafe { vslot(self_ptr, 32) };
    unsafe { f(self_ptr, a.idx, FastGpuDescHandle { ptr: a.base_descriptor }) };
    0
}

unsafe extern "C" fn fast_57(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootConst>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, u32) = unsafe { vslot(self_ptr, 33) };
    unsafe { f(self_ptr, a.idx, a.data, a.dst_offset) };
    0
}

unsafe extern "C" fn fast_58(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootConst>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, u32) = unsafe { vslot(self_ptr, 34) };
    unsafe { f(self_ptr, a.idx, a.data, a.dst_offset) };
    0
}

unsafe extern "C" fn fast_61(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootAddr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u64) = unsafe { vslot(self_ptr, 37) };
    unsafe { f(self_ptr, a.idx, a.address) };
    0
}

unsafe extern "C" fn fast_62(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootAddr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u64) = unsafe { vslot(self_ptr, 38) };
    unsafe { f(self_ptr, a.idx, a.address) };
    0
}

unsafe extern "C" fn fast_63(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootAddr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u64) = unsafe { vslot(self_ptr, 39) };
    unsafe { f(self_ptr, a.idx, a.address) };
    0
}

unsafe extern "C" fn fast_64(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootAddr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u64) = unsafe { vslot(self_ptr, 40) };
    unsafe { f(self_ptr, a.idx, a.address) };
    0
}

unsafe extern "C" fn fast_65(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootAddr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u64) = unsafe { vslot(self_ptr, 41) };
    unsafe { f(self_ptr, a.idx, a.address) };
    0
}

unsafe extern "C" fn fast_66(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootAddr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u64) = unsafe { vslot(self_ptr, 42) };
    unsafe { f(self_ptr, a.idx, a.address) };
    0
}

unsafe extern "C" fn fast_67(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU64>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *const c_void) = unsafe { vslot(self_ptr, 43) };
    unsafe { f(self_ptr, a.p as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_68(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP68>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void) =
        unsafe { vslot(self_ptr, 44) };
    unsafe { f(self_ptr, a.start_slot, a.view_count, a.views as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_70(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP70>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, *const c_void, i32, *const c_void) =
        unsafe { vslot(self_ptr, 46) };
    unsafe {
        f(
            self_ptr,
            a.rt_count,
            a.rts as usize as *const c_void,
            a.single_handle,
            a.dsv as usize as *const c_void,
        )
    };
    0
}

unsafe extern "C" fn fast_75(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP75>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void) =
        unsafe { vslot(self_ptr, 51) };
    unsafe {
        f(
            self_ptr,
            a.resource as usize as *mut c_void,
            a.region as usize as *const c_void,
        )
    };
    0
}

unsafe extern "C" fn fast_76(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPQuery>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32) =
        unsafe { vslot(self_ptr, 52) };
    unsafe { f(self_ptr, a.heap as usize as *mut c_void, a.qtype, a.index) };
    0
}

unsafe extern "C" fn fast_77(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPQuery>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32) =
        unsafe { vslot(self_ptr, 53) };
    unsafe { f(self_ptr, a.heap as usize as *mut c_void, a.qtype, a.index) };
    0
}

unsafe extern "C" fn fast_78(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP78>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, u32, *mut c_void, u64) =
        unsafe { vslot(self_ptr, 54) };
    unsafe {
        f(
            self_ptr,
            a.heap as usize as *mut c_void,
            a.qtype,
            a.start_index,
            a.query_count,
            a.dst_buffer as usize as *mut c_void,
            a.aligned_dst_offset,
        )
    };
    0
}

unsafe extern "C" fn fast_83(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP83>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
        unsafe { vslot(self_ptr, 59) };
    unsafe {
        f(
            self_ptr,
            a.sig as usize as *mut c_void,
            a.max_count,
            a.arg_buf as usize as *mut c_void,
            a.arg_off,
            a.cnt_buf as usize as *mut c_void,
            a.cnt_off,
        )
    };
    0
}

unsafe extern "C" fn fast_111(params: *mut c_void) -> u32 {
    let a = unsafe { &mut *params.cast::<FastPSelfOnly>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void) -> i32 = unsafe { vslot(self_ptr, 8) };
    let r = unsafe { f(self_ptr) };
    unsafe { record_hr(&mut a.ret, r) };
    0
}

unsafe extern "C" fn fast_59(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootConsts>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32) =
        unsafe { vslot(self_ptr, 35) };
    unsafe {
        f(
            self_ptr,
            a.idx,
            a.count,
            a.data as usize as *const c_void,
            a.dst_offset,
        )
    };
    0
}

unsafe extern "C" fn fast_60(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPRootConsts>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32) =
        unsafe { vslot(self_ptr, 36) };
    unsafe {
        f(
            self_ptr,
            a.idx,
            a.count,
            a.data as usize as *const c_void,
            a.dst_offset,
        )
    };
    0
}

unsafe extern "C" fn fast_97(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPU32Ptr>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, *const c_void) = unsafe { vslot(self_ptr, 10) };
    unsafe { f(self_ptr, a.count, a.ptr as usize as *const c_void) };
    0
}

unsafe extern "C" fn fast_122(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPDescView1>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *const c_void, FastCpuDescHandle) =
        unsafe { vslot(self_ptr, 17) };
    unsafe { f(self_ptr, a.desc as usize as *const c_void, a.descriptor) };
    0
}

unsafe extern "C" fn fast_123(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPDescView2>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, FastCpuDescHandle) =
        unsafe { vslot(self_ptr, 18) };
    unsafe {
        f(
            self_ptr,
            a.resource as usize as *mut c_void,
            a.desc as usize as *const c_void,
            a.descriptor,
        )
    };
    0
}

unsafe extern "C" fn fast_124(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPDescView3>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        FastCpuDescHandle,
    ) = unsafe { vslot(self_ptr, 19) };
    unsafe {
        f(
            self_ptr,
            a.resource as usize as *mut c_void,
            a.counter_resource as usize as *mut c_void,
            a.desc as usize as *const c_void,
            a.descriptor,
        )
    };
    0
}

unsafe extern "C" fn fast_126(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPDescView2>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, FastCpuDescHandle) =
        unsafe { vslot(self_ptr, 21) };
    unsafe {
        f(
            self_ptr,
            a.resource as usize as *mut c_void,
            a.desc as usize as *const c_void,
            a.descriptor,
        )
    };
    0
}

unsafe extern "C" fn fast_127(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastPDescView1>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, *const c_void, FastCpuDescHandle) =
        unsafe { vslot(self_ptr, 22) };
    unsafe { f(self_ptr, a.desc as usize as *const c_void, a.descriptor) };
    0
}

unsafe extern "C" fn fast_128(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP128>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *const c_void,
        *const u32,
        u32,
        *const c_void,
        *const u32,
        u32,
    ) = unsafe { vslot(self_ptr, 23) };
    unsafe {
        f(
            self_ptr,
            a.dst_count,
            a.dst_offs as usize as *const c_void,
            a.dst_sizes as usize as *const u32,
            a.src_count,
            a.src_offs as usize as *const c_void,
            a.src_sizes as usize as *const u32,
            a.heap_type,
        )
    };
    0
}

unsafe extern "C" fn fast_129(params: *mut c_void) -> u32 {
    let a = unsafe { &*params.cast::<FastP129>() };
    let self_ptr = a.self_ as usize as *mut c_void;
    let f: unsafe extern "C" fn(*mut c_void, u32, FastCpuDescHandle, FastCpuDescHandle, u32) =
        unsafe { vslot(self_ptr, 24) };
    unsafe {
        f(
            self_ptr,
            a.count,
            FastCpuDescHandle {
                ptr: a.dst_off as usize,
            },
            FastCpuDescHandle {
                ptr: a.src_off as usize,
            },
            a.heap_type,
        )
    };
    0
}

/// Patches hot D3D12 call entries in `stubs` with direct COM vtable trampolines.
///
/// # Safety
/// `stubs` must point to the mutable `mn_d3d_stubs` table sized `MN_D3D_CALLS`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_install_fast_stubs(stubs: *mut Option<TableInvokeFn>) {
    if stubs.is_null() {
        return;
    }
    let fast: [(usize, TableInvokeFn); 43] = [
        (33, fast_33),
        (34, fast_34),
        (36, fast_36),
        (37, fast_37),
        (38, fast_38),
        (44, fast_44),
        (45, fast_45),
        (46, fast_46),
        (47, fast_47),
        (48, fast_48),
        (49, fast_49),
        (50, fast_50),
        (53, fast_53),
        (54, fast_54),
        (55, fast_55),
        (56, fast_56),
        (57, fast_57),
        (58, fast_58),
        (59, fast_59),
        (60, fast_60),
        (61, fast_61),
        (62, fast_62),
        (63, fast_63),
        (64, fast_64),
        (65, fast_65),
        (66, fast_66),
        (67, fast_67),
        (68, fast_68),
        (70, fast_70),
        (75, fast_75),
        (76, fast_76),
        (77, fast_77),
        (78, fast_78),
        (83, fast_83),
        (97, fast_97),
        (111, fast_111),
        (122, fast_122),
        (123, fast_123),
        (124, fast_124),
        (126, fast_126),
        (127, fast_127),
        (128, fast_128),
        (129, fast_129),
    ];
    for (id, func) in fast {
        // SAFETY: Caller guarantees `stubs` has `MN_D3D_CALLS > 129` slots.
        unsafe { *stubs.add(id) = Some(func) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_map_tracks_context_and_bindings() {
        let obj1 = 0x1000_usize as *mut c_void;
        let obj2 = 0x2000_usize as *mut c_void;
        mn_d3d_identity_add(7, obj1, 42);
        mn_d3d_identity_add(7, obj1, 99);
        mn_d3d_identity_add(8, obj2, 55);

        assert_eq!(mn_d3d_identity_of(7, obj1), 42);
        assert_eq!(mn_d3d_identity_of(8, obj1), 0);
        assert_eq!(mn_d3d_identity_of(8, obj2), 55);

        mn_d3d_identity_drop(obj1);
        assert_eq!(mn_d3d_identity_of(7, obj1), 42);
        mn_d3d_identity_drop(obj1);
        assert_eq!(mn_d3d_identity_of(7, obj1), 0);
        mn_d3d_identity_drop(obj2);
    }

    #[test]
    fn identity_shards_isolate_keys() {
        // H9: find two keys landing in different shards. Keys stay >= 100_000 so they
        // cannot collide with `identity_map_concurrent_add_drop_of`'s 1..=1024 range
        // (tests run in parallel and share the global shard array).
        let mut first: Option<(usize, usize)> = None;
        let mut second = None;
        for k in 100_000..104_096usize {
            let s = identity_shard_index(k);
            match first {
                None => first = Some((k, s)),
                Some((_, fs)) if s != fs => {
                    second = Some(k);
                    break;
                }
                _ => {}
            }
        }
        let (ka, _) = first.expect("a first key");
        let kb = second.expect("a second key in another shard");
        let obja = ka as *mut c_void;
        let objb = kb as *mut c_void;
        mn_d3d_identity_add(7, obja, 11);
        mn_d3d_identity_add(7, objb, 22);
        assert_eq!(mn_d3d_identity_of(7, obja), 11);
        assert_eq!(mn_d3d_identity_of(7, objb), 22);
        // Draining one shard's key must not touch the other.
        mn_d3d_identity_drop(obja);
        assert_eq!(mn_d3d_identity_of(7, obja), 0);
        assert_eq!(mn_d3d_identity_of(7, objb), 22);
        mn_d3d_identity_drop(objb);
        assert_eq!(mn_d3d_identity_of(7, objb), 0);
    }

    #[test]
    fn identity_map_concurrent_add_drop_of() {
        // H9: hammer disjoint key ranges from several threads; every binding must
        // observe itself and end removed (no panics, deadlocks, or cross-talk).
        const THREADS: usize = 4;
        const PER: usize = 256;
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                std::thread::spawn(move || {
                    for i in 0..PER {
                        let key = (t * PER + i + 1) as *mut c_void;
                        mn_d3d_identity_add(7, key, i as u64 + 1);
                        assert_eq!(mn_d3d_identity_of(7, key), i as u64 + 1);
                        mn_d3d_identity_drop(key);
                        assert_eq!(mn_d3d_identity_of(7, key), 0);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn to_guest_desc_converts_utf32_to_utf16_and_preserves_tail() {
        let mut native = vec![0u8; 4 * 4 + 8];
        // "A" + U+1F600 (surrogate pair) + NUL
        native[0..4].copy_from_slice(&0x41u32.to_ne_bytes());
        native[4..8].copy_from_slice(&0x1F600u32.to_ne_bytes());
        native[16..24].copy_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_ne_bytes());

        let mut guest = vec![0xAAu8; 4 * 2 + 8];
        unsafe { to_guest_desc(&native, 4, guest.as_mut_ptr()) };

        if GUEST_WCHAR == 2 {
            assert_eq!(u16::from_ne_bytes([guest[0], guest[1]]), 0x0041);
            assert_eq!(u16::from_ne_bytes([guest[2], guest[3]]), 0xD83D);
            assert_eq!(u16::from_ne_bytes([guest[4], guest[5]]), 0xDE00);
            assert_eq!(u16::from_ne_bytes([guest[6], guest[7]]), 0x0000);
            assert_eq!(
                u64::from_ne_bytes(guest[8..16].try_into().unwrap()),
                0xDEAD_BEEF_CAFE_BABEu64
            );
        }
    }

    #[test]
    fn unpacked_rejects_short_or_oob_payloads() {
        let res = res_of(1, 0, 16, 1, 1, 1, 1);
        let mut ok_buf = vec![0u8; 8 + size_of::<MnD3dSub>() + 16];
        ok_buf[0..4].copy_from_slice(&1u32.to_ne_bytes());
        let sub = MnD3dSub {
            offset: (8 + size_of::<MnD3dSub>()) as u32,
            pitch: 16,
            slice: 0,
            size: 16,
        };
        unsafe {
            ptr::write_unaligned(ok_buf[8..].as_mut_ptr().cast::<MnD3dSub>(), sub);
        }
        assert!(unsafe { unpacked(ok_buf.as_ptr(), ok_buf.len() as u64, &res) }.is_some());
        assert!(unsafe { unpacked(ok_buf.as_ptr(), (ok_buf.len() - 1) as u64, &res) }.is_none());
    }
}
