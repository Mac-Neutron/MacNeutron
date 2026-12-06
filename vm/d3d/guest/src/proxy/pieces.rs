//! Dynamic resource pieces (`mn_stash`), subresource packing, blobs, PSO stream parsing,
//! feature-support flattening, and command list invalidation.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::Ordering;
use std::collections::VecDeque;

use crate::formats::{subresource_bytes, subresources, MnRes, D3D11_RESOURCE_DIMENSION_BUFFER};

use super::cache::mn_proxy_presents_count;
use super::registry::{mn_proxy_record, objs_map, query_interface_by_index, release_obj, MnObj};
use super::{
    cb_d3d_call, d3d_hr, find_iface_by_name, tracing, MnD3dBlobArgs, MnD3dPiece, MnD3dSub, MnGuid,
    MnProxy, SendPtr, E_INVALIDARG, E_NOTIMPL, MN_D3D_OP_BLOB, MN_D3D_OP_TRACE, S_OK,
};

const D3D11_MAP_WRITE_DISCARD: u32 = 4;
const D3D11_MAP_WRITE_NO_OVERWRITE: u32 = 5;
const D3D11_DEVICE_CONTEXT_IMMEDIATE: u32 = 0;
const MAX_PIECE_SUBRESOURCES: u32 = 4096;

const D3D12_FEATURE_FEATURE_LEVELS: u32 = 2;

static EXT2_IID: MnGuid = MnGuid {
    data1: 0xa525_3c74,
    data2: 0x3ff9,
    data3: 0x497f,
    data4: [0xb1, 0x84, 0xf1, 0x37, 0xc5, 0xa7, 0xb9, 0x28],
};

/// C-ABI equivalent of `D3D11_SUBRESOURCE_DATA` / `D3D10_SUBRESOURCE_DATA`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3dSubresourceData {
    pub p_sys_mem: *const c_void,
    pub sys_mem_pitch: u32,
    pub sys_mem_slice_pitch: u32,
}

/// C-ABI equivalent of `D3D11_MAPPED_SUBRESOURCE`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3d11MappedSubresource {
    pub p_data: *mut c_void,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

#[repr(C)]
struct MnD3dPGetPieces {
    self_: u64,
    ret: u64,
    resource: u64,
    subresource: u32,
    count: u32,
    pieces: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnD3dPUsePiece {
    self_: u64,
    ret: u64,
    resource: u64,
    subresource: u32,
    piece: u64,
    aux: [u64; 2],
}

#[repr(C)]
struct MnD3dPCheckFeatureSupport {
    self_: u64,
    ret: u64,
    feature: u32,
    feature_data: u64,
    feature_data_size: u32,
    aux: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d12FeatureDataFeatureLevels {
    num_feature_levels: u32,
    p_feature_levels_requested: *const u32,
    max_supported_feature_level: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12PipelineStateStreamDesc {
    pub size_in_bytes: usize,
    pub p_pipeline_state_subobject_stream: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12ShaderBytecode {
    pub p_shader_bytecode: *const c_void,
    pub bytecode_length: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12StreamOutputDesc {
    pub p_so_declaration: *const c_void,
    pub num_entries: u32,
    pub p_buffer_strides: *const u32,
    pub num_strides: u32,
    pub rasterized_stream: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12RenderTargetBlendDesc {
    pub blend_enable: i32,
    pub logic_op_enable: i32,
    pub src_blend: i32,
    pub dest_blend: i32,
    pub blend_op: i32,
    pub src_blend_alpha: i32,
    pub dest_blend_alpha: i32,
    pub blend_op_alpha: i32,
    pub logic_op: i32,
    pub render_target_write_mask: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12BlendDesc {
    pub alpha_to_coverage_enable: i32,
    pub independent_blend_enable: i32,
    pub render_target: [D3d12RenderTargetBlendDesc; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12RasterizerDesc {
    pub fill_mode: i32,
    pub cull_mode: i32,
    pub front_counter_clockwise: i32,
    pub depth_bias: i32,
    pub depth_bias_clamp: f32,
    pub slope_scaled_depth_bias: f32,
    pub depth_clip_enable: i32,
    pub multisample_enable: i32,
    pub antialiased_line_enable: i32,
    pub forced_sample_count: u32,
    pub conservative_raster: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12DepthStencilOpDesc {
    pub stencil_fail_op: i32,
    pub stencil_depth_fail_op: i32,
    pub stencil_pass_op: i32,
    pub stencil_func: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12DepthStencilDesc {
    pub depth_enable: i32,
    pub depth_write_mask: i32,
    pub depth_func: i32,
    pub stencil_enable: i32,
    pub stencil_read_mask: u8,
    pub stencil_write_mask: u8,
    pub front_face: D3d12DepthStencilOpDesc,
    pub back_face: D3d12DepthStencilOpDesc,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d12DepthStencilDesc1 {
    depth_enable: i32,
    depth_write_mask: i32,
    depth_func: i32,
    stencil_enable: i32,
    stencil_read_mask: u8,
    stencil_write_mask: u8,
    front_face: D3d12DepthStencilOpDesc,
    back_face: D3d12DepthStencilOpDesc,
    depth_bounds_test_enable: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12InputLayoutDesc {
    pub p_input_element_descs: *const c_void,
    pub num_elements: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxgiSampleDesc {
    pub count: u32,
    pub quality: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12CachedPipelineState {
    pub p_cached_blob: *const c_void,
    pub cached_blob_size_in_bytes: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d12RtFormatArray {
    rt_formats: [u32; 8],
    num_render_targets: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d12ViewInstancingDesc {
    view_instance_count: u32,
    p_view_instance_locations: *const c_void,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12GraphicsPipelineStateDesc {
    pub p_root_signature: *const c_void,
    pub vs: D3d12ShaderBytecode,
    pub ps: D3d12ShaderBytecode,
    pub ds: D3d12ShaderBytecode,
    pub hs: D3d12ShaderBytecode,
    pub gs: D3d12ShaderBytecode,
    pub stream_output: D3d12StreamOutputDesc,
    pub blend_state: D3d12BlendDesc,
    pub sample_mask: u32,
    pub rasterizer_state: D3d12RasterizerDesc,
    pub depth_stencil_state: D3d12DepthStencilDesc,
    pub input_layout: D3d12InputLayoutDesc,
    pub ib_strip_cut_value: i32,
    pub primitive_topology_type: i32,
    pub num_render_targets: u32,
    pub rtv_formats: [u32; 8],
    pub dsv_format: u32,
    pub sample_desc: DxgiSampleDesc,
    pub node_mask: u32,
    pub cached_pso: D3d12CachedPipelineState,
    pub flags: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12ComputePipelineStateDesc {
    pub p_root_signature: *const c_void,
    pub cs: D3d12ShaderBytecode,
    pub node_mask: u32,
    pub cached_pso: D3d12CachedPipelineState,
    pub flags: i32,
}

const _: () = {
    assert!(
        size_of::<D3dSubresourceData>()
            == if cfg!(target_pointer_width = "64") {
                16
            } else {
                12
            }
    );
    assert!(
        size_of::<D3d11MappedSubresource>()
            == if cfg!(target_pointer_width = "64") {
                16
            } else {
                12
            }
    );
    assert!(size_of::<MnD3dPGetPieces>() == 56);
    assert!(offset_of!(MnD3dPGetPieces, pieces) == 32);
    assert!(size_of::<MnD3dPUsePiece>() == 56);
    assert!(offset_of!(MnD3dPUsePiece, piece) == 32);
    assert!(size_of::<MnD3dPCheckFeatureSupport>() == 56);
    assert!(offset_of!(MnD3dPCheckFeatureSupport, feature_data) == 24);
    assert!(offset_of!(MnD3dPCheckFeatureSupport, aux) == 40);
    assert!(
        size_of::<D3d12FeatureDataFeatureLevels>()
            == if cfg!(target_pointer_width = "64") {
                24
            } else {
                12
            }
    );
    assert!(
        size_of::<D3d12GraphicsPipelineStateDesc>()
            == if cfg!(target_pointer_width = "64") {
                656
            } else {
                572
            }
    );
    assert!(
        size_of::<D3d12ComputePipelineStateDesc>()
            == if cfg!(target_pointer_width = "64") {
                56
            } else {
                28
            }
    );
    assert!(
        offset_of!(D3d12GraphicsPipelineStateDesc, sample_mask)
            == if cfg!(target_pointer_width = "64") {
                448
            } else {
                392
            }
    );
    assert!(
        offset_of!(D3d12GraphicsPipelineStateDesc, flags)
            == if cfg!(target_pointer_width = "64") {
                648
            } else {
                568
            }
    );
};

#[derive(Clone, Copy)]
pub(crate) struct MnPiece {
    pub id: u64,
    pub cpu: SendPtr<c_void>,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

impl Default for MnPiece {
    fn default() -> Self {
        Self {
            id: 0,
            cpu: SendPtr(ptr::null_mut()),
            row_pitch: 0,
            depth_pitch: 0,
        }
    }
}

pub(crate) struct MnStash {
    pub free: VecDeque<MnPiece>,
    pub current: MnPiece,
    pub pending: MnPiece,
    pub has_current: bool,
    pub pending_on: bool,
    pub mapped: bool,
    pub refill: u32,
    pub refilled: u64,
}

impl Default for MnStash {
    fn default() -> Self {
        Self {
            free: VecDeque::new(),
            current: MnPiece::default(),
            pending: MnPiece::default(),
            has_current: false,
            pending_on: false,
            mapped: false,
            refill: 8,
            refilled: u64::MAX,
        }
    }
}

fn read_blob(o: &MnObj) -> &[u8] {
    o.blob.get_or_init(|| {
        let mut b = MnD3dBlobArgs {
            handle: o.handle,
            dst: 0,
            cap: 0,
            size: 0,
        };
        if cb_d3d_call(MN_D3D_OP_BLOB, 0, (&raw mut b).cast()) != 0 || b.size == 0 {
            return Vec::new();
        }
        let Ok(len) = usize::try_from(b.size) else {
            return Vec::new();
        };
        let mut data = vec![0u8; len];
        b.dst = data.as_mut_ptr() as usize as u64;
        b.cap = b.size;
        if cb_d3d_call(MN_D3D_OP_BLOB, 0, (&raw mut b).cast()) != 0 {
            return Vec::new();
        }
        data
    })
}

/// Returns the cached `ID3D10Blob` buffer pointer, reading from host once on first access.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_blob_pointer(proxy: *mut MnProxy) -> *const c_void {
    if proxy.is_null() {
        return ptr::null();
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and its `MnObj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let data = read_blob(o);
    if data.is_empty() {
        ptr::null()
    } else {
        data.as_ptr().cast()
    }
}

/// Returns the cached `ID3D10Blob` byte size, reading from host once on first access.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_blob_size(proxy: *mut MnProxy) -> usize {
    if proxy.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and its `MnObj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    read_blob(o).len()
}

/// Packs D3D11/D3D10 initial subresource data (`mn_d3d_sub` header + 16-byte aligned payloads).
pub fn mn_pack_subresources_rs(r: &MnRes, init: &[D3dSubresourceData]) -> Option<Vec<u8>> {
    let n = subresources(r) as usize;
    if init.len() < n {
        return None;
    }
    let header_bytes = 8usize.checked_add(n.checked_mul(size_of::<MnD3dSub>())?)?;
    let mut at = u64::try_from(header_bytes).ok()?;
    let mut subs = vec![MnD3dSub::default(); n];
    for (i, item) in init.iter().take(n).enumerate() {
        let size = if item.p_sys_mem.is_null() {
            0
        } else {
            subresource_bytes(
                r,
                i as u32,
                None,
                item.sys_mem_pitch,
                item.sys_mem_slice_pitch,
            )
        };
        let off32 = u32::try_from(at).ok()?;
        let sz32 = u32::try_from(size).ok()?;
        subs[i] = MnD3dSub {
            offset: off32,
            pitch: item.sys_mem_pitch,
            slice: item.sys_mem_slice_pitch,
            size: sz32,
        };
        let padded = size.checked_add(15)? & !15u64;
        at = at.checked_add(padded)?;
    }
    let total = usize::try_from(at).ok()?;
    let mut flat = vec![0u8; total];
    let n32 = u32::try_from(n).ok()?;
    flat[0..4].copy_from_slice(&n32.to_ne_bytes());
    if n > 0 {
        // SAFETY: [Category 10 — Bounds] `subs` has `n` `MnD3dSub` items and `flat[8..header_bytes]` fits them.
        unsafe {
            ptr::copy_nonoverlapping(
                subs.as_ptr().cast::<u8>(),
                flat.as_mut_ptr().add(8),
                n * size_of::<MnD3dSub>(),
            );
        }
    }
    for (i, sub) in subs.iter().enumerate() {
        if sub.size != 0 {
            // SAFETY: [Category 3/10 — Copy] Caller guarantees `p_sys_mem` is readable for `sub.size` bytes.
            unsafe {
                ptr::copy_nonoverlapping(
                    init[i].p_sys_mem.cast::<u8>(),
                    flat.as_mut_ptr().add(sub.offset as usize),
                    sub.size as usize,
                );
            }
        }
    }
    Some(flat)
}

/// C ABI wrapper for [`mn_pack_subresources_rs`]. Caller frees `*out_ptr` with [`mn_proxy_free_bytes`].
///
/// # Safety
/// `r` must point to a valid `MnRes`, `init` to `subresources(r)` `D3dSubresourceData` structs,
/// and `out_ptr`/`out_len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_pack_subresources(
    r: *const MnRes,
    init: *const D3dSubresourceData,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u8 {
    if out_ptr.is_null() || out_len.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/6 — Dereference] `out_ptr` and `out_len` are writable.
    unsafe {
        *out_ptr = ptr::null_mut();
        *out_len = 0;
    }
    if r.is_null() || init.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `r` is a valid `MnRes`.
    let res = unsafe { &*r };
    let n = subresources(res) as usize;
    // SAFETY: [Category 3/10 — Bounds] Caller guarantees `init` has `n` entries.
    let init_slice = unsafe { core::slice::from_raw_parts(init, n) };
    let Some(flat) = mn_pack_subresources_rs(res, init_slice) else {
        return 0;
    };
    let len = flat.len();
    let boxed = flat.into_boxed_slice();
    let raw = Box::into_raw(boxed).cast::<u8>();
    // SAFETY: [Category 3/6 — Dereference] `out_ptr` and `out_len` are writable.
    unsafe {
        *out_ptr = raw;
        *out_len = len;
    }
    1
}

/// Frees a byte buffer previously allocated by [`mn_proxy_pack_subresources`].
///
/// # Safety
/// `ptr` and `len` must match the exact values returned by [`mn_proxy_pack_subresources`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_free_bytes(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        // SAFETY: [Category 7 — Allocation] Reconstructs the exact `Box<[u8]>` released by `Box::into_raw`.
        unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(ptr, len))) };
    }
}

/// Stores a resource's normalized `MnRes` and host allocation token on `proxy`'s `MnObj`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `r` must point to a valid `MnRes` when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_res(proxy: *mut MnProxy, r: *const MnRes, alloc: u64) {
    if proxy.is_null() || r.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy`, `obj`, and `r` are valid.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    // SAFETY: [Category 3/4 — Dereference] `r` is readable.
    let res = unsafe { *r };
    {
        let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.res = res;
    }
    o.alloc.store(alloc, Ordering::Release);
}

/// Retrieves a resource's cached `MnRes` if already set (`dim != 0`), returning `1` on hit.
///
/// # Safety
/// `proxy` must be a valid `MnProxy`; `out` must be writable for `MnRes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_res(proxy: *mut MnProxy, out: *mut MnRes) -> u8 {
    if proxy.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard.res.dim != 0 {
        // SAFETY: [Category 3/6 — Dereference] `out` is writable.
        unsafe { *out = guard.res };
        1
    } else {
        0
    }
}

/// Returns the allocation token for `resource` (or its root object), or `0` if unknown.
///
/// # Safety
/// `resource` must be null or a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_alloc_of(resource: *mut MnProxy) -> u64 {
    if resource.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `resource` and `obj` are live.
    let o = unsafe { &*((*resource).obj.cast::<MnObj>()) };
    let own = o.alloc.load(Ordering::Acquire);
    let root_h = o.root.load(Ordering::Acquire);
    if own != 0 || root_h == 0 {
        return own;
    }
    let map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
    match map.get(&root_h) {
        // SAFETY: [Category 3/4 — Dereference] `root_obj` is protected by `OBJS`.
        Some(&SendPtr(root_obj)) => unsafe { (*root_obj).alloc.load(Ordering::Acquire) },
        None => 0,
    }
}

unsafe fn pieces_of(
    context: *mut MnProxy,
    get_ctx_type: Option<unsafe extern "C" fn(*mut MnProxy) -> u32>,
) -> *mut MnProxy {
    if context.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `context` and `obj` are live.
    let o = unsafe { &*((*context).obj.cast::<MnObj>()) };
    {
        let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.immediate != 0 {
            return if guard.immediate > 0 {
                guard.ext2.0
            } else {
                ptr::null_mut()
            };
        }
    }
    let k = find_iface_by_name("IMTLD3D11ContextExt2");
    let imm = k.is_some()
        && get_ctx_type.is_some_and(|cb| {
            // SAFETY: [Category 8 — FFI] Invoked outside all locks.
            unsafe { cb(context) == D3D11_DEVICE_CONTEXT_IMMEDIATE }
        });
    let mut ext_void: *mut c_void = ptr::null_mut();
    if imm {
        if let Some(ext_idx) = k {
            // SAFETY: [Category 3/4 — Dereference] `context` is valid; queries companion interface.
            let hr = unsafe {
                query_interface_by_index(
                    context,
                    ext_idx,
                    (&raw const EXT2_IID).cast(),
                    &raw mut ext_void,
                )
            };
            if hr >= 0 && !ext_void.is_null() {
                let ext_px = ext_void.cast::<MnProxy>();
                // SAFETY: [Category 3/4 — Dereference] Context holds the companion for its life.
                unsafe { release_obj((*ext_px).obj.cast::<MnObj>()) };
            }
        }
    }
    let ext_px = ext_void.cast::<MnProxy>();
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.ext2 = SendPtr(ext_px);
    guard.immediate = if imm && !ext_px.is_null() { 1 } else { -1 };
    if guard.immediate > 0 {
        guard.ext2.0
    } else {
        ptr::null_mut()
    }
}

unsafe fn get_pieces(
    ext: *mut MnProxy,
    res: *mut MnProxy,
    sub: u32,
    count: u32,
    id_get_pieces: u32,
    out: &mut Vec<MnPiece>,
) -> i32 {
    let n = count.max(1) as usize;
    let mut buf = vec![MnD3dPiece::default(); n];
    // SAFETY: [Category 3/4 — Dereference] `res` is a valid `MnProxy`.
    let alloc = unsafe { mn_proxy_alloc_of(res) };
    let mut g = MnD3dPGetPieces {
        self_: ext as usize as u64,
        ret: 0,
        resource: res as usize as u64,
        subresource: sub,
        count,
        pieces: buf.as_mut_ptr() as usize as u64,
        aux: [(n * size_of::<MnD3dPiece>()) as u64, alloc],
    };
    let s = cb_d3d_call(id_get_pieces, 0, (&raw mut g).cast());
    let hr = if s != 0 { d3d_hr(s) } else { g.ret as i32 };
    if hr >= 0 {
        for q in &buf {
            if q.blob != 0 {
                out.push(MnPiece {
                    id: q.id,
                    cpu: SendPtr(ptr::with_exposed_provenance_mut(q.blob as usize)),
                    row_pitch: q.row_pitch,
                    depth_pitch: q.depth_pitch,
                });
            }
        }
    }
    hr
}

pub(crate) fn forget_current(o: &MnObj) {
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    for st in &mut guard.stashes {
        if !st.has_current {
            continue;
        }
        let allocation = st.current.id >> 16;
        st.free.retain(|p| (p.id >> 16) != allocation);
        st.has_current = false;
    }
}

/// Attempts to satisfy a D3D11 immediate-context dynamic `Map` (`WRITE_DISCARD` / `WRITE_NO_OVERWRITE`)
/// from the guest's lent piece stash. Returns `1` if answered (`*out_hr` and `*mapped` populated),
/// or `0` to fall back to the host.
///
/// # Safety
/// `context`, `res`, `mapped`, and `out_hr` must be valid when non-null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn mn_proxy_piece_map(
    context: *mut MnProxy,
    res: *mut MnProxy,
    sub: u32,
    map_type: u32,
    mapped: *mut D3d11MappedSubresource,
    out_hr: *mut i32,
    id_get_pieces: u32,
    id_map11: u32,
    get_ctx_type: Option<unsafe extern "C" fn(*mut MnProxy) -> u32>,
) -> u8 {
    if context.is_null()
        || res.is_null()
        || mapped.is_null()
        || (map_type != D3D11_MAP_WRITE_DISCARD && map_type != D3D11_MAP_WRITE_NO_OVERWRITE)
    {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `context` is valid.
    let ext = unsafe { pieces_of(context, get_ctx_type) };
    if ext.is_null() || sub >= MAX_PIECE_SUBRESOURCES {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `res` and its `MnObj` are live.
    let o = unsafe { &*((*res).obj.cast::<MnObj>()) };
    let sub_idx = sub as usize;
    let piece: MnPiece;
    {
        let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.pieces < 0 {
            return 0;
        }
        if map_type == D3D11_MAP_WRITE_NO_OVERWRITE
            && guard.res.dim != D3D11_RESOURCE_DIMENSION_BUFFER
        {
            return 0;
        }
        if guard.stashes.len() <= sub_idx {
            guard.stashes.resize_with(sub_idx + 1, MnStash::default);
        }
        if map_type == D3D11_MAP_WRITE_NO_OVERWRITE {
            if !guard.stashes[sub_idx].has_current {
                drop(guard);
                let mut cur = Vec::new();
                // SAFETY: [Category 3/4 — Dereference] `ext` and `res` are valid.
                let r = unsafe { get_pieces(ext, res, sub, 0, id_get_pieces, &mut cur) };
                guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.stashes.len() <= sub_idx {
                    guard.stashes.resize_with(sub_idx + 1, MnStash::default);
                }
                if r == E_NOTIMPL || (r >= 0 && cur.is_empty()) {
                    guard.pieces = -1;
                }
                if r < 0 || cur.is_empty() || guard.pieces < 0 {
                    return 0;
                }
                guard.stashes[sub_idx].current = cur[0];
                guard.stashes[sub_idx].has_current = true;
            }
            piece = guard.stashes[sub_idx].current;
            guard.stashes[sub_idx].mapped = true;
        } else {
            while guard.stashes[sub_idx].free.is_empty() {
                let frame = mn_proxy_presents_count();
                let n = {
                    let st = &mut guard.stashes[sub_idx];
                    if st.refilled == frame && st.refill < 64 {
                        st.refill *= 2;
                    }
                    st.refilled = frame;
                    st.refill
                };
                drop(guard);
                let mut more = Vec::new();
                // SAFETY: [Category 3/4 — Dereference] `ext` and `res` are valid.
                let r = unsafe { get_pieces(ext, res, sub, n, id_get_pieces, &mut more) };
                guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.stashes.len() <= sub_idx {
                    guard.stashes.resize_with(sub_idx + 1, MnStash::default);
                }
                if r == E_NOTIMPL || (r >= 0 && more.is_empty()) {
                    guard.pieces = -1;
                }
                if r < 0 || more.is_empty() || guard.pieces < 0 {
                    return 0;
                }
                guard.stashes[sub_idx].free.extend(more);
            }
            let st = &mut guard.stashes[sub_idx];
            piece = st.free.pop_front().expect("non-empty stash");
            st.pending = piece;
            st.pending_on = true;
        }
        guard.pieces = 1;
    }

    // SAFETY: [Category 3/6 — Dereference] `mapped` is non-null and writable.
    unsafe {
        *mapped = D3d11MappedSubresource {
            p_data: piece.cpu.0,
            row_pitch: piece.row_pitch,
            depth_pitch: piece.depth_pitch,
        };
    }
    if !out_hr.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `out_hr` is writable.
        unsafe { *out_hr = S_OK };
    }
    if tracing() {
        let mut trace_args = [id_map11, 2u32];
        cb_d3d_call(MN_D3D_OP_TRACE, 0, trace_args.as_mut_ptr().cast());
    }
    1
}

/// Records deferred/immediate fallback `WRITE_DISCARD` state when `piece_map` declined a map.
///
/// # Safety
/// `context` and `res` must be valid `MnProxy` pointers when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_map11_fallback_note(
    context: *mut MnProxy,
    res: *mut MnProxy,
    map_type: u32,
) {
    if context.is_null()
        || res.is_null()
        || (map_type != D3D11_MAP_WRITE_DISCARD && map_type != D3D11_MAP_WRITE_NO_OVERWRITE)
    {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `context` and `res` are live.
    let ctx_obj = unsafe { &*((*context).obj.cast::<MnObj>()) };
    // SAFETY: [Category 3/4 — Dereference] `res` is live.
    let res_obj = unsafe { &*((*res).obj.cast::<MnObj>()) };
    let immediate = {
        let mut guard = ctx_obj.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.immediate < 0 && map_type == D3D11_MAP_WRITE_DISCARD {
            guard.lists.push(res_obj.handle);
        }
        guard.immediate
    };
    if immediate > 0 && map_type == D3D11_MAP_WRITE_DISCARD {
        forget_current(res_obj);
    }
}

/// Completes a guest-piece `Unmap` (`UsePiece` or `NO_OVERWRITE` no-op). Returns `1` if handled,
/// or `0` if the caller must forward `Unmap` to the host.
///
/// # Safety
/// `context` and `res` must be valid `MnProxy` pointers when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_unmap11(
    context: *mut MnProxy,
    res: *mut MnProxy,
    sub: u32,
    id_use_piece: u32,
    get_ctx_type: Option<unsafe extern "C" fn(*mut MnProxy) -> u32>,
) -> u8 {
    let mut use_piece = MnPiece::default();
    let mut used = false;
    let mut ours = false;
    if !res.is_null() {
        // SAFETY: [Category 3/4 — Dereference] `res` and its `MnObj` are live.
        let o = unsafe { &*((*res).obj.cast::<MnObj>()) };
        let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        if (sub as usize) < guard.stashes.len() {
            let st = &mut guard.stashes[sub as usize];
            if st.pending_on {
                use_piece = st.pending;
                st.current = use_piece;
                st.has_current = true;
                st.pending_on = false;
                used = true;
            } else if st.mapped {
                ours = true;
            }
            st.mapped = false;
        }
    }
    if used {
        let ext = if context.is_null() {
            ptr::null_mut()
        } else {
            // SAFETY: [Category 3/4 — Dereference] `context` is valid.
            let ctx_obj = unsafe { &*((*context).obj.cast::<MnObj>()) };
            let ext_ptr = {
                let guard = ctx_obj.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.ext2.0
            };
            if ext_ptr.is_null() {
                // SAFETY: [Category 3/4 — Dereference] Fallback lookup if ext2 not yet cached.
                unsafe { pieces_of(context, get_ctx_type) }
            } else {
                ext_ptr
            }
        };
        let mut p = MnD3dPUsePiece {
            self_: ext as usize as u64,
            ret: 0,
            resource: res as usize as u64,
            subresource: sub,
            piece: use_piece.id,
            aux: [0, 0],
        };
        // SAFETY: [Category 3/4 — Dereference] `context` and `p` are valid.
        unsafe { mn_proxy_record(context, id_use_piece, (&raw mut p).cast(), get_ctx_type) };
        return 1;
    }
    u8::from(ours)
}

/// Transfers a deferred context's recorded `WRITE_DISCARD` handles onto the finished command list.
///
/// # Safety
/// `context` and `list` must be valid `MnProxy` pointers when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_finish_list_commit(
    context: *mut MnProxy,
    list: *mut MnProxy,
    succeeded: u8,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `context` is live.
    let ctx_obj = unsafe { &*((*context).obj.cast::<MnObj>()) };
    let mapped = {
        let mut guard = ctx_obj.inner.lock().unwrap_or_else(|e| e.into_inner());
        core::mem::take(&mut guard.lists)
    };
    if succeeded != 0 && !list.is_null() {
        // SAFETY: [Category 3/4 — Dereference] `list` is live.
        let lo = unsafe { &*((*list).obj.cast::<MnObj>()) };
        let mut guard = lo.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.lists = mapped;
    }
}

/// Invalidates current guest piece caches for every resource discarded during `list`.
///
/// # Safety
/// `list` must be null or a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_execute_list_invalidate(list: *mut MnProxy) {
    if list.is_null() {
        return;
    }
    // SAFETY: [Category 3/4 — Dereference] `list` is live.
    let lo = unsafe { &*((*list).obj.cast::<MnObj>()) };
    let mapped = {
        let guard = lo.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.lists.clone()
    };
    if mapped.is_empty() {
        return;
    }
    // Respect strict lock ordering: `OBJS` -> `obj.inner`, never reversed.
    for h in mapped {
        let map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&SendPtr(obj_ptr)) = map.get(&h) {
            // SAFETY: [Category 3/4 — Dereference] `obj_ptr` is protected by `OBJS`.
            let o = unsafe { &*obj_ptr };
            if o.refs.load(Ordering::Acquire) > 0 {
                forget_current(o);
            }
        }
    }
}

#[repr(C)]
struct Subobject<T: Copy> {
    subobject_type: u32,
    data: T,
}

unsafe fn take_subobject<T: Copy>(at: &mut *const u8, end: *const u8) -> Option<T> {
    let remaining = (end as usize).saturating_sub(*at as usize);
    let sz = size_of::<Subobject<T>>();
    if remaining < sz {
        return None;
    }
    // SAFETY: [Category 3/4/10 — Bounds] Checked `remaining >= size_of::<Subobject<T>>()`.
    let s = unsafe { ptr::read_unaligned((*at).cast::<Subobject<T>>()) };
    let ptr_sz = size_of::<*const c_void>();
    let step = sz.div_ceil(ptr_sz) * ptr_sz;
    // SAFETY: [Category 10 — Bounds] If padded stride exceeds remaining slice, clamp to end to avoid OOB arithmetic.
    if step > remaining {
        // Keep identical advance semantics to C++ while preventing out-of-bounds pointer arithmetic.
        *at = end;
    } else {
        // SAFETY: [Category 10 — Bounds] `step <= remaining`, stays within `[start, end]`.
        *at = unsafe { (*at).add(step) };
    }
    Some(s.data)
}

/// Parses a `D3D12_PIPELINE_STATE_STREAM_DESC` into legacy graphics/compute PSO descriptions.
///
/// # Safety
/// `stream_desc`, `graphics_desc`, `compute_desc`, and `out_compute` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_read_stream(
    stream_desc: *const D3d12PipelineStateStreamDesc,
    graphics_desc: *mut D3d12GraphicsPipelineStateDesc,
    compute_desc: *mut D3d12ComputePipelineStateDesc,
    out_compute: *mut u8,
) -> i32 {
    if graphics_desc.is_null() || compute_desc.is_null() || out_compute.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/6 — Dereference] Zero-initialize outputs and set D3D12 defaults.
    unsafe {
        ptr::write_bytes(graphics_desc, 0, 1);
        ptr::write_bytes(compute_desc, 0, 1);
        *out_compute = 0;
    }
    // SAFETY: [Category 3/4 — Dereference] Check `stream_desc`.
    let Some(d) = (unsafe { stream_desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if d.size_in_bytes != 0 && d.p_pipeline_state_subobject_stream.is_null() {
        return E_INVALIDARG;
    }

    // SAFETY: [Category 3/6 — Dereference] `graphics_desc` is valid and zeroed.
    let g = unsafe { &mut *graphics_desc };
    // SAFETY: [Category 3/6 — Dereference] `compute_desc` is valid and zeroed.
    let c = unsafe { &mut *compute_desc };
    g.depth_stencil_state.depth_enable = 1;
    g.depth_stencil_state.depth_write_mask = 1; // D3D12_DEPTH_WRITE_MASK_ALL
    g.depth_stencil_state.depth_func = 2; // D3D12_COMPARISON_FUNC_LESS
    let default_op = D3d12DepthStencilOpDesc {
        stencil_fail_op: 1,       // D3D12_STENCIL_OP_KEEP
        stencil_depth_fail_op: 1, // D3D12_STENCIL_OP_KEEP
        stencil_pass_op: 1,       // D3D12_STENCIL_OP_KEEP
        stencil_func: 8,          // D3D12_COMPARISON_FUNC_ALWAYS
    };
    g.depth_stencil_state.front_face = default_op;
    g.depth_stencil_state.back_face = default_op;
    g.rasterizer_state.fill_mode = 3; // D3D12_FILL_MODE_SOLID
    g.rasterizer_state.cull_mode = 3; // D3D12_CULL_MODE_BACK
    g.rasterizer_state.depth_clip_enable = 1;
    g.blend_state.render_target[0].render_target_write_mask = 0x0F; // D3D12_COLOR_WRITE_ENABLE_ALL
    g.sample_desc = DxgiSampleDesc {
        count: 1,
        quality: 0,
    };
    g.sample_mask = u32::MAX; // D3D12_DEFAULT_SAMPLE_MASK

    let mut at = d.p_pipeline_state_subobject_stream.cast::<u8>();
    // SAFETY: [Category 10 — Bounds] Caller guarantees stream buffer spans `d.size_in_bytes`.
    let end = if d.size_in_bytes == 0 {
        at
    } else {
        unsafe { at.add(d.size_in_bytes) }
    };
    let mut seen: u64 = 0;

    while (at as usize) < (end as usize) {
        let remaining = (end as usize) - (at as usize);
        if remaining < size_of::<u32>() {
            return E_INVALIDARG;
        }
        // SAFETY: [Category 3/4 — Dereference] `remaining >= 4`.
        let sub_type = unsafe { ptr::read_unaligned(at.cast::<u32>()) };
        if sub_type >= 64 || ((seen >> sub_type) & 1) != 0 {
            return E_INVALIDARG;
        }
        seen |= 1u64 << sub_type;
        match sub_type {
            0x0 => {
                // ROOT_SIGNATURE
                let Some(v) = (unsafe { take_subobject::<*const c_void>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.p_root_signature = v;
                c.p_root_signature = v;
            }
            0x1 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.vs = v;
            }
            0x2 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.ps = v;
            }
            0x3 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.ds = v;
            }
            0x4 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.hs = v;
            }
            0x5 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.gs = v;
            }
            0x6 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                c.cs = v;
            }
            0x7 => {
                let Some(v) = (unsafe { take_subobject::<D3d12StreamOutputDesc>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.stream_output = v;
            }
            0x8 => {
                let Some(v) = (unsafe { take_subobject::<D3d12BlendDesc>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.blend_state = v;
            }
            0x9 => {
                let Some(v) = (unsafe { take_subobject::<u32>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.sample_mask = v;
            }
            0xa => {
                let Some(v) = (unsafe { take_subobject::<D3d12RasterizerDesc>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.rasterizer_state = v;
            }
            0xb => {
                let Some(v) = (unsafe { take_subobject::<D3d12DepthStencilDesc>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.depth_stencil_state = v;
            }
            0xc => {
                let Some(v) = (unsafe { take_subobject::<D3d12InputLayoutDesc>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.input_layout = v;
            }
            0xd => {
                let Some(v) = (unsafe { take_subobject::<i32>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.ib_strip_cut_value = v;
            }
            0xe => {
                let Some(v) = (unsafe { take_subobject::<i32>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.primitive_topology_type = v;
            }
            0xf => {
                let Some(v) = (unsafe { take_subobject::<D3d12RtFormatArray>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.rtv_formats = v.rt_formats;
                g.num_render_targets = v.num_render_targets;
            }
            0x10 => {
                let Some(v) = (unsafe { take_subobject::<u32>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.dsv_format = v;
            }
            0x11 => {
                let Some(v) = (unsafe { take_subobject::<DxgiSampleDesc>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.sample_desc = v;
            }
            0x12 => {
                let Some(v) = (unsafe { take_subobject::<u32>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.node_mask = v;
                c.node_mask = v;
            }
            0x13 => {
                let Some(v) = (unsafe { take_subobject::<D3d12CachedPipelineState>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.cached_pso = v;
                c.cached_pso = v;
            }
            0x14 => {
                let Some(v) = (unsafe { take_subobject::<i32>(&mut at, end) }) else {
                    return E_INVALIDARG;
                };
                g.flags = v;
                c.flags = v;
            }
            0x15 => {
                let Some(v) = (unsafe { take_subobject::<D3d12DepthStencilDesc1>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                g.depth_stencil_state = D3d12DepthStencilDesc {
                    depth_enable: v.depth_enable,
                    depth_write_mask: v.depth_write_mask,
                    depth_func: v.depth_func,
                    stencil_enable: v.stencil_enable,
                    stencil_read_mask: v.stencil_read_mask,
                    stencil_write_mask: v.stencil_write_mask,
                    front_face: v.front_face,
                    back_face: v.back_face,
                };
            }
            0x16 => {
                if unsafe { take_subobject::<D3d12ViewInstancingDesc>(&mut at, end) }.is_none() {
                    return E_INVALIDARG;
                }
            }
            0x18 | 0x19 => {
                let Some(v) = (unsafe { take_subobject::<D3d12ShaderBytecode>(&mut at, end) })
                else {
                    return E_INVALIDARG;
                };
                if !v.p_shader_bytecode.is_null() {
                    return E_NOTIMPL;
                }
            }
            _ => return E_INVALIDARG,
        }
    }

    let is_compute = !c.cs.p_shader_bytecode.is_null();
    // SAFETY: [Category 3/6 — Dereference] `out_compute` is non-null and writable.
    unsafe { *out_compute = u8::from(is_compute) };
    let drawing = (1u64 << 0x1) | (1u64 << 0x18) | (1u64 << 0x19);
    if is_compute && (seen & drawing) != 0 {
        E_INVALIDARG
    } else {
        S_OK
    }
}

/// Forwards `ID3D12Device::CheckFeatureSupport`, flattening `D3D12_FEATURE_FEATURE_LEVELS` inline.
///
/// # Safety
/// `this` must be a valid `MnProxy`; `data` must be valid for `size` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_check_feature(
    this: *mut MnProxy,
    call_id: u32,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> i32 {
    let mut p = MnD3dPCheckFeatureSupport {
        self_: this as usize as u64,
        ret: 0,
        feature,
        feature_data: data as usize as u64,
        feature_data_size: size,
        aux: [0, 0],
    };

    let mut flat: Vec<u8> = Vec::new();
    let levels_sz = size_of::<D3d12FeatureDataFeatureLevels>();
    let mut flatten = false;
    if feature == D3D12_FEATURE_FEATURE_LEVELS && !data.is_null() && size as usize == levels_sz {
        // SAFETY: [Category 3/4 — Dereference] Checked `size == size_of::<D3d12FeatureDataFeatureLevels>()`.
        let levels = unsafe { ptr::read_unaligned(data.cast::<D3d12FeatureDataFeatureLevels>()) };
        if !levels.p_feature_levels_requested.is_null() && levels.num_feature_levels <= 64 {
            flatten = true;
            let count = levels.num_feature_levels as usize;
            flat.resize(levels_sz + 4 * count, 0);
            // SAFETY: [Category 3/10 — Copy] `data` has `levels_sz` bytes and `p_feature_levels_requested` has `count` `u32`s.
            unsafe {
                ptr::copy_nonoverlapping(data.cast::<u8>(), flat.as_mut_ptr(), levels_sz);
                ptr::copy_nonoverlapping(
                    levels.p_feature_levels_requested.cast::<u8>(),
                    flat.as_mut_ptr().add(levels_sz),
                    4 * count,
                );
            }
            p.feature_data = flat.as_mut_ptr() as usize as u64;
            p.feature_data_size = flat.len() as u32;
            p.aux[0] = levels_sz as u64;
        }
    }

    let s = cb_d3d_call(call_id, 0, (&raw mut p).cast());
    let hr = if s != 0 { d3d_hr(s) } else { p.ret as i32 };
    if flatten && hr >= 0 {
        // SAFETY: [Category 3/4 — Dereference] `flat` starts with `D3d12FeatureDataFeatureLevels`.
        let out_levels =
            unsafe { ptr::read_unaligned(flat.as_ptr().cast::<D3d12FeatureDataFeatureLevels>()) };
        // SAFETY: [Category 3/6 — Dereference] `data` is valid `D3d12FeatureDataFeatureLevels`.
        let mut orig = unsafe { ptr::read_unaligned(data.cast::<D3d12FeatureDataFeatureLevels>()) };
        orig.max_supported_feature_level = out_levels.max_supported_feature_level;
        // SAFETY: [Category 3/6 — Dereference] Write updated `max_supported_feature_level`.
        unsafe { ptr::write_unaligned(data.cast::<D3d12FeatureDataFeatureLevels>(), orig) };
    }
    hr
}

/// Implements `ID3D12Device5::EnumerateMetaCommands` (`*count = 0`, `S_OK`).
///
/// # Safety
/// `count` must be valid and writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_meta_commands(count: *mut u32) -> i32 {
    if count.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/6 — Dereference] `count` is writable.
    unsafe { *count = 0 };
    S_OK
}

/// Implements `ID3D12Device5::EnumerateMetaCommandParameters` (`E_INVALIDARG`).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_meta_command_parameters() -> i32 {
    E_INVALIDARG
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::res_of;
    use crate::proxy::registry::{mn_proxy_out, mn_proxy_release, test_helpers::*};
    use crate::proxy::{
        mn_proxy_init_callbacks, test_lock, MnD3dQueryArgs, MnProxyCallbacks, E_FAIL,
    };
    use core::ffi::c_char;

    #[test]
    fn pack_subresources_aligns_offsets_and_copies_payloads() {
        let r = res_of(3, 28, 4, 4, 1, 2, 1); // 2 mips: 4x4 RGBA8 (64B) + 2x2 RGBA8 (16B)
        let mip0 = [0xAAu8; 64];
        let mip1 = [0xBBu8; 16];
        let init = [
            D3dSubresourceData {
                p_sys_mem: mip0.as_ptr().cast(),
                sys_mem_pitch: 16,
                sys_mem_slice_pitch: 0,
            },
            D3dSubresourceData {
                p_sys_mem: mip1.as_ptr().cast(),
                sys_mem_pitch: 8,
                sys_mem_slice_pitch: 0,
            },
        ];
        let mut ptr_out: *mut u8 = ptr::null_mut();
        let mut len_out: usize = 0;
        let ok = unsafe {
            mn_proxy_pack_subresources(
                &raw const r,
                init.as_ptr(),
                &raw mut ptr_out,
                &raw mut len_out,
            )
        };
        assert_eq!(ok, 1);
        // Header: 8 + 2*16 = 40. Mip0: 64 bytes -> aligned 64 -> next offset 104. Mip1: 2*8 = 16 -> total 120?
        // Wait: 2x2 RGBA8 with pitch 8: (2-1)*8 + 2*4 = 16 bytes -> padded 16 -> total 40 + 64 + 16 = 120!
        assert_eq!(len_out, 120);
        let bytes = unsafe { core::slice::from_raw_parts(ptr_out, len_out) };
        assert_eq!(u32::from_ne_bytes(bytes[0..4].try_into().unwrap()), 2);
        assert!(bytes[40..104].iter().all(|&b| b == 0xAA));
        assert!(bytes[104..120].iter().all(|&b| b == 0xBB));
        unsafe { mn_proxy_free_bytes(ptr_out, len_out) };
    }

    #[test]
    fn piece_map_unmap_and_command_list_invalidation() {
        let _guard = test_lock();

        static PIECES_CALLS: core::sync::atomic::AtomicUsize =
            core::sync::atomic::AtomicUsize::new(0);
        static PIECE_BUF: [u8; 64] = [0x55; 64];

        unsafe extern "C" fn get_ctx_type(_p: *mut MnProxy) -> u32 {
            D3D11_DEVICE_CONTEXT_IMMEDIATE
        }

        unsafe extern "C" fn piece_d3d_call(id: u32, _flags: u32, params: *mut c_void) -> i32 {
            match id {
                super::super::MN_D3D_OP_QUERY => {
                    let q = unsafe { &mut *params.cast::<MnD3dQueryArgs>() };
                    q.hr = S_OK;
                    q.out = q.handle + 2000;
                    q.ifaces[0] = 1 << 4; // IMTLD3D11ContextExt2
                    0
                }
                923 => {
                    // GetPieces
                    let n = PIECES_CALLS.fetch_add(1, Ordering::Relaxed);
                    let g = unsafe { &mut *params.cast::<MnD3dPGetPieces>() };
                    g.ret = 0;
                    let slice = unsafe {
                        core::slice::from_raw_parts_mut(
                            ptr::with_exposed_provenance_mut::<MnD3dPiece>(g.pieces as usize),
                            g.count.max(1) as usize,
                        )
                    };
                    for (i, slot) in slice.iter_mut().enumerate() {
                        slot.id = ((n as u64 + 1) << 16) | (i as u64 + 1);
                        slot.blob = (&raw const PIECE_BUF) as usize as u64;
                        slot.row_pitch = 64;
                        slot.depth_pitch = 64;
                    }
                    0
                }
                924 => 0, // UsePiece
                _ => 0,
            }
        }

        unsafe extern "C" fn mock_iface_count() -> i32 {
            6
        }
        unsafe extern "C" fn mock_iface_base(_i: i32) -> i32 {
            -1
        }
        unsafe extern "C" fn mock_iface_of_iid(_iid: *const c_void) -> i32 {
            4
        }
        unsafe extern "C" fn mock_iface_name(i: i32) -> *const c_char {
            match i {
                1 => c"ID3D11DeviceContext".as_ptr(),
                4 => c"IMTLD3D11ContextExt2".as_ptr(),
                5 => c"ID3D11CommandList".as_ptr(),
                _ => c"Other".as_ptr(),
            }
        }
        unsafe extern "C" fn mock_vtable(_d: i32) -> *const *const c_void {
            (&raw const VTABLE_DUMMY).cast()
        }

        objs_map().lock().unwrap().clear();
        PIECES_CALLS.store(0, Ordering::Relaxed);
        let cb = MnProxyCallbacks {
            iface_count: Some(mock_iface_count),
            iface_base: Some(mock_iface_base),
            iface_of_iid: Some(mock_iface_of_iid),
            iface_name: Some(mock_iface_name),
            vtable_of: Some(mock_vtable),
            d3d_call: Some(piece_d3d_call),
            com_addref: None,
            com_release: None,
            end_pacing: None,
            free_wsi_saved: None,
        };
        unsafe { mn_proxy_init_callbacks(&raw const cb) };

        let mut ctx_ifaces = [0u64; 9];
        ctx_ifaces[0] = (1 << 1) | (1 << 4);
        ctx_ifaces[4] = 1 << 4;
        let ctx =
            unsafe { mn_proxy_out(600, 1, ptr::null(), ctx_ifaces.as_ptr()) }.cast::<MnProxy>();

        let mut res_ifaces = [0u64; 9];
        res_ifaces[0] = 1 << 0;
        let res =
            unsafe { mn_proxy_out(601, 0, ptr::null(), res_ifaces.as_ptr()) }.cast::<MnProxy>();
        let buf_desc = res_of(D3D11_RESOURCE_DIMENSION_BUFFER, 0, 64, 1, 1, 1, 1);
        unsafe { mn_proxy_set_res(res, &raw const buf_desc, 777) };
        assert_eq!(unsafe { mn_proxy_alloc_of(res) }, 777);

        let mut mapped = D3d11MappedSubresource {
            p_data: ptr::null_mut(),
            row_pitch: 0,
            depth_pitch: 0,
        };
        let mut hr = E_FAIL;
        // WRITE_DISCARD pulls 8 pieces; Unmap makes piece current.
        assert_eq!(
            unsafe {
                mn_proxy_piece_map(
                    ctx,
                    res,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    &raw mut mapped,
                    &raw mut hr,
                    923,
                    576,
                    Some(get_ctx_type),
                )
            },
            1
        );
        assert_eq!(hr, S_OK);
        assert_eq!(mapped.p_data, (&raw const PIECE_BUF).cast_mut().cast());
        assert_eq!(
            unsafe { mn_proxy_unmap11(ctx, res, 0, 924, Some(get_ctx_type)) },
            1
        );

        // WRITE_NO_OVERWRITE reuses the current piece without calling GetPieces again.
        assert_eq!(
            unsafe {
                mn_proxy_piece_map(
                    ctx,
                    res,
                    0,
                    D3D11_MAP_WRITE_NO_OVERWRITE,
                    &raw mut mapped,
                    &raw mut hr,
                    923,
                    576,
                    Some(get_ctx_type),
                )
            },
            1
        );
        assert_eq!(PIECES_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(
            unsafe { mn_proxy_unmap11(ctx, res, 0, 924, Some(get_ctx_type)) },
            1
        );

        // Deferred context list execution invalidates `current` and matching allocation pieces.
        let mut def_ifaces = [0u64; 9];
        def_ifaces[0] = 1 << 1;
        let def_ctx =
            unsafe { mn_proxy_out(602, 1, ptr::null(), def_ifaces.as_ptr()) }.cast::<MnProxy>();
        unsafe {
            (*(*def_ctx).obj.cast::<MnObj>())
                .inner
                .lock()
                .unwrap()
                .immediate = -1;
            mn_proxy_map11_fallback_note(def_ctx, res, D3D11_MAP_WRITE_DISCARD);
        }
        let mut list_ifaces = [0u64; 9];
        list_ifaces[0] = 1 << 5;
        let cmd_list =
            unsafe { mn_proxy_out(603, 5, ptr::null(), list_ifaces.as_ptr()) }.cast::<MnProxy>();
        unsafe {
            mn_proxy_finish_list_commit(def_ctx, cmd_list, 1);
            mn_proxy_execute_list_invalidate(cmd_list);
        }
        let res_obj = unsafe { &*((*res).obj.cast::<MnObj>()) };
        let g = res_obj.inner.lock().unwrap();
        assert!(!g.stashes[0].has_current);
        assert!(g.stashes[0].free.is_empty());
        drop(g);

        unsafe {
            mn_proxy_release(cmd_list);
            mn_proxy_release(def_ctx);
            mn_proxy_release(res);
            mn_proxy_release(ctx);
        }
    }

    #[test]
    fn read_stream_parses_graphics_compute_and_rejects_conflicts() {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Sub<T: Copy> {
            ty: u32,
            data: T,
        }

        let ptr_sz = size_of::<*const c_void>();
        let mut buf = vec![0u8; 256];
        let shader = D3d12ShaderBytecode {
            p_shader_bytecode: 0x1000usize as *const c_void,
            bytecode_length: 32,
        };
        let cs_sub = Sub {
            ty: 0x6,
            data: shader,
        };
        let cs_step = size_of::<Sub<D3d12ShaderBytecode>>().div_ceil(ptr_sz) * ptr_sz;
        unsafe {
            ptr::write_unaligned(buf.as_mut_ptr().cast(), cs_sub);
        }
        let desc = D3d12PipelineStateStreamDesc {
            size_in_bytes: cs_step,
            p_pipeline_state_subobject_stream: buf.as_ptr().cast(),
        };
        let mut g = unsafe { core::mem::zeroed::<D3d12GraphicsPipelineStateDesc>() };
        let mut c = unsafe { core::mem::zeroed::<D3d12ComputePipelineStateDesc>() };
        let mut is_compute = 0u8;
        assert_eq!(
            unsafe {
                mn_proxy_read_stream(&raw const desc, &raw mut g, &raw mut c, &raw mut is_compute)
            },
            S_OK
        );
        assert_eq!(is_compute, 1);
        assert_eq!(c.cs.bytecode_length, 32);

        // Mixing CS and VS must return E_INVALIDARG.
        let vs_sub = Sub {
            ty: 0x1,
            data: shader,
        };
        unsafe {
            ptr::write_unaligned(buf.as_mut_ptr().add(cs_step).cast(), vs_sub);
        }
        let bad_desc = D3d12PipelineStateStreamDesc {
            size_in_bytes: cs_step * 2,
            p_pipeline_state_subobject_stream: buf.as_ptr().cast(),
        };
        assert_eq!(
            unsafe {
                mn_proxy_read_stream(
                    &raw const bad_desc,
                    &raw mut g,
                    &raw mut c,
                    &raw mut is_compute,
                )
            },
            E_INVALIDARG
        );

        // Mesh shader with bytecode must return E_NOTIMPL.
        let ms_sub = Sub {
            ty: 0x19,
            data: shader,
        };
        unsafe {
            ptr::write_unaligned(buf.as_mut_ptr().cast(), ms_sub);
        }
        let ms_desc = D3d12PipelineStateStreamDesc {
            size_in_bytes: cs_step,
            p_pipeline_state_subobject_stream: buf.as_ptr().cast(),
        };
        assert_eq!(
            unsafe {
                mn_proxy_read_stream(
                    &raw const ms_desc,
                    &raw mut g,
                    &raw mut c,
                    &raw mut is_compute,
                )
            },
            E_NOTIMPL
        );
    }

    #[test]
    fn blob_read_once_and_check_feature_levels_flatten() {
        let _guard = test_lock();
        static BLOB_BYTES: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];
        static BLOB_CALLS: core::sync::atomic::AtomicUsize =
            core::sync::atomic::AtomicUsize::new(0);

        unsafe extern "C" fn blob_and_feature_call(
            id: u32,
            _flags: u32,
            params: *mut c_void,
        ) -> i32 {
            match id {
                MN_D3D_OP_BLOB => {
                    BLOB_CALLS.fetch_add(1, Ordering::Relaxed);
                    let b = unsafe { &mut *params.cast::<MnD3dBlobArgs>() };
                    b.size = BLOB_BYTES.len() as u64;
                    if b.dst != 0 && b.cap >= b.size {
                        unsafe {
                            ptr::copy_nonoverlapping(
                                BLOB_BYTES.as_ptr(),
                                ptr::with_exposed_provenance_mut::<u8>(b.dst as usize),
                                BLOB_BYTES.len(),
                            );
                        }
                    }
                    0
                }
                118 => {
                    let p = unsafe { &mut *params.cast::<MnD3dPCheckFeatureSupport>() };
                    assert_eq!(p.aux[0], size_of::<D3d12FeatureDataFeatureLevels>() as u64);
                    let hdr = unsafe {
                        &mut *ptr::with_exposed_provenance_mut::<D3d12FeatureDataFeatureLevels>(
                            p.feature_data as usize,
                        )
                    };
                    hdr.max_supported_feature_level = 0xC100;
                    p.ret = 0;
                    0
                }
                _ => 0,
            }
        }

        install_mock_callbacks();
        BLOB_CALLS.store(0, Ordering::Relaxed);
        let mut cb = super::super::callbacks();
        cb.d3d_call = Some(blob_and_feature_call);
        unsafe { mn_proxy_init_callbacks(&raw const cb) };

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0;
        let blob = unsafe { mn_proxy_out(900, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        assert_eq!(unsafe { mn_proxy_blob_size(blob) }, 4);
        let p1 = unsafe { mn_proxy_blob_pointer(blob) };
        let p2 = unsafe { mn_proxy_blob_pointer(blob) };
        assert_eq!(p1, p2);
        assert_eq!(BLOB_CALLS.load(Ordering::Relaxed), 2); // size + payload, never re-read
        assert_eq!(
            unsafe { core::slice::from_raw_parts(p1.cast::<u8>(), 4) },
            &BLOB_BYTES
        );

        let requested = [0xB000u32, 0xC000u32, 0xC100u32];
        let mut levels = D3d12FeatureDataFeatureLevels {
            num_feature_levels: 3,
            p_feature_levels_requested: requested.as_ptr(),
            max_supported_feature_level: 0,
        };
        let hr = unsafe {
            mn_proxy_check_feature(
                blob,
                118,
                D3D12_FEATURE_FEATURE_LEVELS,
                (&raw mut levels).cast(),
                size_of::<D3d12FeatureDataFeatureLevels>() as u32,
            )
        };
        assert_eq!(hr, S_OK);
        assert_eq!(levels.max_supported_feature_level, 0xC100);

        let mut mc = 99u32;
        assert_eq!(unsafe { mn_proxy_meta_commands(&raw mut mc) }, S_OK);
        assert_eq!(mc, 0);
        assert_eq!(mn_proxy_meta_command_parameters(), E_INVALIDARG);

        unsafe {
            assert_eq!(mn_proxy_release(blob), 0);
        }
    }
}
