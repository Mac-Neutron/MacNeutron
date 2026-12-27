//! Guest COM hooks, DLL exports, and transport entry points (`vm/d3d/guest/proxy.cpp`).

use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::mem::{size_of, transmute_copy};
use core::ptr;
use core::sync::atomic::{fence, Ordering};
use std::sync::{Once, OnceLock};

use crate::formats::{described_ok, res_of, subresource_bytes, D3d11Box, MnRes};

use super::barriers::{legacy_barriers, D3d12BarrierGroup, D3d12ResourceBarrier};
use super::cache::{
    mn_proxy_frequency_get, mn_proxy_frequency_set, mn_proxy_get_background,
    mn_proxy_get_buffer_count, mn_proxy_get_cached_fullscreen, mn_proxy_get_pace,
    mn_proxy_get_source_size, mn_proxy_heap_desc_get, mn_proxy_heap_desc_set,
    mn_proxy_mirror_load, mn_proxy_mirror_store, mn_proxy_note_queue_execute,
    mn_proxy_queue_desc_get, mn_proxy_queue_desc_set, record_present_latency_at,
    mn_proxy_resized, mn_proxy_resource_desc1_get, mn_proxy_resource_desc1_set,
    mn_proxy_resource_desc_get, mn_proxy_resource_desc_set,
    mn_proxy_resource_desc_set_from_create, mn_proxy_scaler_desc_get, mn_proxy_scaler_desc_set,
    mn_proxy_set_background, mn_proxy_set_buffer_count, mn_proxy_set_latency, mn_proxy_set_mirror,
    mn_proxy_set_pace, mn_proxy_set_source_size, mn_proxy_store_cached_buffer,
    mn_proxy_swapchain_presented, mn_proxy_take_cached_buffer, mn_proxy_update_fullscreen_cache,
    mn_proxy_video_memory_get, mn_proxy_video_memory_invalidate, mn_proxy_video_memory_set,
    mn_proxy_window_of,
};
use super::descriptors::{
    begin_global_drain, desc_thread_id, descriptor_reads_guard, end_global_drain,
    mn_proxy_call_descriptor_write, mn_proxy_clear_uav_begin, mn_proxy_clear_uav_end,
    mn_proxy_copy_descriptors, mn_proxy_copy_descriptors_simple, mn_proxy_descriptor_inc,
    mn_proxy_heap_start_cached, mn_proxy_heap_start_record, mn_proxy_set_descriptor_inc,
    needs_handoff_state, rollback_stamp, stamp_state, MnSpanSnap,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
    D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
};
use super::pacing::{
    drain, end_pacing, latency_object, on_event, pace_after, pace_before, spend, start_pacing,
    timed_present, update_waitable_latency, wait_fence, MnPacing, DXGI_PRESENT_TEST,
};
use super::pieces::{
    mn_proxy_alloc_of, mn_proxy_blob_pointer, mn_proxy_blob_size, mn_proxy_check_feature,
    mn_proxy_execute_list_invalidate, mn_proxy_finish_list_commit, mn_proxy_free_bytes,
    mn_proxy_get_res, mn_proxy_map11_fallback_note, mn_proxy_meta_command_parameters,
    mn_proxy_meta_commands, mn_proxy_pack_subresources, mn_proxy_piece_map, mn_proxy_read_stream,
    mn_proxy_set_res, mn_proxy_unmap11,
};
use super::private_data::{
    mn_proxy_get_private_data, mn_proxy_set_name_w, mn_proxy_set_private_data,
    mn_proxy_set_private_data_interface,
};
use super::registry::{
    hold_by_handle, mn_proxy_add_ref, mn_proxy_install_idle_fence, mn_proxy_mt_enter,
    mn_proxy_mt_leave, mn_proxy_proxy_for_iface_name, mn_proxy_query_interface, mn_proxy_record,
    mn_proxy_record_flags, mn_proxy_release, mn_proxy_take_idle_fence, root_obj_of, MnObj,
    LIST_STATE_CLOSED, LIST_STATE_OPEN,
};
use super::shared_fence::{open_shared_fence, share_fence};
use super::win32::{SetEvent, Sleep};
use super::wsi_bridge::{bind_window, push_displays, push_window, replay};
use super::{
    mn_proxy_call, mn_proxy_hr, mn_proxy_iid, mn_proxy_is_device_removed,
    mn_proxy_is_ours, mn_proxy_now_us, mn_proxy_tracing, mn_proxy_unhandled, MnGuid, MnProxy,
    DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAS_STILL_DRAWING, E_FAIL, E_INVALIDARG,
    E_OUTOFMEMORY, E_POINTER, MN_D3D_ARG_ASYNC, MN_D3D_ARG_HANDOFF, MN_D3D_OP_TRACE, S_OK,
};

#[cfg(has_proxies)]
use super::proxies::*;

#[cfg(not(has_proxies))]
#[allow(non_upper_case_globals)]
mod fallback_ids {
    pub const MN_D3D_ID_ID3D12Resource_Map: u32 = 0;
    pub const MN_D3D_ID_ID3D12Resource_Unmap: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateCommandList: u32 = 0;
    pub const MN_D3D_ID_ID3D12GraphicsCommandList_Close: u32 = 0;
    pub const MN_D3D_ID_ID3D12GraphicsCommandList_Reset: u32 = 0;
    pub const MN_D3D_ID_ID3D12CommandAllocator_Reset: u32 = 0;
    pub const MN_D3D_ID_IMTLD3D12CommandListExt_TemporalUpscale: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateFence: u32 = 0;
    pub const MN_D3D_ID_ID3D12Fence_GetCompletedValue: u32 = 0;
    pub const MN_D3D_ID_ID3D12Fence_Signal: u32 = 0;
    pub const MN_D3D_ID_ID3D12Fence_SetEventOnCompletion: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device1_SetEventOnMultipleFenceCompletion: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device5_CreateFence: u32 = 0;
    pub const MN_D3D_ID_ID3D11Fence_GetCompletedValue: u32 = 0;
    pub const MN_D3D_ID_ID3D11Fence_SetEventOnCompletion: u32 = 0;
    pub const MN_D3D_ID_ID3D11DeviceContext3_Flush1: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CheckFeatureSupport: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device_CreateBuffer: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device_CreateTexture1D: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device_CreateTexture2D: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device_CreateTexture3D: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device3_CreateTexture2D1: u32 = 0;
    pub const MN_D3D_ID_ID3D11Device3_CreateTexture3D1: u32 = 0;
    pub const MN_D3D_ID_ID3D10Device_CreateBuffer: u32 = 0;
    pub const MN_D3D_ID_ID3D10Device_CreateTexture1D: u32 = 0;
    pub const MN_D3D_ID_ID3D10Device_CreateTexture2D: u32 = 0;
    pub const MN_D3D_ID_ID3D10Device_CreateTexture3D: u32 = 0;
    pub const MN_D3D_ID_ID3D11DeviceContext_UpdateSubresource: u32 = 0;
    pub const MN_D3D_ID_ID3D11DeviceContext1_UpdateSubresource1: u32 = 0;
    pub const MN_D3D_ID_ID3D10Device_UpdateSubresource: u32 = 0;
    pub const MN_D3D_ID_IMTLD3D11ContextExt2_GetPieces: u32 = 0;
    pub const MN_D3D_ID_IMTLD3D11ContextExt2_UsePiece: u32 = 0;
    pub const MN_D3D_ID_ID3D11DeviceContext_Map: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateConstantBufferView: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateShaderResourceView: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateUnorderedAccessView: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateRenderTargetView: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateDepthStencilView: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CreateSampler: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CopyDescriptors: u32 = 0;
    pub const MN_D3D_ID_ID3D12Device_CopyDescriptorsSimple: u32 = 0;
    pub const MN_D3D_ID_ID3D10Buffer_Map: u32 = 0;
    pub const MN_D3D_ID_ID3D10Texture1D_Map: u32 = 0;
    pub const MN_D3D_ID_ID3D10Texture2D_Map: u32 = 0;
    pub const MN_D3D_ID_ID3D10Texture3D_Map: u32 = 0;
}
#[cfg(not(has_proxies))]
use fallback_ids::*;

#[cfg(not(has_proxies))]
use super::proxies_fallback::*;

// ---- C FFI to `ifaces.c` and winemetal/loopback transport ----

#[repr(C)]
struct MnD3dIface {
    name: *const c_char,
    iid: [u8; 16],
    nfamily: u16,
    family: *const u8,
    base: i16,
}

#[repr(C)]
struct MnD3dArgs {
    id: u32,
    flags: u32,
    params: u64,
}

extern "C" {
    static mn_d3d_ifaces: [MnD3dIface; 0];
    fn mn_d3d_iface_of(iid: *const c_void) -> i32;
    #[cfg(not(has_proxies))]
    static mn_d3d_ifaces_count: u32;
}

#[cfg(windows)]
extern "C" {
    // Note: `WMTForward` in `winemetal.dll.a` is `cdecl` (`extern "C"`), even on i686.
    fn WMTForward(call: u32, params: *mut c_void) -> u32;
}

#[cfg(not(windows))]
extern "C" {
    fn mn_d3d_unix_call(args: *mut c_void) -> i32;
}

#[inline(always)]
pub(crate) unsafe fn call_raw(id: u32, flags: u32, params: *mut c_void) -> i32 {
    let mut a = MnD3dArgs {
        id,
        flags,
        params: params as usize as u64,
    };
    #[cfg(windows)]
    {
        unsafe { WMTForward(155, (&raw mut a).cast::<c_void>()) as i32 }
    }
    #[cfg(not(windows))]
    {
        unsafe { mn_d3d_unix_call((&raw mut a).cast::<c_void>()) }
    }
}

#[inline(always)]
fn iface_count_val() -> i32 {
    #[cfg(has_proxies)]
    {
        MN_D3D_IFACES as i32
    }
    #[cfg(not(has_proxies))]
    {
        unsafe { mn_d3d_ifaces_count as i32 }
    }
}

// ---- Proxy Core Callbacks & Boot ----

#[inline(always)]
pub(crate) fn cb_iface_count() -> i32 {
    iface_count_val()
}

#[inline(always)]
pub(crate) fn cb_iface_base(iface: i32) -> i32 {
    if iface < 0 || iface >= iface_count_val() {
        return -1;
    }
    i32::from(unsafe {
        (*(&raw const mn_d3d_ifaces)
            .cast::<MnD3dIface>()
            .add(iface as usize))
        .base
    })
}

#[inline(always)]
pub(crate) unsafe fn cb_iface_of_iid(iid: *const c_void) -> i32 {
    if iid.is_null() {
        -1
    } else {
        unsafe { mn_d3d_iface_of(iid) }
    }
}

#[inline(always)]
pub(crate) fn cb_iface_name(iface: i32) -> *const c_char {
    if iface < 0 || iface >= iface_count_val() {
        return c"?".as_ptr();
    }
    unsafe {
        (*(&raw const mn_d3d_ifaces)
            .cast::<MnD3dIface>()
            .add(iface as usize))
        .name
    }
}

#[inline(always)]
pub(crate) fn cb_vtable_of(derived_iface: i32) -> *const *const c_void {
    #[cfg(has_proxies)]
    {
        super::proxies::vtable_of(derived_iface)
    }
    #[cfg(not(has_proxies))]
    {
        let _ = derived_iface;
        ptr::null()
    }
}

#[inline(always)]
pub(crate) unsafe fn cb_com_addref(iface_ptr: *mut c_void) -> u32 {
    if iface_ptr.is_null() {
        return 0;
    }
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { vslot(iface_ptr, 1) };
    unsafe { f(iface_ptr) }
}

#[inline(always)]
pub(crate) unsafe fn cb_com_release(iface_ptr: *mut c_void) -> u32 {
    if iface_ptr.is_null() {
        return 0;
    }
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { vslot(iface_ptr, 2) };
    unsafe { f(iface_ptr) }
}

#[inline(always)]
pub(crate) unsafe fn cb_end_pacing(p: *mut c_void) {
    unsafe { end_pacing(p.cast::<MnPacing>()) };
}

#[inline(always)]
pub(crate) fn cb_free_wsi_saved(_: *mut c_void) {}

unsafe extern "C" fn get_ctx_type_cb(ctx: *mut MnProxy) -> u32 {
    if ctx.is_null() {
        return 0;
    }
    // `ID3D11DeviceContext::GetType` = slot 112.
    let f: unsafe extern "system" fn(*mut MnProxy) -> u32 = unsafe { vslot(ctx.cast(), 112) };
    unsafe { f(ctx) }
}

/// No-op in pure-Rust builds; proxy callbacks dispatch directly without `Once`/`RwLock`.
#[inline(always)]
pub fn init_proxy_core() {}

// ---- Public Guest Proxy Entry Points (Expected by proxies.rs & IUnknown) ----

/// Converts a transport status to `HRESULT`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_d3d_hr(status: i32) -> i32 {
    init_proxy_core();
    mn_proxy_hr(status)
}

/// Unwraps another wrapper layer (e.g. NVIDIA Streamline) to our underlying `MnProxy` handle.
///
/// # Safety
/// `object` must be null or a valid COM interface pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_in(object: *const c_void) -> u64 {
    init_proxy_core();
    if object.is_null() || unsafe { mn_proxy_is_ours(object) } != 0 {
        return object as usize as u64;
    }
    let mut ours = ptr::null_mut();
    let qi: unsafe extern "system" fn(*const c_void, *const c_void, *mut *mut c_void) -> i32 =
        unsafe { vslot(object.cast_mut(), 0) };
    if unsafe { qi(object, mn_proxy_iid(), &raw mut ours) } < 0 || ours.is_null() {
        return object as usize as u64;
    }
    unsafe { cb_com_release(ours) };
    ours as usize as u64
}

/// Logs an unhandled or refused D3D call once and traces it to the host.
///
/// # Safety
/// `name` must be null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_d3d_unhandled(id: u32, name: *const c_char, refused: i32) {
    init_proxy_core();
    unsafe { mn_proxy_unhandled(id, name, refused) };
}

/// `IUnknown::QueryInterface` COM slot 0 (`extern "system"`).
///
/// # Safety
/// Must satisfy COM `QueryInterface` ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn mn_px_QueryInterface(
    this: *mut MnProxy,
    riid: *const c_void,
    out: *mut *mut c_void,
) -> i32 {
    init_proxy_core();
    unsafe { mn_proxy_query_interface(this, riid, out) }
}

/// `IUnknown::AddRef` COM slot 1 (`extern "system"`).
///
/// # Safety
/// `this` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn mn_px_AddRef(this: *mut MnProxy) -> u32 {
    init_proxy_core();
    unsafe { mn_proxy_add_ref(this) }
}

/// `IUnknown::Release` COM slot 2 (`extern "system"`).
///
/// # Safety
/// `this` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn mn_px_Release(this: *mut MnProxy) -> u32 {
    init_proxy_core();
    unsafe { mn_proxy_release(this) }
}

/// Forwards a generated proxy call synchronously through the transport.
///
/// # Safety
/// `params` must match the serialized call `id` structure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_d3d_call(id: u32, params: *mut c_void) -> i32 {
    init_proxy_core();
    unsafe { mn_proxy_call(id, 0, params) }
}

/// Forwards a generated proxy call with explicit `MN_D3D_ARG_*` flags.
///
/// # Safety
/// `params` must match call `id`.
pub unsafe fn mn_d3d_call_with(id: u32, flags: u32, params: *mut c_void) -> i32 {
    init_proxy_core();
    unsafe { mn_proxy_call(id, flags, params) }
}

/// Records a command-list / context call, propagating thread handoff flags.
///
/// # Safety
/// `this` must be a valid recorder proxy and `params` must match `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_d3d_record(
    this: *mut MnProxy,
    id: u32,
    params: *mut c_void,
) -> i32 {
    init_proxy_core();
    unsafe { mn_proxy_record(this, id, params, Some(get_ctx_type_cb)) }
}

// ---- Helper COM vtable accessors & Constants ----

#[inline]
unsafe fn vslot<F: Copy>(obj: *mut c_void, slot: usize) -> F {
    debug_assert_eq!(size_of::<F>(), size_of::<*const c_void>());
    let vtbl = unsafe { *obj.cast::<*const *const c_void>() };
    unsafe { transmute_copy::<*const c_void, F>(&*vtbl.add(slot)) }
}

#[inline]
unsafe fn com_query(obj: *mut c_void, iid: *const MnGuid, out: *mut *mut c_void) -> i32 {
    let qi: unsafe extern "system" fn(*mut c_void, *const MnGuid, *mut *mut c_void) -> i32 =
        unsafe { vslot(obj, 0) };
    unsafe { qi(obj, iid, out) }
}

#[inline]
fn iface_of_iid_bytes(iid: &[u8; 16]) -> i32 {
    unsafe { mn_d3d_iface_of(iid.as_ptr().cast::<c_void>()) }
}

// Little-endian IID bytes (`Data1`, `Data2`, `Data3` LE, then `Data4`) matching Windows GUID layout.
static IID_ID3D12_DEVICE: MnGuid = MnGuid {
    data1: 0x1898_19f1,
    data2: 0x1db6,
    data3: 0x4b57,
    data4: [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
};
static IID_ID3D11_RESOURCE: [u8; 16] = [
    0x12, 0xe7, 0x8e, 0xdc, 0xcd, 0x17, 0x3c, 0x41, 0xb8, 0x4a, 0x8e, 0x7f, 0x5c, 0x04, 0x97, 0x11,
];
static IID_ID3D11_BUFFER: [u8; 16] = [
    0x85, 0x0b, 0x57, 0x48, 0xee, 0xd1, 0xcd, 0x4f, 0xa2, 0x50, 0xeb, 0x35, 0x07, 0x22, 0xb0, 0x37,
];
static IID_ID3D11_TEXTURE1D: [u8; 16] = [
    0x27, 0x5c, 0xfb, 0xf8, 0xb3, 0xc6, 0x75, 0x4f, 0xa4, 0xc8, 0x43, 0x9a, 0xf2, 0xef, 0x56, 0x4c,
];
static IID_ID3D11_TEXTURE2D: [u8; 16] = [
    0xf2, 0xaa, 0x15, 0x6f, 0x08, 0xd2, 0x89, 0x4e, 0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c,
];
static IID_ID3D11_TEXTURE3D: [u8; 16] = [
    0x6e, 0x86, 0x7e, 0x03, 0x6d, 0xf5, 0x57, 0x43, 0xa8, 0xaf, 0x9d, 0xab, 0xbe, 0x6e, 0x25, 0x0e,
];
static IID_ID3D11_TEXTURE2D1: [u8; 16] = [
    0x63, 0xf2, 0x21, 0x51, 0xdf, 0x1e, 0xb6, 0x43, 0x9c, 0x7c, 0x7f, 0x6f, 0x34, 0x6e, 0xd7, 0xbe,
];
static IID_ID3D11_TEXTURE3D1: [u8; 16] = [
    0x64, 0x83, 0x71, 0x0c, 0x22, 0x69, 0x3f, 0x48, 0xaf, 0x6f, 0x30, 0x0c, 0xf7, 0x13, 0xc4, 0x7e,
];
static IID_ID3D11_DEVICE: MnGuid = MnGuid {
    data1: 0xdb6f_6ddb,
    data2: 0xac77,
    data3: 0x4e88,
    data4: [0x82, 0x53, 0x81, 0x9d, 0xf9, 0xbb, 0xf1, 0x40],
};
static IID_ID3D11_DEVICE5: MnGuid = MnGuid {
    data1: 0x8ffd_e202,
    data2: 0xa0e7,
    data3: 0x45df,
    data4: [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0],
};
static IID_ID3D11_FENCE: MnGuid = MnGuid {
    data1: 0xaffd_e9d1,
    data2: 0x1df7,
    data3: 0x4bb7,
    data4: [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80],
};
static IID_ID3D10_DEVICE_CHILD: MnGuid = MnGuid {
    data1: 0x9b7e_4c00,
    data2: 0x342c,
    data3: 0x4106,
    data4: [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0],
};
static IID_ID3D10_RESOURCE: [u8; 16] = [
    0x01, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
static IID_ID3D10_BUFFER: [u8; 16] = [
    0x02, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
static IID_ID3D10_TEXTURE1D: [u8; 16] = [
    0x03, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
static IID_ID3D10_TEXTURE2D: [u8; 16] = [
    0x04, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
static IID_ID3D10_TEXTURE3D: [u8; 16] = [
    0x05, 0x4c, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0,
];
const NVEXT_GUID: MnGuid = MnGuid {
    data1: 0xba0a_f616,
    data2: 0x4a43,
    data3: 0x4259,
    data4: [0x81, 0x5c, 0xdb, 0x3b, 0x89, 0x82, 0x99, 0x05],
};

#[cfg(target_pointer_width = "64")]
const GPSO_DESC_BYTES: usize = 656;
#[cfg(target_pointer_width = "32")]
const GPSO_DESC_BYTES: usize = 572;
#[cfg(target_pointer_width = "64")]
const CPSO_DESC_BYTES: usize = 56;
#[cfg(target_pointer_width = "32")]
const CPSO_DESC_BYTES: usize = 28;

// ---- Next-pointers populated by `mn_d3d_special` ----

static mut PX_CREATE_SWAPCHAIN: *const c_void = ptr::null();
static mut PX_CREATE_FOR_HWND: *const c_void = ptr::null();
static mut PX_RESIZE: *const c_void = ptr::null();
static mut PX_RESIZE1: *const c_void = ptr::null();
static mut PX_RESIZE_TARGET: *const c_void = ptr::null();
static mut PX_FULLSCREEN: *const c_void = ptr::null();
static mut PX_PRESENT: *const c_void = ptr::null();
static mut PX_PRESENT1: *const c_void = ptr::null();
static mut PX_CONTAINING_OUTPUT: *const c_void = ptr::null();
static mut PX_ENUM_OUTPUTS: *const c_void = ptr::null();
static mut PX_GET_BUFFER: *const c_void = ptr::null();
static mut PX_CURRENT_BACK_BUFFER_INDEX: *const c_void = ptr::null();
static mut PX_LAST_PRESENT_COUNT: *const c_void = ptr::null();
static mut PX_GET_FULLSCREEN: *const c_void = ptr::null();
static mut PX_SET_LATENCY: *const c_void = ptr::null();
static mut PX_DEVICE_LATENCY: *const c_void = ptr::null();
static mut PX_UNMAP11: *const c_void = ptr::null();
static mut PX_FINISH: *const c_void = ptr::null();
static mut PX_EXECUTE: *const c_void = ptr::null();
static mut PX_REMOVED_REASON: *const c_void = ptr::null();
static mut PX_FREQUENCY: *const c_void = ptr::null();
static mut PX_RESOURCE_DESC: *const c_void = ptr::null();
static mut PX_RESOURCE_DESC1: *const c_void = ptr::null();
static mut PX_QUEUE_DESC: *const c_void = ptr::null();
static mut PX_EXECUTE_COMMAND_LISTS: *const c_void = ptr::null();
static mut PX_VIDEO_MEMORY: *const c_void = ptr::null();
static mut PX_RESERVATION: *const c_void = ptr::null();
static mut PX_HEAP_START: *const c_void = ptr::null();
static mut PX_OM_UAV: *const c_void = ptr::null();
static mut PX_CLEAR_UAV_UINT: *const c_void = ptr::null();
static mut PX_CLEAR_UAV_FLOAT: *const c_void = ptr::null();
static mut PX_OM_SET_RENDER_TARGETS: *const c_void = ptr::null();
static mut PX_CLEAR_DSV: *const c_void = ptr::null();
static mut PX_CLEAR_RTV: *const c_void = ptr::null();
static mut PX_BEGIN_RENDER_PASS: *const c_void = ptr::null();
static mut PX_CREATE_COMMITTED_RESOURCE: *const c_void = ptr::null();
static mut PX_CREATE_COMMITTED_RESOURCE1: *const c_void = ptr::null();
static mut PX_CREATE_COMMITTED_RESOURCE2: *const c_void = ptr::null();
static mut PX_CREATE_COMMITTED_RESOURCE3: *const c_void = ptr::null();
static mut PX_CREATE_PLACED_RESOURCE: *const c_void = ptr::null();
static mut PX_CREATE_PLACED_RESOURCE1: *const c_void = ptr::null();
static mut PX_CREATE_PLACED_RESOURCE2: *const c_void = ptr::null();
static mut PX_CREATE_RESERVED_RESOURCE: *const c_void = ptr::null();
static mut PX_CREATE_RESERVED_RESOURCE1: *const c_void = ptr::null();
static mut PX_CREATE_RESERVED_RESOURCE2: *const c_void = ptr::null();
static mut PX_GPU_VIRTUAL_ADDRESS: *const c_void = ptr::null();
static mut PX_UNMAP12: *const c_void = ptr::null();
static mut PX_HEAP_DESC: *const c_void = ptr::null();
static mut PX_GPU_HEAP_START: *const c_void = ptr::null();
static mut PX_CREATE_DESCRIPTOR_HEAP: *const c_void = ptr::null();
static mut PX_DESCRIPTOR_INCREMENT_SIZE: *const c_void = ptr::null();
static mut PX_CREATE_COMMAND_ALLOCATOR: *const c_void = ptr::null();
static mut PX_CREATE_COMMAND_LIST: *const c_void = ptr::null();
static mut PX_CREATE_COMMAND_LIST1: *const c_void = ptr::null();
static mut PX_LIST_CLOSE: *const c_void = ptr::null();
static mut PX_LIST_RESET: *const c_void = ptr::null();
static mut PX_ALLOCATOR_RESET: *const c_void = ptr::null();
static mut PX_CREATE_TEMPORAL_SCALER: *const c_void = ptr::null();
static mut PX_TEMPORAL_UPSCALE: *const c_void = ptr::null();

// ---- Special & Wrapped Method Implementations ----

unsafe extern "system" fn blob_pointer(this: *mut MnProxy) -> *mut c_void {
    unsafe { mn_proxy_blob_pointer(this).cast_mut() }
}

unsafe extern "system" fn blob_size(this: *mut MnProxy) -> usize {
    unsafe { mn_proxy_blob_size(this) as usize }
}

unsafe extern "system" fn map(
    this: *mut MnProxy,
    sub: u32,
    read_range: *const c_void,
    data: *mut *mut c_void,
) -> i32 {
    if sub == 0 && !this.is_null() && unsafe { mn_proxy_is_ours(this.cast()) } != 0 {
        let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
        let cached = o.mapped_buf_ptr.load(Ordering::Acquire);
        if cached != 0 {
            if !data.is_null() {
                unsafe { *data = cached as *mut c_void };
            }
            if mn_proxy_tracing() != 0 {
                let mut trace_args = [MN_D3D_ID_ID3D12Resource_Map, 2u32];
                unsafe { mn_proxy_call(MN_D3D_OP_TRACE, 0, trace_args.as_mut_ptr().cast()) };
            }
            return S_OK;
        }
    }
    let mut p: mn_d3d_p_ID3D12Resource_Map = unsafe { core::mem::zeroed() };
    let mut at = [0u64; 2];
    p.self_ = this as usize as u64;
    p.sub_resource = sub;
    p.read_range = read_range as usize as u64;
    p.data = if data.is_null() {
        0
    } else {
        at.as_mut_ptr() as usize as u64
    };
    let s = unsafe { mn_d3d_call(MN_D3D_ID_ID3D12Resource_Map, (&raw mut p).cast()) };
    let mut hr = if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    };
    if hr >= 0 && !data.is_null() && at[0] == 0 {
        hr = E_FAIL;
    }
    if !data.is_null() {
        unsafe { *data = if hr >= 0 { at[0] as usize as *mut c_void } else { ptr::null_mut() } };
    }
    if sub == 0
        && hr >= 0
        && !data.is_null()
        && at[0] != 0
        && !this.is_null()
        && unsafe { mn_proxy_is_ours(this.cast()) } != 0
    {
        let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
        o.mapped_buf_ptr.store(at[0] as usize, Ordering::Release);
    }
    hr
}

unsafe extern "system" fn unmap12(
    this: *mut MnProxy,
    sub: u32,
    written_range: *const c_void,
) {
    if this.is_null() || unsafe { mn_proxy_is_ours(this.cast()) } == 0 {
        let next: unsafe extern "system" fn(*mut MnProxy, u32, *const c_void) =
            unsafe { core::mem::transmute(*(&raw const PX_UNMAP12)) };
        unsafe { next(this, sub, written_range) };
        return;
    }
    fence(Ordering::Release);
    if mn_proxy_tracing() != 0 {
        let mut trace_args = [MN_D3D_ID_ID3D12Resource_Unmap, 2u32];
        unsafe { mn_proxy_call(MN_D3D_OP_TRACE, 0, trace_args.as_mut_ptr().cast()) };
    }
}

unsafe extern "system" fn set_name(this: *mut MnProxy, name: *const c_void) -> i32 {
    #[cfg(windows)]
    {
        unsafe { mn_proxy_set_name_w(this, name.cast::<u16>()) }
    }
    #[cfg(not(windows))]
    {
        let _ = mn_proxy_set_name_w;
        let w = name.cast::<u32>();
        let mut len = 0usize;
        if !w.is_null() {
            while unsafe { *w.add(len) } != 0 {
                len += 1;
            }
        }
        let size = if w.is_null() { 0 } else { (4 * (len + 1)) as u32 };
        // `ID3D12Object::SetPrivateData` = slot 4.
        let set_pd: unsafe extern "system" fn(
            *mut MnProxy,
            *const MnGuid,
            u32,
            *const c_void,
        ) -> i32 = unsafe { vslot(this.cast(), 4) };
        unsafe { set_pd(this, &raw const super::DEBUG_NAME_GUID, size, name) }
    }
}

unsafe extern "system" fn get_private_data(
    this: *mut MnProxy,
    guid: *const MnGuid,
    size: *mut u32,
    data: *mut c_void,
) -> i32 {
    unsafe { mn_proxy_get_private_data(this, guid.cast(), size, data) }
}

unsafe extern "system" fn set_private_data(
    this: *mut MnProxy,
    guid: *const MnGuid,
    size: u32,
    data: *const c_void,
) -> i32 {
    unsafe { mn_proxy_set_private_data(this, guid.cast(), size, data) }
}

unsafe extern "system" fn set_private_data_interface(
    this: *mut MnProxy,
    guid: *const MnGuid,
    unknown: *const c_void,
) -> i32 {
    unsafe { mn_proxy_set_private_data_interface(this, guid.cast(), unknown) }
}

// ---- Fences & Events ----

unsafe extern "system" fn create_fence(
    this: *mut MnProxy,
    initial: u64,
    flags: u32,
    riid: *const MnGuid,
    fence: *mut *mut c_void,
) -> i32 {
    let mut p: mn_d3d_p_ID3D12Device_CreateFence = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.initial_value = initial;
    p.flags = flags;
    p.riid = riid as usize as u64;
    p.fence = fence as usize as u64;
    let s = unsafe { mn_d3d_call(MN_D3D_ID_ID3D12Device_CreateFence, (&raw mut p).cast()) };
    let hr = if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    };
    if fence.is_null() {
        return hr;
    }
    let out = if hr >= 0 && p.fence != 0 {
        unsafe { super::registry::mn_proxy_out(p.fence, -1, riid.cast(), p.fence_ifaces.as_ptr()) }
    } else {
        ptr::null_mut()
    };
    unsafe { *fence = out };
    if !out.is_null() && p.aux[1] != 0 {
        unsafe { mn_proxy_set_mirror(out.cast::<MnProxy>(), p.aux[1] as usize as *mut u64) };
    }
    hr
}

unsafe extern "system" fn completed_value(this: *mut MnProxy) -> u64 {
    let mut v = 0u64;
    if unsafe { mn_proxy_mirror_load(this, &raw mut v) } != 0 {
        return v;
    }
    let mut p: mn_d3d_p_ID3D12Fence_GetCompletedValue = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    if unsafe { mn_d3d_call(MN_D3D_ID_ID3D12Fence_GetCompletedValue, (&raw mut p).cast()) } != 0
    {
        0
    } else {
        p.ret
    }
}

unsafe extern "system" fn create_shared_handle(
    _this: *mut MnProxy,
    object: *mut c_void,
    _sa: *const c_void,
    _access: u32,
    name: *const c_void,
    handle: *mut *mut c_void,
) -> i32 {
    unsafe { share_fence(object, name, handle) }
}

unsafe extern "system" fn open_shared_handle(
    _this: *mut MnProxy,
    handle: *mut c_void,
    riid: *const MnGuid,
    object: *mut *mut c_void,
) -> i32 {
    unsafe { open_shared_fence(handle, riid, object) }
}

unsafe extern "system" fn fence_signal(this: *mut MnProxy, value: u64) -> i32 {
    unsafe { mn_proxy_mirror_store(this, value) };
    let mut p: mn_d3d_p_ID3D12Fence_Signal = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.value = value;
    let s = unsafe { mn_d3d_call(MN_D3D_ID_ID3D12Fence_Signal, (&raw mut p).cast()) };
    if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    }
}

#[repr(C)]
struct OnCompletion {
    fence: *mut MnProxy,
    value: u64,
}

unsafe fn send_completion(ctx: *mut c_void, e: *mut c_void) -> i32 {
    let c = unsafe { &*ctx.cast::<OnCompletion>() };
    let mut p: mn_d3d_p_ID3D12Fence_SetEventOnCompletion = unsafe { core::mem::zeroed() };
    p.self_ = c.fence as usize as u64;
    p.value = c.value;
    p.event = e as usize as u64;
    let s = unsafe {
        mn_d3d_call(
            MN_D3D_ID_ID3D12Fence_SetEventOnCompletion,
            (&raw mut p).cast(),
        )
    };
    if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    }
}

unsafe extern "system" fn set_event(this: *mut MnProxy, value: u64, event: *mut c_void) -> i32 {
    let mut cur = 0u64;
    if unsafe { mn_proxy_mirror_load(this, &raw mut cur) } != 0 && cur >= value {
        if !event.is_null() {
            unsafe { SetEvent(event) };
        }
        return S_OK;
    }
    let mut c = OnCompletion { fence: this, value };
    unsafe { on_event(event, send_completion, (&raw mut c).cast()) }
}

#[repr(C)]
struct OnMultiple {
    device: *mut MnProxy,
    fences: *const *mut c_void,
    values: *const u64,
    count: u32,
    flags: u32,
}

unsafe fn send_multiple(ctx: *mut c_void, e: *mut c_void) -> i32 {
    let c = unsafe { &*ctx.cast::<OnMultiple>() };
    let mut p: mn_d3d_p_ID3D12Device1_SetEventOnMultipleFenceCompletion =
        unsafe { core::mem::zeroed() };
    p.self_ = c.device as usize as u64;
    p.fences = c.fences as usize as u64;
    p.values = c.values as usize as u64;
    p.fence_count = c.count;
    p.flags = c.flags;
    p.event = e as usize as u64;
    let s = unsafe {
        mn_d3d_call(
            MN_D3D_ID_ID3D12Device1_SetEventOnMultipleFenceCompletion,
            (&raw mut p).cast(),
        )
    };
    if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    }
}

unsafe extern "system" fn set_event_multiple(
    this: *mut MnProxy,
    fences: *const *mut c_void,
    values: *const u64,
    count: u32,
    flags: u32,
    event: *mut c_void,
) -> i32 {
    let mut c = OnMultiple {
        device: this,
        fences,
        values,
        count,
        flags,
    };
    unsafe { on_event(event, send_multiple, (&raw mut c).cast()) }
}

unsafe extern "system" fn create_fence11(
    this: *mut MnProxy,
    initial: u64,
    flags: u32,
    riid: *const MnGuid,
    fence: *mut *mut c_void,
) -> i32 {
    let mut p: mn_d3d_p_ID3D11Device5_CreateFence = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.initial_value = initial;
    p.flags = flags;
    p.iid = riid as usize as u64;
    p.fence = fence as usize as u64;
    let s = unsafe { mn_d3d_call(MN_D3D_ID_ID3D11Device5_CreateFence, (&raw mut p).cast()) };
    let hr = if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    };
    if fence.is_null() {
        return hr;
    }
    let out = if hr >= 0 && p.fence != 0 {
        unsafe { super::registry::mn_proxy_out(p.fence, -1, riid.cast(), p.fence_ifaces.as_ptr()) }
    } else {
        ptr::null_mut()
    };
    unsafe { *fence = out };
    if !out.is_null() && p.aux[1] != 0 {
        unsafe { mn_proxy_set_mirror(out.cast::<MnProxy>(), p.aux[1] as usize as *mut u64) };
    }
    hr
}

unsafe extern "system" fn completed_value11(this: *mut MnProxy) -> u64 {
    let mut v = 0u64;
    if unsafe { mn_proxy_mirror_load(this, &raw mut v) } != 0 {
        return v;
    }
    let mut p: mn_d3d_p_ID3D11Fence_GetCompletedValue = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    if unsafe { mn_d3d_call(MN_D3D_ID_ID3D11Fence_GetCompletedValue, (&raw mut p).cast()) } != 0
    {
        0
    } else {
        p.ret
    }
}

unsafe fn send_completion11(ctx: *mut c_void, e: *mut c_void) -> i32 {
    let c = unsafe { &*ctx.cast::<OnCompletion>() };
    let mut p: mn_d3d_p_ID3D11Fence_SetEventOnCompletion = unsafe { core::mem::zeroed() };
    p.self_ = c.fence as usize as u64;
    p.value = c.value;
    p.event = e as usize as u64;
    let s = unsafe {
        mn_d3d_call(
            MN_D3D_ID_ID3D11Fence_SetEventOnCompletion,
            (&raw mut p).cast(),
        )
    };
    if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    }
}

unsafe extern "system" fn set_event11(this: *mut MnProxy, value: u64, event: *mut c_void) -> i32 {
    let mut cur = 0u64;
    if unsafe { mn_proxy_mirror_load(this, &raw mut cur) } != 0 && cur >= value {
        if !event.is_null() {
            unsafe { SetEvent(event) };
        }
        return S_OK;
    }
    let mut c = OnCompletion { fence: this, value };
    unsafe { on_event(event, send_completion11, (&raw mut c).cast()) }
}

#[repr(C)]
struct OnFlush {
    context: *mut MnProxy,
    ctx_type: u32,
}

unsafe fn send_flush(ctx: *mut c_void, e: *mut c_void) -> i32 {
    let c = unsafe { &*ctx.cast::<OnFlush>() };
    let mut p: mn_d3d_p_ID3D11DeviceContext3_Flush1 = unsafe { core::mem::zeroed() };
    p.self_ = c.context as usize as u64;
    p.r#type = c.ctx_type;
    p.event = e as usize as u64;
    let s = unsafe {
        mn_d3d_record(
            c.context,
            MN_D3D_ID_ID3D11DeviceContext3_Flush1,
            (&raw mut p).cast(),
        )
    };
    if s != 0 {
        mn_d3d_hr(s)
    } else {
        S_OK
    }
}

unsafe extern "system" fn flush1(this: *mut MnProxy, ctx_type: u32, event: *mut c_void) {
    let mut c = OnFlush {
        context: this,
        ctx_type,
    };
    if !event.is_null() {
        unsafe {
            let _ = on_event(event, send_flush, (&raw mut c).cast());
        }
    } else {
        unsafe {
            let _ = send_flush((&raw mut c).cast(), ptr::null_mut());
        }
    }
}

// ---- SwapChain & DXGI Window / WSI / Pacing Hooks ----

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DxgiSwapChainDesc {
    buffer_desc: [u32; 7],
    sample_desc: [u32; 2],
    buffer_usage: u32,
    buffer_count: u32,
    output_window: *mut c_void,
    windowed: i32,
    swap_effect: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DxgiSwapChainDesc1 {
    width: u32,
    height: u32,
    format: u32,
    stereo: i32,
    sample_desc: [u32; 2],
    buffer_usage: u32,
    buffer_count: u32,
    scaling: u32,
    swap_effect: u32,
    alpha_mode: u32,
    flags: u32,
}

unsafe extern "system" fn create_swapchain(
    this: *mut MnProxy,
    device: *mut c_void,
    desc: *const DxgiSwapChainDesc,
    out: *mut *mut c_void,
) -> i32 {
    let dev = unsafe { mn_in(device) } as usize as *mut c_void;
    let hwnd = if desc.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*desc).output_window }
    };
    unsafe { push_window(hwnd, ptr::null_mut(), false) };
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        *const DxgiSwapChainDesc,
        *mut *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_CREATE_SWAPCHAIN)) };
    let hr = unsafe { next(this, dev, desc, out) };
    if hr >= 0 {
        unsafe { bind_window(out, hwnd) };
    }
    if hr >= 0 && !out.is_null() && !unsafe { *out }.is_null() {
        let so = unsafe { (*out).cast::<MnProxy>() };
        let (buf_cnt, flags) = if desc.is_null() {
            (0, 0)
        } else {
            unsafe { ((*desc).buffer_count, (*desc).flags) }
        };
        unsafe {
            mn_proxy_set_buffer_count(so, buf_cnt);
            mn_proxy_set_pace(so, start_pacing(dev, so.cast(), flags).cast());
            replay(so);
        }
    }
    hr
}

unsafe extern "system" fn create_for_hwnd(
    this: *mut MnProxy,
    device: *mut c_void,
    hwnd: *mut c_void,
    desc: *const DxgiSwapChainDesc1,
    fullscreen: *const c_void,
    restrict_to: *mut c_void,
    out: *mut *mut c_void,
) -> i32 {
    let dev = unsafe { mn_in(device) } as usize as *mut c_void;
    unsafe { push_window(hwnd, ptr::null_mut(), false) };
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        *mut c_void,
        *const DxgiSwapChainDesc1,
        *const c_void,
        *mut c_void,
        *mut *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_CREATE_FOR_HWND)) };
    let hr = unsafe { next(this, dev, hwnd, desc, fullscreen, restrict_to, out) };
    if hr >= 0 {
        unsafe { bind_window(out, hwnd) };
    }
    if hr >= 0 && !out.is_null() && !unsafe { *out }.is_null() {
        let so = unsafe { (*out).cast::<MnProxy>() };
        let (buf_cnt, flags) = if desc.is_null() {
            (0, 0)
        } else {
            unsafe { ((*desc).buffer_count, (*desc).flags) }
        };
        unsafe {
            mn_proxy_set_buffer_count(so, buf_cnt);
            mn_proxy_set_pace(so, start_pacing(dev, so.cast(), flags).cast());
            replay(so);
        }
    }
    hr
}

unsafe extern "system" fn resize(
    this: *mut MnProxy,
    count: u32,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
) -> i32 {
    unsafe {
        drain(mn_proxy_get_pace(this).cast::<MnPacing>());
        super::cache::mn_proxy_clear_swapchain_buffers(this);
        push_window(mn_proxy_window_of(this), this, false);
    }
    let next: unsafe extern "system" fn(*mut MnProxy, u32, u32, u32, u32, u32) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_RESIZE)) };
    let hr = unsafe { next(this, count, width, height, format, flags) };
    if hr >= 0 {
        unsafe { mn_proxy_resized(this, count) };
    }
    hr
}

unsafe extern "system" fn resize1(
    this: *mut MnProxy,
    count: u32,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
    node_mask: *const u32,
    queues: *const *mut c_void,
) -> i32 {
    unsafe {
        drain(mn_proxy_get_pace(this).cast::<MnPacing>());
        super::cache::mn_proxy_clear_swapchain_buffers(this);
        push_window(mn_proxy_window_of(this), this, false);
    }
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        u32,
        u32,
        u32,
        u32,
        *const u32,
        *const *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_RESIZE1)) };
    let hr = unsafe { next(this, count, width, height, format, flags, node_mask, queues) };
    if hr >= 0 {
        unsafe { mn_proxy_resized(this, count) };
    }
    hr
}

unsafe extern "system" fn resize_target(this: *mut MnProxy, mode: *const c_void) -> i32 {
    unsafe {
        super::cache::mn_proxy_invalidate_fullscreen(this);
        push_displays();
        push_window(mn_proxy_window_of(this), this, false);
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *const c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_RESIZE_TARGET)) };
    let hr = unsafe { next(this, mode) };
    unsafe {
        super::cache::mn_proxy_invalidate_fullscreen(this);
        replay(this);
    }
    hr
}

unsafe extern "system" fn fullscreen(
    this: *mut MnProxy,
    on: i32,
    target: *mut c_void,
) -> i32 {
    unsafe {
        super::cache::mn_proxy_invalidate_fullscreen(this);
        push_displays();
        push_window(mn_proxy_window_of(this), this, false);
    }
    let next: unsafe extern "system" fn(*mut MnProxy, i32, *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_FULLSCREEN)) };
    let hr = unsafe { next(this, on, target) };
    unsafe {
        super::cache::mn_proxy_invalidate_fullscreen(this);
        replay(this);
    }
    hr
}

/// Wrapped `D3D11CreateDeviceAndSwapChain` DLL export.
///
/// # Safety
/// Must match DXGI/D3D11 `D3D11CreateDeviceAndSwapChain` C ABI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDeviceAndSwapChain(
    adapter: *mut c_void,
    driver_type: u32,
    swrast: *mut c_void,
    flags: u32,
    feature_levels: *const u32,
    levels: u32,
    sdk_version: u32,
    swapchain_desc: *const c_void,
    swapchain: *mut *mut c_void,
    device: *mut *mut c_void,
    obtained_feature_level: *mut u32,
    immediate_context: *mut *mut c_void,
) -> i32 {
    let desc = swapchain_desc.cast::<DxgiSwapChainDesc>();
    let hwnd = if desc.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*desc).output_window }
    };
    if !swapchain.is_null() {
        unsafe { push_window(hwnd, ptr::null_mut(), false) };
    }
    let hr = unsafe {
        mn_px_D3D11CreateDeviceAndSwapChain(
            adapter,
            driver_type,
            swrast,
            flags,
            feature_levels.cast_mut().cast(),
            levels,
            sdk_version,
            swapchain_desc.cast_mut().cast(),
            swapchain.cast(),
            device.cast(),
            obtained_feature_level.cast(),
            immediate_context.cast(),
        )
    };
    if hr >= 0 && !swapchain.is_null() {
        unsafe { bind_window(swapchain, hwnd) };
    }
    if hr >= 0 && !swapchain.is_null() && !unsafe { *swapchain }.is_null() {
        let so = unsafe { (*swapchain).cast::<MnProxy>() };
        let (buf_cnt, sc_flags) = if desc.is_null() {
            (0, 0)
        } else {
            unsafe { ((*desc).buffer_count, (*desc).flags) }
        };
        unsafe {
            mn_proxy_set_buffer_count(so, buf_cnt);
            if !device.is_null() && !(*device).is_null() {
                mn_proxy_set_pace(so, start_pacing(*device, so.cast(), sc_flags).cast());
            }
            replay(so);
        }
    }
    hr
}

unsafe extern "system" fn mt_enter(_this: *mut MnProxy) {
    init_proxy_core();
    mn_proxy_mt_enter();
}

unsafe extern "system" fn mt_leave(_this: *mut MnProxy) {
    init_proxy_core();
    mn_proxy_mt_leave();
}

unsafe extern "system" fn hook_latency_object(this: *mut MnProxy) -> *mut c_void {
    let p = unsafe { mn_proxy_get_pace(this).cast::<MnPacing>() };
    unsafe { latency_object(p) }
}

unsafe extern "system" fn set_latency(this: *mut MnProxy, latency: u32) -> i32 {
    let next: unsafe extern "system" fn(*mut MnProxy, u32) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_SET_LATENCY)) };
    let hr = unsafe { next(this, latency) };
    if hr >= 0 {
        let p = unsafe { mn_proxy_get_pace(this).cast::<MnPacing>() };
        unsafe { update_waitable_latency(p, latency) };
    }
    hr
}

unsafe extern "system" fn device_latency(this: *mut MnProxy, latency: u32) -> i32 {
    let next: unsafe extern "system" fn(*mut MnProxy, u32) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_DEVICE_LATENCY)) };
    let hr = unsafe { next(this, latency) };
    if hr >= 0 {
        unsafe { mn_proxy_set_latency(this, latency) };
    }
    hr
}

// ---- SwapChain Extra Answers ----

unsafe extern "system" fn restrict_to_output(_this: *mut MnProxy, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *out = ptr::null_mut() };
    S_OK
}

unsafe extern "system" fn set_background(this: *mut MnProxy, color: *const f32) -> i32 {
    unsafe { mn_proxy_set_background(this, color.cast()) }
}

unsafe extern "system" fn get_background(this: *mut MnProxy, color: *mut f32) -> i32 {
    unsafe { mn_proxy_get_background(this, color.cast()) }
}

unsafe extern "system" fn set_rotation(_this: *mut MnProxy, rotation: u32) -> i32 {
    // `DXGI_MODE_ROTATION_IDENTITY` = 1.
    if rotation == 1 {
        S_OK
    } else {
        DXGI_ERROR_INVALID_CALL
    }
}

unsafe extern "system" fn get_rotation(_this: *mut MnProxy, rotation: *mut u32) -> i32 {
    if rotation.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *rotation = 1 };
    S_OK
}

unsafe extern "system" fn set_source_size(this: *mut MnProxy, width: u32, height: u32) -> i32 {
    let mut d = DxgiSwapChainDesc1::default();
    // `IDXGISwapChain1::GetDesc1` = slot 18.
    let get_d1: unsafe extern "system" fn(*mut MnProxy, *mut DxgiSwapChainDesc1) -> i32 =
        unsafe { vslot(this.cast(), 18) };
    if unsafe { get_d1(this, &raw mut d) } < 0 {
        return E_FAIL;
    }
    unsafe { mn_proxy_set_source_size(this, width, height, d.width, d.height) }
}

unsafe extern "system" fn get_source_size(
    this: *mut MnProxy,
    width: *mut u32,
    height: *mut u32,
) -> i32 {
    let hr = unsafe { mn_proxy_get_source_size(this, width, height) };
    if hr < 0 {
        return hr;
    }
    let mut d = DxgiSwapChainDesc1::default();
    if unsafe { *width == 0 } {
        let get_d1: unsafe extern "system" fn(*mut MnProxy, *mut DxgiSwapChainDesc1) -> i32 =
            unsafe { vslot(this.cast(), 18) };
        if unsafe { get_d1(this, &raw mut d) } >= 0 {
            unsafe {
                *width = d.width;
                *height = d.height;
            }
        }
    }
    S_OK
}

#[inline]
unsafe fn is_d3d12_swapchain(this: *mut MnProxy) -> bool {
    let p = unsafe { mn_proxy_get_pace(this).cast::<MnPacing>() };
    !p.is_null() && !unsafe { (*p).queue.0.is_null() }
}

unsafe fn ensure_buffer_count(this: *mut MnProxy) -> u32 {
    let count = unsafe { mn_proxy_get_buffer_count(this) };
    if count != 0 {
        return count;
    }
    let mut d = DxgiSwapChainDesc::default();
    // `IDXGISwapChain::GetDesc` = slot 12.
    let get_d: unsafe extern "system" fn(*mut MnProxy, *mut DxgiSwapChainDesc) -> i32 =
        unsafe { vslot(this.cast(), 12) };
    if unsafe { get_d(this, &raw mut d) } >= 0 && d.buffer_count != 0 {
        unsafe {
            mn_proxy_set_buffer_count(this, d.buffer_count);
            return mn_proxy_get_buffer_count(this);
        }
    }
    0
}

unsafe extern "system" fn get_buffer(
    this: *mut MnProxy,
    index: u32,
    riid: *const MnGuid,
    out: *mut *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        *const MnGuid,
        *mut *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_GET_BUFFER)) };
    if out.is_null() {
        if unsafe { is_d3d12_swapchain(this) } {
            let n = unsafe { ensure_buffer_count(this) };
            if n == 0 || index >= n {
                return unsafe { next(this, index, riid, out) };
            }
            return E_POINTER;
        }
        return if index == 0 {
            E_POINTER
        } else {
            unsafe { next(this, index, riid, out) }
        };
    }
    unsafe { *out = ptr::null_mut() };
    let cached = unsafe { mn_proxy_take_cached_buffer(this, index) };
    if !cached.is_null() {
        let hr = unsafe { mn_px_QueryInterface(cached.cast::<MnProxy>(), riid.cast(), out) };
        unsafe { cb_com_release(cached) };
        return hr;
    }
    let hr = unsafe { next(this, index, riid, out) };
    if hr >= 0 && !unsafe { *out }.is_null() {
        unsafe { mn_proxy_store_cached_buffer(this, index, *out) };
    }
    hr
}

unsafe extern "system" fn current_back_buffer_index(this: *mut MnProxy) -> u32 {
    let d3d12 = u8::from(unsafe { is_d3d12_swapchain(this) });
    if d3d12 == 0 {
        return 0;
    }
    unsafe { ensure_buffer_count(this) };
    let mut idx = 0u32;
    if unsafe { super::cache::mn_proxy_current_back_buffer_index(this, d3d12, &raw mut idx) } != 0
    {
        return idx;
    }
    let next: unsafe extern "system" fn(*mut MnProxy) -> u32 =
        unsafe { core::mem::transmute(*(&raw const PX_CURRENT_BACK_BUFFER_INDEX)) };
    unsafe { next(this) }
}

unsafe extern "system" fn last_present_count(this: *mut MnProxy, count: *mut u32) -> i32 {
    unsafe { super::cache::mn_proxy_last_present_count(this, count) }
}

unsafe extern "system" fn get_fullscreen_state(
    this: *mut MnProxy,
    fs_out: *mut i32,
    target: *mut *mut c_void,
) -> i32 {
    if unsafe { mn_proxy_get_cached_fullscreen(this) } != 0 {
        if !fs_out.is_null() {
            unsafe { *fs_out = 0 };
        }
        if !target.is_null() {
            unsafe { *target = ptr::null_mut() };
        }
        return S_OK;
    }
    let mut fs = 0i32;
    let mut out = ptr::null_mut();
    let next: unsafe extern "system" fn(*mut MnProxy, *mut i32, *mut *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_GET_FULLSCREEN)) };
    let hr = unsafe {
        next(
            this,
            &raw mut fs,
            if target.is_null() {
                ptr::null_mut()
            } else {
                &raw mut out
            },
        )
    };
    if hr >= 0 {
        if !fs_out.is_null() {
            unsafe { *fs_out = fs };
        }
        if !target.is_null() {
            unsafe { *target = out };
        }
        unsafe { mn_proxy_update_fullscreen_cache(this, u8::from(fs != 0)) };
    }
    hr
}

#[inline]
unsafe fn finish_present(
    this: *mut MnProxy,
    pace: *mut MnPacing,
    d3d12: bool,
    minimised: bool,
    flags: u32,
    t0: u64,
    had_unshown: u8,
    t_host: u64,
    hr: i32,
) {
    // G8: same gate the caller used for `t_host`; read the clock at most once and reuse it
    // for the latency record and the tracing phase instead of re-reading per step.
    let track_latency = d3d12 && !minimised && (flags & DXGI_PRESENT_TEST) == 0;
    let now_after = if track_latency || t0 != 0 {
        mn_proxy_now_us()
    } else {
        0
    };
    let host_us = if track_latency {
        now_after.saturating_sub(t_host)
    } else {
        0
    };
    let waitable_paced = if !pace.is_null() {
        let p = unsafe { &*pace };
        u8::from(
            !p.waitable.0.is_null()
                && p.waitable_used.load(core::sync::atomic::Ordering::Acquire),
        )
    } else {
        0
    };
    if track_latency {
        record_present_latency_at(
            host_us,
            now_after,
            had_unshown,
            u8::from(d3d12),
            waitable_paced,
            u8::from(minimised),
            flags,
        );
    }
    let mut t = if t0 != 0 {
        spend(3, t0);
        now_after
    } else {
        0
    };
    unsafe {
        mn_proxy_swapchain_presented(this, hr, flags, u8::from(d3d12));
        pace_after(pace, hr, flags);
    }
    if t != 0 {
        spend(4, t);
        timed_present();
    }
    if minimised && (flags & DXGI_PRESENT_TEST) == 0 {
        unsafe { Sleep(16) };
    }
    let _ = &mut t;
}

unsafe fn had_unshown_drawables(pace: *mut MnPacing) -> u8 {
    if pace.is_null() {
        return 0;
    }
    let d = unsafe { (*pace).drawables };
    if d.is_null() {
        return 0;
    }
    let pair = unsafe { &*d };
    u8::from(
        pair[0].load(core::sync::atomic::Ordering::Acquire)
            > pair[1].load(core::sync::atomic::Ordering::Acquire),
    )
}

unsafe extern "system" fn present(this: *mut MnProxy, sync: u32, flags: u32) -> i32 {
    let mut t = if mn_proxy_tracing() != 0 {
        mn_proxy_now_us()
    } else {
        0
    };
    let minimised = unsafe { push_window(mn_proxy_window_of(this), this, true) };
    if t != 0 {
        spend(0, t);
    }
    let pace = unsafe { mn_proxy_get_pace(this).cast::<MnPacing>() };
    let d3d12 = !pace.is_null() && !unsafe { (*pace).queue.0.is_null() };
    unsafe { pace_before(pace, flags, d3d12) };
    if t != 0 {
        t = mn_proxy_now_us();
    }
    let had_unshown = unsafe { had_unshown_drawables(pace) };
    // G8: only active D3D12 presents feed latency tracking; skip the clock read otherwise
    // (`record_present_latency*` would early-return for those anyway).
    let track_latency = d3d12 && !minimised && (flags & DXGI_PRESENT_TEST) == 0;
    let t_host = if track_latency { mn_proxy_now_us() } else { 0 };
    let next: unsafe extern "system" fn(*mut MnProxy, u32, u32) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_PRESENT)) };
    let hr = unsafe { next(this, sync, flags) };
    unsafe { finish_present(this, pace, d3d12, minimised, flags, t, had_unshown, t_host, hr) };
    hr
}

unsafe extern "system" fn present1(
    this: *mut MnProxy,
    sync: u32,
    flags: u32,
    params: *const c_void,
) -> i32 {
    let mut t = if mn_proxy_tracing() != 0 {
        mn_proxy_now_us()
    } else {
        0
    };
    let minimised = unsafe { push_window(mn_proxy_window_of(this), this, true) };
    if t != 0 {
        spend(0, t);
    }
    let pace = unsafe { mn_proxy_get_pace(this).cast::<MnPacing>() };
    let d3d12 = !pace.is_null() && !unsafe { (*pace).queue.0.is_null() };
    unsafe { pace_before(pace, flags, d3d12) };
    if t != 0 {
        t = mn_proxy_now_us();
    }
    let had_unshown = unsafe { had_unshown_drawables(pace) };
    // G8: only active D3D12 presents feed latency tracking; skip the clock read otherwise
    // (`record_present_latency*` would early-return for those anyway).
    let track_latency = d3d12 && !minimised && (flags & DXGI_PRESENT_TEST) == 0;
    let t_host = if track_latency { mn_proxy_now_us() } else { 0 };
    let next: unsafe extern "system" fn(*mut MnProxy, u32, u32, *const c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_PRESENT1)) };
    let hr = unsafe { next(this, sync, flags, params) };
    unsafe { finish_present(this, pace, d3d12, minimised, flags, t, had_unshown, t_host, hr) };
    hr
}

unsafe extern "system" fn containing_output(this: *mut MnProxy, out: *mut *mut c_void) -> i32 {
    push_displays();
    unsafe { push_window(mn_proxy_window_of(this), this, false) };
    let next: unsafe extern "system" fn(*mut MnProxy, *mut *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_CONTAINING_OUTPUT)) };
    unsafe { next(this, out) }
}

unsafe extern "system" fn enum_outputs(
    this: *mut MnProxy,
    index: u32,
    out: *mut *mut c_void,
) -> i32 {
    push_displays();
    let next: unsafe extern "system" fn(*mut MnProxy, u32, *mut *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_ENUM_OUTPUTS)) };
    unsafe { next(this, index, out) }
}

// ---- Pipeline State Streams & CheckFeatureSupport ----

unsafe extern "system" fn create_pipeline_state(
    this: *mut MnProxy,
    desc: *const c_void,
    riid: *const MnGuid,
    pipeline: *mut *mut c_void,
) -> i32 {
    if !pipeline.is_null() {
        unsafe { *pipeline = ptr::null_mut() };
    }
    let mut g = [0u64; GPSO_DESC_BYTES.div_ceil(8)];
    let mut c = [0u64; CPSO_DESC_BYTES.div_ceil(8)];
    let mut compute = 0u8;
    let hr = unsafe {
        mn_proxy_read_stream(
            desc.cast(),
            g.as_mut_ptr().cast(),
            c.as_mut_ptr().cast(),
            &raw mut compute,
        )
    };
    if hr < 0 {
        return hr;
    }
    if compute != 0 {
        // `ID3D12Device::CreateComputePipelineState` = slot 11.
        let f: unsafe extern "system" fn(
            *mut MnProxy,
            *const c_void,
            *const MnGuid,
            *mut *mut c_void,
        ) -> i32 = unsafe { vslot(this.cast(), 11) };
        unsafe { f(this, c.as_ptr().cast(), riid, pipeline) }
    } else {
        // `ID3D12Device::CreateGraphicsPipelineState` = slot 10.
        let f: unsafe extern "system" fn(
            *mut MnProxy,
            *const c_void,
            *const MnGuid,
            *mut *mut c_void,
        ) -> i32 = unsafe { vslot(this.cast(), 10) };
        unsafe { f(this, g.as_ptr().cast(), riid, pipeline) }
    }
}

unsafe extern "system" fn load_pipeline(
    this: *mut MnProxy,
    name: *const c_void,
    desc: *const c_void,
    riid: *const MnGuid,
    pipeline: *mut *mut c_void,
) -> i32 {
    if !pipeline.is_null() {
        unsafe { *pipeline = ptr::null_mut() };
    }
    let mut g = [0u64; GPSO_DESC_BYTES.div_ceil(8)];
    let mut c = [0u64; CPSO_DESC_BYTES.div_ceil(8)];
    let mut compute = 0u8;
    let hr = unsafe {
        mn_proxy_read_stream(
            desc.cast(),
            g.as_mut_ptr().cast(),
            c.as_mut_ptr().cast(),
            &raw mut compute,
        )
    };
    if hr < 0 {
        return hr;
    }
    if compute != 0 {
        // `ID3D12PipelineLibrary::LoadComputePipeline` = slot 10.
        let f: unsafe extern "system" fn(
            *mut MnProxy,
            *const c_void,
            *const c_void,
            *const MnGuid,
            *mut *mut c_void,
        ) -> i32 = unsafe { vslot(this.cast(), 10) };
        unsafe { f(this, name, c.as_ptr().cast(), riid, pipeline) }
    } else {
        // `ID3D12PipelineLibrary::LoadGraphicsPipeline` = slot 9.
        let f: unsafe extern "system" fn(
            *mut MnProxy,
            *const c_void,
            *const c_void,
            *const MnGuid,
            *mut *mut c_void,
        ) -> i32 = unsafe { vslot(this.cast(), 9) };
        unsafe { f(this, name, g.as_ptr().cast(), riid, pipeline) }
    }
}

unsafe extern "system" fn check_feature(
    this: *mut MnProxy,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> i32 {
    unsafe {
        mn_proxy_check_feature(
            this,
            MN_D3D_ID_ID3D12Device_CheckFeatureSupport,
            feature,
            data,
            size,
        )
    }
}

// ---- D3D11 / D3D10 Resource Creation, Updates, Maps ----

const D3D11_MAP_READ: u32 = 1;
const D3D11_MAP_READ_WRITE: u32 = 3;
const D3D11_MAP_FLAG_DO_NOT_WAIT: u32 = 0x10_0000;
const D3D10_MAP_FLAG_DO_NOT_WAIT: u32 = 0x10_0000;
const D3D11_RESOURCE_MISC_SHARED_MASK: u32 = 0x0002 | 0x0100 | 0x0800; // SHARED | KEYEDMUTEX | NTHANDLE
const D3D10_RESOURCE_MISC_SHARED_MASK: u32 = 0x0002 | 0x0010; // D3D10 SHARED (0x2) | SHARED_KEYEDMUTEX (0x10)
const D3D11_KEEP_RTV_DSV: u32 = 0xFFFF_FFFF;
const D3D11_KEEP_UAVS: u32 = 0xFFFF_FFFF;
const K_MAP_TRIES: usize = 64;

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11BufferDesc {
    byte_width: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
    structure_byte_stride: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d10BufferDesc {
    byte_width: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture1dDesc {
    width: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_desc: [u32; 2],
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture2dDesc1 {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_desc: [u32; 2],
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
    texture_layout: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture3dDesc {
    width: u32,
    height: u32,
    depth: u32,
    mip_levels: u32,
    format: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Texture3dDesc1 {
    width: u32,
    height: u32,
    depth: u32,
    mip_levels: u32,
    format: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
    texture_layout: u32,
}

#[inline]
fn described_buf11(d: &D3d11BufferDesc) -> MnRes {
    res_of(1, 0, d.byte_width, 1, 1, 1, 1)
}
#[inline]
fn described_buf10(d: &D3d10BufferDesc) -> MnRes {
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

unsafe fn describe<Desc: Copy>(
    res: *mut c_void,
    iid: &[u8; 16],
    slot: usize,
    to_res: fn(&Desc) -> MnRes,
    out: &mut MnRes,
) -> bool {
    let mut obj = ptr::null_mut();
    let qi: unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32 =
        unsafe { vslot(res, 0) };
    if unsafe { qi(res, iid.as_ptr(), &raw mut obj) } < 0 || obj.is_null() {
        return false;
    }
    let get_desc: unsafe extern "system" fn(*mut c_void, *mut Desc) = unsafe { vslot(obj, slot) };
    let mut d = core::mem::MaybeUninit::<Desc>::zeroed();
    unsafe {
        get_desc(obj, d.as_mut_ptr());
        cb_com_release(obj);
    }
    *out = to_res(unsafe { &d.assume_init() });
    true
}

unsafe fn resource_of(resource: *mut c_void) -> MnRes {
    let mut r = MnRes::default();
    if unsafe { mn_proxy_get_res(resource.cast::<MnProxy>(), &raw mut r) } != 0 {
        return r;
    }
    let mut r11 = ptr::null_mut();
    let mut r10 = ptr::null_mut();
    let qi: unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32 =
        unsafe { vslot(resource, 0) };
    if unsafe { qi(resource, IID_ID3D11_RESOURCE.as_ptr(), &raw mut r11) } >= 0 && !r11.is_null() {
        let _ = unsafe {
            describe(r11, &IID_ID3D11_BUFFER, 10, described_buf11, &mut r)
                || describe(r11, &IID_ID3D11_TEXTURE1D, 10, described_tex1d, &mut r)
                || describe(r11, &IID_ID3D11_TEXTURE2D, 10, described_tex2d, &mut r)
                || describe(r11, &IID_ID3D11_TEXTURE3D, 10, described_tex3d, &mut r)
        };
        unsafe { cb_com_release(r11) };
    } else if unsafe { qi(resource, IID_ID3D10_RESOURCE.as_ptr(), &raw mut r10) } >= 0
        && !r10.is_null()
    {
        let _ = unsafe {
            describe(r10, &IID_ID3D10_BUFFER, 12, described_buf10, &mut r)
                || describe(r10, &IID_ID3D10_TEXTURE1D, 12, described_tex1d, &mut r)
                || describe(r10, &IID_ID3D10_TEXTURE2D, 12, described_tex2d, &mut r)
                || describe(r10, &IID_ID3D10_TEXTURE3D, 12, described_tex3d, &mut r)
        };
        unsafe { cb_com_release(r10) };
    }
    unsafe { mn_proxy_set_res(resource.cast::<MnProxy>(), &raw const r, 0) };
    r
}

#[inline]
fn would_wait(map_type: u32, flags: u32) -> bool {
    (flags & D3D11_MAP_FLAG_DO_NOT_WAIT) == 0
        && map_type >= D3D11_MAP_READ
        && map_type <= D3D11_MAP_READ_WRITE
}

unsafe fn wait_idle(context: *mut MnProxy) {
    let mut fence = ptr::null_mut();
    let mut v = 0u64;
    if unsafe { mn_proxy_take_idle_fence(context, &raw mut fence, &raw mut v) } == 0 {
        unsafe { Sleep(1) };
        return;
    }
    if fence.is_null() {
        let mut dev = ptr::null_mut();
        let mut d5 = ptr::null_mut();
        // `ID3D11DeviceContext::GetDevice` = slot 3.
        let get_dev: unsafe extern "system" fn(*mut MnProxy, *mut *mut c_void) =
            unsafe { vslot(context.cast(), 3) };
        unsafe { get_dev(context, &raw mut dev) };
        if !dev.is_null()
            && unsafe { com_query(dev, &raw const IID_ID3D11_DEVICE5, &raw mut d5) } >= 0
            && !d5.is_null()
        {
            // `ID3D11Device5::CreateFence` = slot 68.
            let create_f: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u32,
                *const MnGuid,
                *mut *mut c_void,
            ) -> i32 = unsafe { vslot(d5, 68) };
            unsafe {
                create_f(d5, 0, 0, &raw const IID_ID3D11_FENCE, &raw mut fence);
                cb_com_release(d5);
            }
        }
        if !dev.is_null() {
            unsafe { cb_com_release(dev) };
        }
        if fence.is_null() {
            unsafe { Sleep(1) };
            return;
        }
        let winner = unsafe { mn_proxy_install_idle_fence(context, fence) };
        if winner != fence {
            unsafe { cb_com_release(fence) };
            fence = winner;
        }
    }
    let ctx4 =
        unsafe { mn_proxy_proxy_for_iface_name(context, c"ID3D11DeviceContext4".as_ptr()) };
    if ctx4.is_null() {
        unsafe { Sleep(1) };
        return;
    }
    // `ID3D11DeviceContext4::Signal` = slot 147.
    let sig: unsafe extern "system" fn(*mut MnProxy, *mut c_void, u64) -> i32 =
        unsafe { vslot(ctx4.cast(), 147) };
    unsafe {
        sig(ctx4, fence, v);
        wait_fence(fence, v, ptr::null_mut());
    }
}

unsafe fn context_of(resource10: *mut c_void) -> *mut c_void {
    let mut child = ptr::null_mut();
    let mut d10 = ptr::null_mut();
    let mut d11 = ptr::null_mut();
    let mut ctx = ptr::null_mut();
    if unsafe { com_query(resource10, &raw const IID_ID3D10_DEVICE_CHILD, &raw mut child) } >= 0
        && !child.is_null()
    {
        // `ID3D10DeviceChild::GetDevice` = slot 3.
        let get_dev: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) =
            unsafe { vslot(child, 3) };
        unsafe {
            get_dev(child, &raw mut d10);
            cb_com_release(child);
        }
    }
    if !d10.is_null()
        && unsafe { com_query(d10, &raw const IID_ID3D11_DEVICE, &raw mut d11) } >= 0
        && !d11.is_null()
    {
        // `ID3D11Device::GetImmediateContext` = slot 40.
        let get_imm: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) =
            unsafe { vslot(d11, 40) };
        unsafe { get_imm(d11, &raw mut ctx) };
    }
    unsafe {
        cb_com_release(d11);
        cb_com_release(d10);
    }
    ctx
}

macro_rules! mn_create {
    (
        $fn_name:ident,
        $call_id:ident,
        $params_ty:ident,
        $desc_ty:ty,
        $to_res:expr,
        $shared_mask:expr,
        $iface_iid:expr,
        $desc_field:ident,
        $init_field:ident,
        $out_field:ident,
        $ifaces_field:ident
    ) => {
        unsafe extern "system" fn $fn_name(
            this: *mut MnProxy,
            desc: *const $desc_ty,
            init: *const c_void,
            out: *mut *mut c_void,
        ) -> i32 {
            let r = if !desc.is_null() {
                $to_res(unsafe { &*desc })
            } else {
                MnRes::default()
            };
            if !desc.is_null() && !init.is_null() && !described_ok(&r) {
                if !out.is_null() {
                    unsafe { *out = ptr::null_mut() };
                }
                return E_INVALIDARG;
            }
            let mut flat_ptr = ptr::null_mut();
            let mut flat_len = 0usize;
            if !desc.is_null()
                && !init.is_null()
                && unsafe {
                    mn_proxy_pack_subresources(
                        &raw const r,
                        init.cast(),
                        &raw mut flat_ptr,
                        &raw mut flat_len,
                    )
                } == 0
            {
                if !out.is_null() {
                    unsafe { *out = ptr::null_mut() };
                }
                return E_OUTOFMEMORY;
            }
            let mut unshared: $desc_ty = if desc.is_null() {
                unsafe { core::mem::zeroed() }
            } else {
                let mut d = unsafe { *desc };
                d.misc_flags &= !$shared_mask;
                d
            };
            let mut p: $params_ty = unsafe { core::mem::zeroed() };
            p.self_ = this as usize as u64;
            p.$desc_field = if desc.is_null() {
                0
            } else {
                (&raw mut unshared) as usize as u64
            };
            p.$out_field = out as usize as u64;
            p.$init_field = flat_ptr as usize as u64;
            p.aux[0] = flat_len as u64;
            let s = unsafe { mn_d3d_call($call_id, (&raw mut p).cast()) };
            if !flat_ptr.is_null() {
                unsafe { mn_proxy_free_bytes(flat_ptr, flat_len) };
            }
            let hr = if s != 0 {
                mn_d3d_hr(s)
            } else {
                p.ret as u32 as i32
            };
            if !out.is_null() {
                let px = if hr >= 0 && p.$out_field != 0 {
                    unsafe {
                        super::registry::mn_proxy_out(
                            p.$out_field,
                            iface_of_iid_bytes(&$iface_iid),
                            ptr::null(),
                            p.$ifaces_field.as_ptr(),
                        )
                    }
                } else {
                    ptr::null_mut()
                };
                unsafe { *out = px };
                if !px.is_null() {
                    unsafe { mn_proxy_set_res(px.cast::<MnProxy>(), &raw const r, p.aux[1]) };
                }
            }
            hr
        }
    };
}

mn_create!(
    create_buffer11,
    MN_D3D_ID_ID3D11Device_CreateBuffer,
    mn_d3d_p_ID3D11Device_CreateBuffer,
    D3d11BufferDesc,
    described_buf11,
    D3D11_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D11_BUFFER,
    pDesc,
    pInitialData,
    ppBuffer,
    ppBuffer_ifaces
);
mn_create!(
    create_tex1d11,
    MN_D3D_ID_ID3D11Device_CreateTexture1D,
    mn_d3d_p_ID3D11Device_CreateTexture1D,
    D3d11Texture1dDesc,
    described_tex1d,
    D3D11_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D11_TEXTURE1D,
    pDesc,
    pInitialData,
    ppTexture1D,
    ppTexture1D_ifaces
);
mn_create!(
    create_tex2d11,
    MN_D3D_ID_ID3D11Device_CreateTexture2D,
    mn_d3d_p_ID3D11Device_CreateTexture2D,
    D3d11Texture2dDesc,
    described_tex2d,
    D3D11_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D11_TEXTURE2D,
    pDesc,
    pInitialData,
    ppTexture2D,
    ppTexture2D_ifaces
);
mn_create!(
    create_tex3d11,
    MN_D3D_ID_ID3D11Device_CreateTexture3D,
    mn_d3d_p_ID3D11Device_CreateTexture3D,
    D3d11Texture3dDesc,
    described_tex3d,
    D3D11_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D11_TEXTURE3D,
    pDesc,
    pInitialData,
    ppTexture3D,
    ppTexture3D_ifaces
);
mn_create!(
    create_tex2d1_11,
    MN_D3D_ID_ID3D11Device3_CreateTexture2D1,
    mn_d3d_p_ID3D11Device3_CreateTexture2D1,
    D3d11Texture2dDesc1,
    described_tex2d1,
    D3D11_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D11_TEXTURE2D1,
    desc,
    initial_data,
    texture,
    texture_ifaces
);
mn_create!(
    create_tex3d1_11,
    MN_D3D_ID_ID3D11Device3_CreateTexture3D1,
    mn_d3d_p_ID3D11Device3_CreateTexture3D1,
    D3d11Texture3dDesc1,
    described_tex3d1,
    D3D11_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D11_TEXTURE3D1,
    desc,
    initial_data,
    texture,
    texture_ifaces
);
mn_create!(
    create_buffer10,
    MN_D3D_ID_ID3D10Device_CreateBuffer,
    mn_d3d_p_ID3D10Device_CreateBuffer,
    D3d10BufferDesc,
    described_buf10,
    D3D10_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D10_BUFFER,
    pDesc,
    pInitialData,
    ppBuffer,
    ppBuffer_ifaces
);
mn_create!(
    create_tex1d10,
    MN_D3D_ID_ID3D10Device_CreateTexture1D,
    mn_d3d_p_ID3D10Device_CreateTexture1D,
    D3d11Texture1dDesc,
    described_tex1d,
    D3D10_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D10_TEXTURE1D,
    pDesc,
    pInitialData,
    ppTexture1D,
    ppTexture1D_ifaces
);
mn_create!(
    create_tex2d10,
    MN_D3D_ID_ID3D10Device_CreateTexture2D,
    mn_d3d_p_ID3D10Device_CreateTexture2D,
    D3d11Texture2dDesc,
    described_tex2d,
    D3D10_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D10_TEXTURE2D,
    pDesc,
    pInitialData,
    ppTexture2D,
    ppTexture2D_ifaces
);
mn_create!(
    create_tex3d10,
    MN_D3D_ID_ID3D10Device_CreateTexture3D,
    mn_d3d_p_ID3D10Device_CreateTexture3D,
    D3d11Texture3dDesc,
    described_tex3d,
    D3D10_RESOURCE_MISC_SHARED_MASK,
    IID_ID3D10_TEXTURE3D,
    pDesc,
    pInitialData,
    ppTexture3D,
    ppTexture3D_ifaces
);

unsafe extern "system" fn update11(
    this: *mut MnProxy,
    dst: *mut c_void,
    sub: u32,
    box_ptr: *const D3d11Box,
    data: *const c_void,
    pitch: u32,
    slice: u32,
) {
    let mut p: mn_d3d_p_ID3D11DeviceContext_UpdateSubresource = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.pDstResource = dst as usize as u64;
    p.DstSubresource = sub;
    p.pDstBox = box_ptr as usize as u64;
    p.pSrcData = data as usize as u64;
    p.SrcRowPitch = pitch;
    p.SrcDepthPitch = slice;
    p.aux[0] = if !data.is_null() && !dst.is_null() {
        let r = unsafe { resource_of(dst) };
        subresource_bytes(&r, sub, unsafe { box_ptr.as_ref() }, pitch, slice)
    } else {
        0
    };
    unsafe {
        mn_d3d_record(
            this,
            MN_D3D_ID_ID3D11DeviceContext_UpdateSubresource,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn update1_11(
    this: *mut MnProxy,
    dst: *mut c_void,
    sub: u32,
    box_ptr: *const D3d11Box,
    data: *const c_void,
    pitch: u32,
    slice: u32,
    copy_flags: u32,
) {
    let mut p: mn_d3d_p_ID3D11DeviceContext1_UpdateSubresource1 = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.pDstResource = dst as usize as u64;
    p.DstSubresource = sub;
    p.pDstBox = box_ptr as usize as u64;
    p.pSrcData = data as usize as u64;
    p.SrcRowPitch = pitch;
    p.SrcDepthPitch = slice;
    p.CopyFlags = copy_flags;
    p.aux[0] = if !data.is_null() && !dst.is_null() {
        let r = unsafe { resource_of(dst) };
        subresource_bytes(&r, sub, unsafe { box_ptr.as_ref() }, pitch, slice)
    } else {
        0
    };
    unsafe {
        mn_d3d_record(
            this,
            MN_D3D_ID_ID3D11DeviceContext1_UpdateSubresource1,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn update10(
    this: *mut MnProxy,
    dst: *mut c_void,
    sub: u32,
    box_ptr: *const D3d11Box,
    data: *const c_void,
    pitch: u32,
    slice: u32,
) {
    let mut p: mn_d3d_p_ID3D10Device_UpdateSubresource = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.pDstResource = dst as usize as u64;
    p.DstSubresource = sub;
    p.pDstBox = box_ptr as usize as u64;
    p.pSrcData = data as usize as u64;
    p.SrcRowPitch = pitch;
    p.SrcDepthPitch = slice;
    p.aux[0] = if !data.is_null() && !dst.is_null() {
        let r = unsafe { resource_of(dst) };
        subresource_bytes(&r, sub, unsafe { box_ptr.as_ref() }, pitch, slice)
    } else {
        0
    };
    unsafe {
        mn_d3d_record(
            this,
            MN_D3D_ID_ID3D10Device_UpdateSubresource,
            (&raw mut p).cast(),
        );
    }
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
struct D3d10MappedTex2d {
    data: *mut c_void,
    row_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d10MappedTex3d {
    data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

unsafe extern "system" fn map11(
    this: *mut MnProxy,
    res: *mut c_void,
    sub: u32,
    map_type: u32,
    flags: u32,
    mapped: *mut D3d11MappedSubresource,
) -> i32 {
    let mut answered = E_FAIL;
    if unsafe {
        mn_proxy_piece_map(
            this,
            res.cast::<MnProxy>(),
            sub,
            map_type,
            mapped.cast(),
            &raw mut answered,
            MN_D3D_ID_IMTLD3D11ContextExt2_GetPieces,
            MN_D3D_ID_ID3D11DeviceContext_Map,
            Some(get_ctx_type_cb),
        )
    } != 0
    {
        return answered;
    }
    unsafe { mn_proxy_map11_fallback_note(this, res.cast::<MnProxy>(), map_type) };
    let mut p: mn_d3d_p_ID3D11DeviceContext_Map;
    let mut m: D3d11MappedSubresource;
    let wait = would_wait(map_type, flags);
    let alloc = unsafe { mn_proxy_alloc_of(res.cast::<MnProxy>()) };
    let mut hr;
    let mut tries = 0usize;
    loop {
        p = unsafe { core::mem::zeroed() };
        m = D3d11MappedSubresource::default();
        p.self_ = this as usize as u64;
        p.pResource = res as usize as u64;
        p.Subresource = sub;
        p.MapType = map_type;
        p.MapFlags = if wait && tries < K_MAP_TRIES {
            flags | D3D11_MAP_FLAG_DO_NOT_WAIT
        } else {
            flags
        };
        p.pMappedResource = if mapped.is_null() {
            0
        } else {
            (&raw mut m) as usize as u64
        };
        p.aux[0] = alloc;
        let s = unsafe { mn_d3d_record(this, MN_D3D_ID_ID3D11DeviceContext_Map, (&raw mut p).cast()) };
        hr = if s != 0 {
            mn_d3d_hr(s)
        } else {
            p.ret as u32 as i32
        };
        if !wait || tries == K_MAP_TRIES || hr != DXGI_ERROR_WAS_STILL_DRAWING {
            break;
        }
        unsafe { wait_idle(this) };
        tries += 1;
    }
    if hr >= 0 && !mapped.is_null() && p.aux[0] == 0 {
        hr = E_FAIL;
    }
    if !mapped.is_null() {
        unsafe {
            *mapped = if hr >= 0 {
                D3d11MappedSubresource {
                    data: p.aux[0] as usize as *mut c_void,
                    row_pitch: m.row_pitch,
                    depth_pitch: m.depth_pitch,
                }
            } else {
                D3d11MappedSubresource::default()
            };
        }
    }
    hr
}

unsafe extern "system" fn unmap11(this: *mut MnProxy, res: *mut c_void, sub: u32) {
    if unsafe {
        mn_proxy_unmap11(
            this,
            res.cast::<MnProxy>(),
            sub,
            MN_D3D_ID_IMTLD3D11ContextExt2_UsePiece,
            Some(get_ctx_type_cb),
        )
    } != 0
    {
        return;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void, u32) =
        unsafe { core::mem::transmute(*(&raw const PX_UNMAP11)) };
    unsafe { next(this, res, sub) };
}

unsafe extern "system" fn finish_list(
    this: *mut MnProxy,
    restore: i32,
    list: *mut *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(*mut MnProxy, i32, *mut *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_FINISH)) };
    let hr = unsafe { next(this, restore, list) };
    let lpx = if list.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*list).cast::<MnProxy>() }
    };
    unsafe { mn_proxy_finish_list_commit(this, lpx, u8::from(hr >= 0)) };
    hr
}

unsafe extern "system" fn execute_list(this: *mut MnProxy, list: *mut c_void, restore: i32) {
    unsafe { mn_proxy_execute_list_invalidate(list.cast::<MnProxy>()) };
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void, i32) =
        unsafe { core::mem::transmute(*(&raw const PX_EXECUTE)) };
    unsafe { next(this, list, restore) };
}

// ---- Guest-Cached Answers & Descriptor Writes ----

unsafe extern "system" fn removed_reason(this: *mut MnProxy) -> i32 {
    if mn_proxy_is_device_removed() != 0 {
        let next: unsafe extern "system" fn(*mut MnProxy) -> i32 =
            unsafe { core::mem::transmute(*(&raw const PX_REMOVED_REASON)) };
        unsafe { next(this) }
    } else {
        S_OK
    }
}

unsafe extern "system" fn frequency(this: *mut MnProxy, out: *mut u64) -> i32 {
    let mut cached = 0u64;
    if !out.is_null() && unsafe { mn_proxy_frequency_get(this, &raw mut cached) } != 0 {
        unsafe { *out = cached };
        return S_OK;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut u64) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_FREQUENCY)) };
    let hr = unsafe { next(this, out) };
    if hr >= 0 && !out.is_null() {
        unsafe { mn_proxy_frequency_set(this, *out) };
    }
    hr
}

unsafe extern "system" fn resource_desc(this: *mut MnProxy, ret: *mut c_void) -> *mut c_void {
    if !ret.is_null() && unsafe { mn_proxy_resource_desc_get(this, ret) } != 0 {
        return ret;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void) -> *mut c_void =
        unsafe { core::mem::transmute(*(&raw const PX_RESOURCE_DESC)) };
    unsafe { next(this, ret) };
    if !ret.is_null() {
        unsafe { mn_proxy_resource_desc_set(this, ret) };
    }
    ret
}

unsafe extern "system" fn resource_desc1(this: *mut MnProxy, ret: *mut c_void) -> *mut c_void {
    if !ret.is_null() && unsafe { mn_proxy_resource_desc1_get(this, ret) } != 0 {
        return ret;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void) -> *mut c_void =
        unsafe { core::mem::transmute(PX_RESOURCE_DESC1) };
    unsafe { next(this, ret) };
    if !ret.is_null() {
        unsafe { mn_proxy_resource_desc1_set(this, ret) };
    }
    ret
}

#[inline]
unsafe fn cache_created_resource(
    hr: i32,
    resource: *mut c_void,
    desc: *const c_void,
    is_desc1: u8,
) {
    if hr >= 0 && !resource.is_null() && !desc.is_null() {
        let out_px = unsafe { *resource.cast::<*mut MnProxy>() };
        if !out_px.is_null() {
            unsafe { mn_proxy_resource_desc_set_from_create(out_px, desc, is_desc1) };
        }
    }
}

unsafe extern "system" fn create_committed_resource(
    this: *mut MnProxy,
    heap_properties: *mut c_void,
    heap_flags: u32,
    desc: *mut c_void,
    initial_state: u32,
    optimized_clear_value: *mut c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_COMMITTED_RESOURCE) };
    let hr = unsafe {
        next(
            this,
            heap_properties,
            heap_flags,
            desc,
            initial_state,
            optimized_clear_value,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 0) };
    hr
}

unsafe extern "system" fn create_committed_resource1(
    this: *mut MnProxy,
    heap_properties: *mut c_void,
    heap_flags: u32,
    desc: *mut c_void,
    initial_resource_state: u32,
    optimized_clear_value: *mut c_void,
    protected_session: *const c_void,
    riid_resource: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_COMMITTED_RESOURCE1) };
    let hr = unsafe {
        next(
            this,
            heap_properties,
            heap_flags,
            desc,
            initial_resource_state,
            optimized_clear_value,
            protected_session,
            riid_resource,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 0) };
    hr
}

unsafe extern "system" fn create_committed_resource2(
    this: *mut MnProxy,
    heap_properties: *mut c_void,
    heap_flags: u32,
    desc: *mut c_void,
    initial_resource_state: u32,
    optimized_clear_value: *mut c_void,
    protected_session: *const c_void,
    riid_resource: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_COMMITTED_RESOURCE2) };
    let hr = unsafe {
        next(
            this,
            heap_properties,
            heap_flags,
            desc,
            initial_resource_state,
            optimized_clear_value,
            protected_session,
            riid_resource,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 1) };
    hr
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_committed_resource3(
    this: *mut MnProxy,
    heap_properties: *mut c_void,
    heap_flags: u32,
    desc: *mut c_void,
    initial_layout: u32,
    optimized_clear_value: *mut c_void,
    protected_session: *const c_void,
    castable_formats_count: u32,
    castable_formats: *mut c_void,
    riid_resource: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_COMMITTED_RESOURCE3) };
    let hr = unsafe {
        next(
            this,
            heap_properties,
            heap_flags,
            desc,
            initial_layout,
            optimized_clear_value,
            protected_session,
            castable_formats_count,
            castable_formats,
            riid_resource,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 1) };
    hr
}

unsafe extern "system" fn create_placed_resource(
    this: *mut MnProxy,
    heap: *const c_void,
    heap_offset: u64,
    desc: *mut c_void,
    initial_state: u32,
    optimized_clear_value: *mut c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *const c_void,
        u64,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_PLACED_RESOURCE) };
    let hr = unsafe {
        next(
            this,
            heap,
            heap_offset,
            desc,
            initial_state,
            optimized_clear_value,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 0) };
    hr
}

unsafe extern "system" fn create_placed_resource1(
    this: *mut MnProxy,
    heap: *const c_void,
    heap_offset: u64,
    desc: *mut c_void,
    initial_state: u32,
    optimized_clear_value: *mut c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *const c_void,
        u64,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_PLACED_RESOURCE1) };
    let hr = unsafe {
        next(
            this,
            heap,
            heap_offset,
            desc,
            initial_state,
            optimized_clear_value,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 1) };
    hr
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_placed_resource2(
    this: *mut MnProxy,
    heap: *const c_void,
    heap_offset: u64,
    desc: *mut c_void,
    initial_layout: u32,
    optimized_clear_value: *mut c_void,
    castable_formats_count: u32,
    castable_formats: *mut c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *const c_void,
        u64,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_PLACED_RESOURCE2) };
    let hr = unsafe {
        next(
            this,
            heap,
            heap_offset,
            desc,
            initial_layout,
            optimized_clear_value,
            castable_formats_count,
            castable_formats,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 1) };
    hr
}

unsafe extern "system" fn create_reserved_resource(
    this: *mut MnProxy,
    desc: *mut c_void,
    initial_state: u32,
    optimized_clear_value: *mut c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_RESERVED_RESOURCE) };
    let hr = unsafe {
        next(
            this,
            desc,
            initial_state,
            optimized_clear_value,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 0) };
    hr
}

unsafe extern "system" fn create_reserved_resource1(
    this: *mut MnProxy,
    desc: *mut c_void,
    initial_state: u32,
    optimized_clear_value: *mut c_void,
    protected_session: *const c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_RESERVED_RESOURCE1) };
    let hr = unsafe {
        next(
            this,
            desc,
            initial_state,
            optimized_clear_value,
            protected_session,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 0) };
    hr
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_reserved_resource2(
    this: *mut MnProxy,
    desc: *mut c_void,
    initial_layout: u32,
    optimized_clear_value: *mut c_void,
    protected_session: *const c_void,
    castable_formats_count: u32,
    castable_formats: *mut c_void,
    riid: *const c_void,
    resource: *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_void,
        u32,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(PX_CREATE_RESERVED_RESOURCE2) };
    let hr = unsafe {
        next(
            this,
            desc,
            initial_layout,
            optimized_clear_value,
            protected_session,
            castable_formats_count,
            castable_formats,
            riid,
            resource,
        )
    };
    unsafe { cache_created_resource(hr, resource, desc, 1) };
    hr
}

unsafe extern "system" fn queue_desc(this: *mut MnProxy, ret: *mut c_void) -> *mut c_void {
    if !ret.is_null() && unsafe { mn_proxy_queue_desc_get(this, ret) } != 0 {
        return ret;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void) -> *mut c_void =
        unsafe { core::mem::transmute(*(&raw const PX_QUEUE_DESC)) };
    unsafe { next(this, ret) };
    if !ret.is_null() {
        unsafe { mn_proxy_queue_desc_set(this, ret) };
    }
    ret
}

unsafe extern "system" fn execute_command_lists(
    this: *mut MnProxy,
    count: u32,
    lists: *const *mut c_void,
) {
    if count != 0 {
        mn_proxy_note_queue_execute();
    }
    let next: unsafe extern "system" fn(*mut MnProxy, u32, *const *mut c_void) =
        unsafe { core::mem::transmute(*(&raw const PX_EXECUTE_COMMAND_LISTS)) };
    let ep = begin_global_drain();
    unsafe { next(this, count, lists) };
    end_global_drain(ep);
}

unsafe extern "system" fn gpu_virtual_address(this: *mut MnProxy) -> u64 {
    let ours = !this.is_null() && unsafe { mn_proxy_is_ours(this.cast()) } != 0;
    if ours {
        let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
        let v = o.gpu_va.load(Ordering::Acquire);
        if v != 0 {
            return if v == u64::MAX { 0 } else { v };
        }
    }
    let next: unsafe extern "system" fn(*mut MnProxy) -> u64 =
        unsafe { core::mem::transmute(*(&raw const PX_GPU_VIRTUAL_ADDRESS)) };
    let va = unsafe { next(this) };
    if ours {
        let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
        if va == 0 {
            o.gpu_va.store(u64::MAX, Ordering::Release);
        } else if va != u64::MAX {
            o.gpu_va.store(va, Ordering::Release);
        }
    }
    va
}

unsafe extern "system" fn descriptor_increment_size(this: *mut MnProxy, heap_type: u32) -> u32 {
    if heap_type < 4 {
        let cached = mn_proxy_descriptor_inc(heap_type);
        if cached != 0 {
            return cached;
        }
    }
    let next: unsafe extern "system" fn(*mut MnProxy, u32) -> u32 =
        unsafe { core::mem::transmute(*(&raw const PX_DESCRIPTOR_INCREMENT_SIZE)) };
    let inc = unsafe { next(this, heap_type) };
    if heap_type < 4 && inc != 0 {
        mn_proxy_set_descriptor_inc(heap_type, inc);
    }
    inc
}

unsafe extern "system" fn create_descriptor_heap(
    this: *mut MnProxy,
    desc: *const D3d12DescriptorHeapDesc,
    riid: *const MnGuid,
    heap: *mut *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *const D3d12DescriptorHeapDesc,
        *const MnGuid,
        *mut *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_CREATE_DESCRIPTOR_HEAP)) };
    let hr = unsafe { next(this, desc, riid, heap) };
    if hr >= 0 && !heap.is_null() && !desc.is_null() {
        let hpx = unsafe { *heap }.cast::<MnProxy>();
        if !hpx.is_null() && unsafe { mn_proxy_is_ours(hpx.cast()) } != 0 {
            unsafe { mn_proxy_heap_desc_set(hpx, desc.cast()) };
            if (unsafe { (*desc).flags } & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE) == 0 {
                let o = unsafe { &*((*hpx).obj.cast::<MnObj>()) };
                o.gpu_heap_start.store(u64::MAX, Ordering::Release);
            }
        }
    }
    hr
}

unsafe extern "system" fn heap_desc(this: *mut MnProxy, ret: *mut c_void) -> *mut c_void {
    if !ret.is_null() && unsafe { mn_proxy_heap_desc_get(this, ret) } != 0 {
        return ret;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void) -> *mut c_void =
        unsafe { core::mem::transmute(*(&raw const PX_HEAP_DESC)) };
    unsafe { next(this, ret) };
    if !ret.is_null() {
        unsafe { mn_proxy_heap_desc_set(this, ret) };
    }
    ret
}

unsafe extern "system" fn gpu_heap_start(
    this: *mut MnProxy,
    ret: *mut MnGpuDescriptorHandle,
) -> *mut MnGpuDescriptorHandle {
    #[cfg(target_pointer_width = "64")]
    let ours = !ret.is_null() && !this.is_null() && unsafe { mn_proxy_is_ours(this.cast()) } != 0;
    #[cfg(target_pointer_width = "64")]
    if ours {
        let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
        let v = o.gpu_heap_start.load(Ordering::Acquire);
        if v != 0 {
            unsafe { (*ret).ptr = if v == u64::MAX { 0 } else { v } };
            return ret;
        }
    }
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut MnGpuDescriptorHandle,
    ) -> *mut MnGpuDescriptorHandle =
        unsafe { core::mem::transmute(*(&raw const PX_GPU_HEAP_START)) };
    unsafe { next(this, ret) };
    #[cfg(target_pointer_width = "64")]
    if ours {
        let ptr = unsafe { (*ret).ptr };
        let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
        if ptr == 0 {
            o.gpu_heap_start.store(u64::MAX, Ordering::Release);
        } else if ptr != u64::MAX {
            o.gpu_heap_start.store(ptr, Ordering::Release);
        }
    }
    ret
}

// ---- Optimization #3: Guest-validated async List::{Close, Reset}, Allocator::Reset, TemporalUpscale ----

#[inline]
fn async_list_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("MN_D3D_ASYNC_LIST").ok().as_deref() != Some("0"))
}

unsafe extern "system" fn create_command_allocator(
    this: *mut MnProxy,
    list_type: u32,
    riid: *const MnGuid,
    allocator: *mut *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        *const MnGuid,
        *mut *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_CREATE_COMMAND_ALLOCATOR)) };
    let hr = unsafe { next(this, list_type, riid, allocator) };
    if hr >= 0 && !allocator.is_null() {
        let apx = unsafe { *allocator }.cast::<MnProxy>();
        if !apx.is_null() && unsafe { mn_proxy_is_ours(apx.cast()) } != 0 {
            let ao = unsafe { &*((*apx).obj.cast::<MnObj>()) };
            ao.alloc_recording.store(false, Ordering::Release);
            ao.alloc_last_op.store(0, Ordering::Release);
            ao.alloc_tracked.store(true, Ordering::Release);
        }
    }
    hr
}

unsafe extern "system" fn create_command_list(
    this: *mut MnProxy,
    node_mask: u32,
    list_type: u32,
    allocator: *mut c_void,
    initial_state: *mut c_void,
    riid: *const MnGuid,
    list: *mut *mut c_void,
) -> i32 {
    let alloc_unwrapped = unsafe { mn_in(allocator) };
    let alloc_px = alloc_unwrapped as usize as *mut MnProxy;
    let alloc_ours = !alloc_px.is_null() && unsafe { mn_proxy_is_ours(alloc_px.cast()) } != 0;
    let need_handoff = if alloc_ours {
        let ao = unsafe { &*((*alloc_px).obj.cast::<MnObj>()) };
        if ao.alloc_tracked.load(Ordering::Acquire) {
            ao.alloc_recording.load(Ordering::Acquire)
                || needs_handoff_state(ao.alloc_last_op.load(Ordering::SeqCst), desc_thread_id())
        } else {
            false
        }
    } else {
        false
    };
    let hr = if need_handoff {
        let mut p: mn_d3d_p_ID3D12Device_CreateCommandList = unsafe { core::mem::zeroed() };
        p.self_ = this as usize as u64;
        p.node_mask = node_mask;
        p.r#type = list_type;
        p.command_allocator = alloc_unwrapped;
        p.initial_pipeline_state = unsafe { mn_in(initial_state) };
        p.riid = riid as usize as u64;
        p.command_list = list as usize as u64;
        let s = unsafe {
            mn_d3d_call_with(
                MN_D3D_ID_ID3D12Device_CreateCommandList,
                MN_D3D_ARG_HANDOFF,
                (&raw mut p).cast(),
            )
        };
        let hr = if s != 0 {
            mn_d3d_hr(s)
        } else {
            p.ret as u32 as i32
        };
        if !list.is_null() {
            let out = if hr >= 0 && p.command_list != 0 {
                unsafe {
                    super::registry::mn_proxy_out(
                        p.command_list,
                        -1,
                        riid.cast(),
                        p.command_list_ifaces.as_ptr(),
                    )
                }
            } else {
                ptr::null_mut()
            };
            unsafe { *list = out };
        }
        hr
    } else {
        let next: unsafe extern "system" fn(
            *mut MnProxy,
            u32,
            u32,
            *mut c_void,
            *mut c_void,
            *const MnGuid,
            *mut *mut c_void,
        ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_CREATE_COMMAND_LIST)) };
        unsafe { next(this, node_mask, list_type, allocator, initial_state, riid, list) }
    };
    if hr >= 0 && !list.is_null() {
        let lpx = unsafe { *list }.cast::<MnProxy>();
        if !lpx.is_null() && unsafe { mn_proxy_is_ours(lpx.cast()) } != 0 {
            let lo = unsafe { &*((*lpx).obj.cast::<MnObj>()) };
            if alloc_ours {
                let ao = unsafe { &*((*alloc_px).obj.cast::<MnObj>()) };
                if ao.alloc_tracked.load(Ordering::Acquire) {
                    lo.list_alloc.store(ao.handle, Ordering::Release);
                    ao.alloc_recording.store(true, Ordering::Release);
                    ao.alloc_last_op.store(0, Ordering::Release);
                }
            }
            lo.list_state.store(LIST_STATE_OPEN, Ordering::Release);
        }
    }
    hr
}

unsafe extern "system" fn create_command_list1(
    this: *mut MnProxy,
    node_mask: u32,
    list_type: u32,
    flags: u32,
    riid: *const MnGuid,
    list: *mut *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        u32,
        u32,
        *const MnGuid,
        *mut *mut c_void,
    ) -> i32 = unsafe { core::mem::transmute(*(&raw const PX_CREATE_COMMAND_LIST1)) };
    let hr = unsafe { next(this, node_mask, list_type, flags, riid, list) };
    if hr >= 0 && !list.is_null() {
        let lpx = unsafe { *list }.cast::<MnProxy>();
        if !lpx.is_null() && unsafe { mn_proxy_is_ours(lpx.cast()) } != 0 {
            let lo = unsafe { &*((*lpx).obj.cast::<MnObj>()) };
            lo.list_alloc.store(0, Ordering::Release);
            lo.list_state.store(LIST_STATE_CLOSED, Ordering::Release);
        }
    }
    hr
}

unsafe extern "system" fn list_close(this: *mut MnProxy) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    let next: unsafe extern "system" fn(*mut MnProxy) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_LIST_CLOSE)) };
    if !async_list_enabled() || unsafe { mn_proxy_is_ours(this.cast()) } == 0 {
        return unsafe { next(this) };
    }
    let lo = unsafe { &*((*this).obj.cast::<MnObj>()) };
    let state = lo.list_state.load(Ordering::Acquire);
    if state == LIST_STATE_CLOSED {
        return E_FAIL;
    }
    if state == LIST_STATE_OPEN {
        let alloc_handle = lo.list_alloc.load(Ordering::Acquire);
        if let Some(ao) = hold_by_handle(alloc_handle) {
            if ao.alloc_tracked.load(Ordering::Acquire) {
                let me = desc_thread_id();
                let stamped = if me != 0 {
                    stamp_state(&ao.alloc_last_op, me, true, false)
                } else {
                    None
                };
                let extra = if stamped.is_some() {
                    MN_D3D_ARG_ASYNC
                } else {
                    MN_D3D_ARG_HANDOFF
                };
                let mut p: mn_d3d_p_ID3D12GraphicsCommandList_Close =
                    unsafe { core::mem::zeroed() };
                p.self_ = this as usize as u64;
                let (s, handoff) = unsafe {
                    mn_proxy_record_flags(
                        this,
                        MN_D3D_ID_ID3D12GraphicsCommandList_Close,
                        extra,
                        (&raw mut p).cast(),
                    )
                };
                if let Some((prev, st)) = stamped {
                    if handoff || extra == MN_D3D_ARG_HANDOFF {
                        rollback_stamp(&ao.alloc_last_op, prev, st);
                    } else {
                        stamp_state(&ao.alloc_last_op, me, true, true);
                    }
                }
                let hr = if s != 0 {
                    mn_d3d_hr(s)
                } else {
                    p.ret as u32 as i32
                };
                if hr >= 0 {
                    ao.alloc_recording.store(false, Ordering::Release);
                    lo.list_state.store(LIST_STATE_CLOSED, Ordering::Release);
                }
                return hr;
            }
        }
    }
    let hr = unsafe { next(this) };
    if hr >= 0 {
        lo.list_state.store(LIST_STATE_CLOSED, Ordering::Release);
    }
    hr
}

unsafe extern "system" fn list_reset(
    this: *mut MnProxy,
    allocator: *mut c_void,
    initial_state: *mut c_void,
) -> i32 {
    if this.is_null() || allocator.is_null() {
        return E_INVALIDARG;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void, *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_LIST_RESET)) };
    if !async_list_enabled() || unsafe { mn_proxy_is_ours(this.cast()) } == 0 {
        return unsafe { next(this, allocator, initial_state) };
    }
    let lo = unsafe { &*((*this).obj.cast::<MnObj>()) };
    let state = lo.list_state.load(Ordering::Acquire);
    if state == LIST_STATE_OPEN {
        return E_FAIL;
    }
    let alloc_unwrapped = unsafe { mn_in(allocator) };
    let alloc_px = alloc_unwrapped as usize as *mut MnProxy;
    if alloc_px.is_null() || unsafe { mn_proxy_is_ours(alloc_px.cast()) } == 0 {
        return unsafe { next(this, allocator, initial_state) };
    }
    let ao = unsafe { &*((*alloc_px).obj.cast::<MnObj>()) };
    let tracked = ao.alloc_tracked.load(Ordering::Acquire);
    if tracked && ao.alloc_recording.load(Ordering::Acquire) {
        return E_INVALIDARG;
    }
    let init_unwrapped = unsafe { mn_in(initial_state) };
    let init_ok = initial_state.is_null()
        || (init_unwrapped != 0
            && unsafe { mn_proxy_is_ours((init_unwrapped as usize) as *const c_void) } != 0);
    if state == LIST_STATE_CLOSED && tracked && init_ok {
        let me = desc_thread_id();
        let stamped = if me != 0 {
            stamp_state(&ao.alloc_last_op, me, true, false)
        } else {
            None
        };
        let extra = if stamped.is_some() {
            MN_D3D_ARG_ASYNC
        } else {
            MN_D3D_ARG_HANDOFF
        };
        let mut p: mn_d3d_p_ID3D12GraphicsCommandList_Reset = unsafe { core::mem::zeroed() };
        p.self_ = this as usize as u64;
        p.allocator = alloc_unwrapped;
        p.initial_state = init_unwrapped;
        let (s, handoff) = unsafe {
            mn_proxy_record_flags(
                this,
                MN_D3D_ID_ID3D12GraphicsCommandList_Reset,
                extra,
                (&raw mut p).cast(),
            )
        };
        if let Some((prev, st)) = stamped {
            if handoff || extra == MN_D3D_ARG_HANDOFF {
                rollback_stamp(&ao.alloc_last_op, prev, st);
            } else {
                stamp_state(&ao.alloc_last_op, me, true, true);
            }
        }
        let hr = if s != 0 {
            mn_d3d_hr(s)
        } else {
            p.ret as u32 as i32
        };
        if hr >= 0 {
            lo.list_alloc.store(ao.handle, Ordering::Release);
            ao.alloc_recording.store(true, Ordering::Release);
            lo.list_state.store(LIST_STATE_OPEN, Ordering::Release);
        }
        return hr;
    }
    let hr = unsafe { next(this, allocator, initial_state) };
    if hr >= 0 {
        if tracked {
            lo.list_alloc.store(ao.handle, Ordering::Release);
            ao.alloc_recording.store(true, Ordering::Release);
        }
        lo.list_state.store(LIST_STATE_OPEN, Ordering::Release);
    }
    hr
}

unsafe extern "system" fn allocator_reset(this: *mut MnProxy) -> i32 {
    let next: unsafe extern "system" fn(*mut MnProxy) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_ALLOCATOR_RESET)) };
    if !async_list_enabled() || this.is_null() || unsafe { mn_proxy_is_ours(this.cast()) } == 0 {
        return unsafe { next(this) };
    }
    let ao = unsafe { &*((*this).obj.cast::<MnObj>()) };
    if !ao.alloc_tracked.load(Ordering::Acquire) {
        return unsafe { next(this) };
    }
    if ao.alloc_recording.load(Ordering::Acquire) {
        return E_FAIL;
    }
    let me = desc_thread_id();
    let stamped = if me != 0 {
        stamp_state(&ao.alloc_last_op, me, true, false)
    } else {
        None
    };
    let flags = if stamped.is_some() {
        MN_D3D_ARG_ASYNC
    } else {
        MN_D3D_ARG_HANDOFF
    };
    let mut p: mn_d3d_p_ID3D12CommandAllocator_Reset = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    let s = unsafe {
        mn_d3d_call_with(
            MN_D3D_ID_ID3D12CommandAllocator_Reset,
            flags,
            (&raw mut p).cast(),
        )
    };
    if stamped.is_some() {
        stamp_state(&ao.alloc_last_op, me, true, true);
    }
    if s != 0 {
        mn_d3d_hr(s)
    } else {
        p.ret as u32 as i32
    }
}

#[repr(C)]
struct D3d12UpscaleDesc {
    color: *mut c_void,
    depth: *mut c_void,
    motion_vector: *mut c_void,
    exposure: *mut c_void,
    reactive_mask: *mut c_void,
    output: *mut c_void,
    input_content_width: u32,
    input_content_height: u32,
    color_offset: [u32; 2],
    depth_offset: [u32; 2],
    motion_offset: [u32; 2],
    reactive_offset: [u32; 2],
    output_offset: [u32; 2],
    jitter_offset: [f32; 2],
    motion_vector_scale: [f32; 2],
    pre_exposure: f32,
    reset: i32,
    depth_reversed: i32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<D3d12UpscaleDesc>() == 128);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<D3d12UpscaleDesc>() == 100);

const fn reactive_format_compatible(res_format: u32, scaler_format: u32) -> bool {
    if res_format == scaler_format {
        return true;
    }
    match res_format {
        70 /* R8_TYPELESS */ => scaler_format == 61, /* R8_UNORM */
        53 /* R16_TYPELESS */ => scaler_format == 56, /* R16_UNORM */
        27 /* R8G8B8A8_TYPELESS */ => scaler_format == 28, /* R8G8B8A8_UNORM */
        90 /* B8G8R8A8_TYPELESS */ => scaler_format == 87, /* B8G8R8A8_UNORM */
        23 /* R10G10B10A2_TYPELESS */ => scaler_format == 24, /* R10G10B10A2_UNORM */
        9 /* R16G16B16A16_TYPELESS */ => scaler_format == 10, /* R16G16B16A16_FLOAT */
        1 /* R32G32B32A32_TYPELESS */ => scaler_format == 2, /* R32G32B32A32_FLOAT */
        _ => false,
    }
}

unsafe fn check_upscale_tex(
    res: *mut c_void,
    expected_fmt: u32,
    off_x: u32,
    off_y: u32,
    req_w: u32,
    req_h: u32,
    require_shader_read: bool,
    reactive_compat: bool,
) -> bool {
    let unwrapped = unsafe { mn_in(res) };
    let px = unwrapped as usize as *mut MnProxy;
    if px.is_null() || unsafe { mn_proxy_is_ours(px.cast()) } == 0 {
        return false;
    }
    let mut desc56 = [0u8; 56];
    if unsafe { mn_proxy_resource_desc_get(px, desc56.as_mut_ptr().cast()) } == 0 {
        return false;
    }
    let dim = u32::from_ne_bytes(desc56[0..4].try_into().unwrap());
    let width = u64::from_ne_bytes(desc56[16..24].try_into().unwrap());
    let height = u32::from_ne_bytes(desc56[24..28].try_into().unwrap());
    let fmt = u32::from_ne_bytes(desc56[32..36].try_into().unwrap());
    let flags = u32::from_ne_bytes(desc56[48..52].try_into().unwrap());
    if dim != 3 {
        return false;
    }
    let fmt_ok = if reactive_compat {
        reactive_format_compatible(fmt, expected_fmt)
    } else {
        fmt == expected_fmt
    };
    if !fmt_ok {
        return false;
    }
    if require_shader_read && (flags & 0x8) != 0 {
        return false;
    }
    u64::from(off_x) + u64::from(req_w) <= width && u64::from(off_y) + u64::from(req_h) <= u64::from(height)
}

unsafe fn upscale_can_async(
    this: *mut MnProxy,
    scaler: *mut c_void,
    desc: *const c_void,
) -> bool {
    if !async_list_enabled() || this.is_null() || scaler.is_null() || desc.is_null() {
        return false;
    }
    if unsafe { mn_proxy_is_ours(this.cast()) } == 0 {
        return false;
    }
    let root = unsafe { root_obj_of(this) };
    if root.list_state.load(Ordering::Acquire) != LIST_STATE_OPEN {
        return false;
    }
    let scaler_unwrapped = unsafe { mn_in(scaler) };
    let spx = scaler_unwrapped as usize as *mut MnProxy;
    if spx.is_null() || unsafe { mn_proxy_is_ours(spx.cast()) } == 0 {
        return false;
    }
    let so = unsafe { &*((*spx).obj.cast::<MnObj>()) };
    if !so.scaler_validated.load(Ordering::Acquire) {
        return false;
    }
    let mut sd = [0u8; 56];
    if unsafe { mn_proxy_scaler_desc_get(spx, sd.as_mut_ptr().cast()) } == 0 {
        return false;
    }
    let input_width = u32::from_ne_bytes(sd[0..4].try_into().unwrap());
    let input_height = u32::from_ne_bytes(sd[4..8].try_into().unwrap());
    let output_width = u32::from_ne_bytes(sd[8..12].try_into().unwrap());
    let output_height = u32::from_ne_bytes(sd[12..16].try_into().unwrap());
    let color_fmt = u32::from_ne_bytes(sd[16..20].try_into().unwrap());
    let depth_fmt = u32::from_ne_bytes(sd[20..24].try_into().unwrap());
    let motion_fmt = u32::from_ne_bytes(sd[24..28].try_into().unwrap());
    let output_fmt = u32::from_ne_bytes(sd[28..32].try_into().unwrap());
    let reactive_fmt = u32::from_ne_bytes(sd[32..36].try_into().unwrap());
    let output_res_mv = i32::from_ne_bytes(sd[40..44].try_into().unwrap()) != 0;
    let min_scale = f32::from_ne_bytes(sd[48..52].try_into().unwrap());
    let max_scale = f32::from_ne_bytes(sd[52..56].try_into().unwrap());

    let d = unsafe { &*desc.cast::<D3d12UpscaleDesc>() };
    if d.input_content_width == 0
        || d.input_content_height == 0
        || d.input_content_width > input_width
        || d.input_content_height > input_height
    {
        return false;
    }
    let sx = f64::from(output_width) / f64::from(d.input_content_width);
    let sy = f64::from(output_height) / f64::from(d.input_content_height);
    if sx < f64::from(min_scale)
        || sy < f64::from(min_scale)
        || sx > f64::from(max_scale)
        || sy > f64::from(max_scale)
    {
        return false;
    }

    let (mw, mh) = if output_res_mv {
        (output_width, output_height)
    } else {
        (input_width, input_height)
    };
    if !unsafe {
        check_upscale_tex(
            d.color,
            color_fmt,
            d.color_offset[0],
            d.color_offset[1],
            input_width,
            input_height,
            true,
            false,
        )
    } {
        return false;
    }
    if !unsafe {
        check_upscale_tex(
            d.depth,
            depth_fmt,
            d.depth_offset[0],
            d.depth_offset[1],
            input_width,
            input_height,
            false,
            false,
        )
    } {
        return false;
    }
    if !unsafe {
        check_upscale_tex(
            d.motion_vector,
            motion_fmt,
            d.motion_offset[0],
            d.motion_offset[1],
            mw,
            mh,
            false,
            false,
        )
    } {
        return false;
    }
    if !unsafe {
        check_upscale_tex(
            d.output,
            output_fmt,
            d.output_offset[0],
            d.output_offset[1],
            output_width,
            output_height,
            false,
            false,
        )
    } {
        return false;
    }
    if reactive_fmt != 0 {
        if !unsafe {
            check_upscale_tex(
                d.reactive_mask,
                reactive_fmt,
                d.reactive_offset[0],
                d.reactive_offset[1],
                input_width,
                input_height,
                false,
                true,
            )
        } {
            return false;
        }
    } else if !d.reactive_mask.is_null() {
        return false;
    }
    if !d.exposure.is_null() {
        let exp_px = unsafe { mn_in(d.exposure) } as usize as *mut MnProxy;
        if exp_px.is_null() || unsafe { mn_proxy_is_ours(exp_px.cast()) } == 0 {
            return false;
        }
        let mut exp_desc = [0u8; 56];
        if unsafe { mn_proxy_resource_desc_get(exp_px, exp_desc.as_mut_ptr().cast()) } == 0 {
            return false;
        }
        let dim = u32::from_ne_bytes(exp_desc[0..4].try_into().unwrap());
        if !(2..=4).contains(&dim) {
            return false;
        }
    }
    true
}

unsafe extern "system" fn create_temporal_scaler(
    this: *mut MnProxy,
    desc: *const c_void,
    scaler: *mut *mut c_void,
) -> i32 {
    let next: unsafe extern "system" fn(*mut MnProxy, *const c_void, *mut *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_CREATE_TEMPORAL_SCALER)) };
    let hr = unsafe { next(this, desc, scaler) };
    if hr >= 0 && !scaler.is_null() && !desc.is_null() {
        let spx = unsafe { *scaler }.cast::<MnProxy>();
        if !spx.is_null() && unsafe { mn_proxy_is_ours(spx.cast()) } != 0 {
            static SCALER_RANGE: OnceLock<(f32, f32)> = OnceLock::new();
            let &(lo, hi) = SCALER_RANGE.get_or_init(|| {
                let mut lo = 0.0f32;
                let mut hi = 0.0f32;
                // `IMTLD3D12DeviceExt::GetTemporalScalerScaleRange` = slot 3.
                let get_range: unsafe extern "system" fn(*mut MnProxy, *mut f32, *mut f32) -> i32 =
                    unsafe { vslot(this.cast(), 3) };
                if unsafe { get_range(this, &raw mut lo, &raw mut hi) } >= 0
                    && lo > 0.0
                    && hi >= lo
                {
                    (lo, hi)
                } else {
                    (0.0, 0.0)
                }
            });
            if lo > 0.0 && hi >= lo {
                let mut buf = [0u8; 56];
                unsafe { ptr::copy_nonoverlapping(desc.cast::<u8>(), buf.as_mut_ptr(), 56) };
                let iw = u32::from_ne_bytes(buf[0..4].try_into().unwrap());
                let ih = u32::from_ne_bytes(buf[4..8].try_into().unwrap());
                let ow = u32::from_ne_bytes(buf[8..12].try_into().unwrap());
                let oh = u32::from_ne_bytes(buf[12..16].try_into().unwrap());
                let raw_min = f32::from_ne_bytes(buf[48..52].try_into().unwrap());
                let raw_max = f32::from_ne_bytes(buf[52..56].try_into().unwrap());
                let min = if raw_min == 0.0 {
                    lo
                } else {
                    raw_min.clamp(lo, hi)
                };
                let max = if raw_max == 0.0 {
                    hi
                } else {
                    raw_max.clamp(lo, hi)
                };
                if iw > 0
                    && ih > 0
                    && ow > 0
                    && oh > 0
                    && !min.is_nan()
                    && !max.is_nan()
                    && min <= max
                {
                    buf[48..52].copy_from_slice(&min.to_ne_bytes());
                    buf[52..56].copy_from_slice(&max.to_ne_bytes());
                    unsafe { mn_proxy_scaler_desc_set(spx, buf.as_ptr().cast()) };
                    let so = unsafe { &*((*spx).obj.cast::<MnObj>()) };
                    so.scaler_validated.store(true, Ordering::Release);
                }
            }
        }
    }
    hr
}

unsafe extern "system" fn temporal_upscale(
    this: *mut MnProxy,
    scaler: *mut c_void,
    desc: *mut c_void,
) -> i32 {
    if unsafe { upscale_can_async(this, scaler, desc) } {
        let mut p: mn_d3d_p_IMTLD3D12CommandListExt_TemporalUpscale =
            unsafe { core::mem::zeroed() };
        p.self_ = this as usize as u64;
        p.pScaler = unsafe { mn_in(scaler) };
        p.pDesc = desc as usize as u64;
        let (s, _) = unsafe {
            mn_proxy_record_flags(
                this,
                MN_D3D_ID_IMTLD3D12CommandListExt_TemporalUpscale,
                MN_D3D_ARG_ASYNC,
                (&raw mut p).cast(),
            )
        };
        return if s != 0 {
            mn_d3d_hr(s)
        } else {
            p.ret as u32 as i32
        };
    }
    let next: unsafe extern "system" fn(*mut MnProxy, *mut c_void, *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_TEMPORAL_UPSCALE)) };
    unsafe { next(this, scaler, desc) }
}

unsafe extern "system" fn video_memory(
    this: *mut MnProxy,
    node: u32,
    group: u32,
    out: *mut c_void,
) -> i32 {
    let mut now = 0u64;
    if unsafe { mn_proxy_video_memory_get(this, node, group, out, &raw mut now) } != 0 {
        return S_OK;
    }
    let next: unsafe extern "system" fn(*mut MnProxy, u32, u32, *mut c_void) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_VIDEO_MEMORY)) };
    let hr = unsafe { next(this, node, group, out) };
    if now != 0 && hr >= 0 {
        unsafe { mn_proxy_video_memory_set(this, group, out, now) };
    }
    hr
}

unsafe extern "system" fn reservation(
    this: *mut MnProxy,
    node: u32,
    group: u32,
    bytes: u64,
) -> i32 {
    unsafe { mn_proxy_video_memory_invalidate(this) };
    let next: unsafe extern "system" fn(*mut MnProxy, u32, u32, u64) -> i32 =
        unsafe { core::mem::transmute(*(&raw const PX_RESERVATION)) };
    unsafe { next(this, node, group, bytes) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d12DescriptorHeapDesc {
    r#type: u32,
    num_descriptors: u32,
    flags: u32,
    node_mask: u32,
}

unsafe extern "system" fn heap_start(
    this: *mut MnProxy,
    ret: *mut MnCpuDescriptorHandle,
) -> *mut MnCpuDescriptorHandle {
    let mut cached = 0usize;
    if !ret.is_null() && unsafe { mn_proxy_heap_start_cached(this, &raw mut cached) } != 0 {
        unsafe { (*ret).ptr = cached };
        return ret;
    }
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        *mut MnCpuDescriptorHandle,
    ) -> *mut MnCpuDescriptorHandle = unsafe { core::mem::transmute(*(&raw const PX_HEAP_START)) };
    unsafe { next(this, ret) };
    let mut d = D3d12DescriptorHeapDesc::default();
    // `ID3D12DescriptorHeap::GetDesc` = slot 8 (explicit `__ret` arg).
    let get_desc: unsafe extern "system" fn(
        *mut MnProxy,
        *mut D3d12DescriptorHeapDesc,
    ) -> *mut D3d12DescriptorHeapDesc = unsafe { vslot(this.cast(), 8) };
    unsafe { get_desc(this, &raw mut d) };
    let mut inc = 0u32;
    if d.r#type < 4 {
        inc = mn_proxy_descriptor_inc(d.r#type);
        if inc == 0 {
            let mut dev = ptr::null_mut();
            // `ID3D12DescriptorHeap::GetDevice` = slot 7.
            let get_dev: unsafe extern "system" fn(
                *mut MnProxy,
                *const MnGuid,
                *mut *mut c_void,
            ) -> i32 = unsafe { vslot(this.cast(), 7) };
            if unsafe { get_dev(this, &raw const IID_ID3D12_DEVICE, &raw mut dev) } >= 0
                && !dev.is_null()
            {
                // `ID3D12Device::GetDescriptorHandleIncrementSize` = slot 15.
                let get_inc: unsafe extern "system" fn(*mut c_void, u32) -> u32 =
                    unsafe { vslot(dev, 15) };
                inc = unsafe { get_inc(dev, d.r#type) };
                mn_proxy_set_descriptor_inc(d.r#type, inc);
                unsafe { cb_com_release(dev) };
            }
        }
    }
    let base = if ret.is_null() {
        0
    } else {
        unsafe { (*ret).ptr as u64 }
    };
    unsafe { mn_proxy_heap_start_record(this, base, d.r#type, d.num_descriptors, d.flags, inc) };
    ret
}

unsafe extern "system" fn create_cbv(
    this: *mut MnProxy,
    desc: *const c_void,
    descriptor: MnCpuDescriptorHandle,
) {
    let mut p: mn_d3d_p_ID3D12Device_CreateConstantBufferView = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.desc = desc as usize as u64;
    let ptr = descriptor.ptr as u64;
    p.descriptor.0.copy_from_slice(&ptr.to_ne_bytes());
    unsafe {
        mn_proxy_call_descriptor_write(
            MN_D3D_ID_ID3D12Device_CreateConstantBufferView,
            ptr,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn create_srv(
    this: *mut MnProxy,
    res: *mut c_void,
    desc: *const c_void,
    descriptor: MnCpuDescriptorHandle,
) {
    let mut p: mn_d3d_p_ID3D12Device_CreateShaderResourceView = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.resource = res as usize as u64;
    p.desc = desc as usize as u64;
    let ptr = descriptor.ptr as u64;
    p.descriptor.0.copy_from_slice(&ptr.to_ne_bytes());
    unsafe {
        mn_proxy_call_descriptor_write(
            MN_D3D_ID_ID3D12Device_CreateShaderResourceView,
            ptr,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn create_uav(
    this: *mut MnProxy,
    res: *mut c_void,
    counter: *mut c_void,
    desc: *const c_void,
    descriptor: MnCpuDescriptorHandle,
) {
    let mut p: mn_d3d_p_ID3D12Device_CreateUnorderedAccessView = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.resource = res as usize as u64;
    p.counter_resource = counter as usize as u64;
    p.desc = desc as usize as u64;
    let ptr = descriptor.ptr as u64;
    p.descriptor.0.copy_from_slice(&ptr.to_ne_bytes());
    unsafe {
        mn_proxy_call_descriptor_write(
            MN_D3D_ID_ID3D12Device_CreateUnorderedAccessView,
            ptr,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn create_rtv(
    this: *mut MnProxy,
    res: *mut c_void,
    desc: *const c_void,
    descriptor: MnCpuDescriptorHandle,
) {
    let mut p: mn_d3d_p_ID3D12Device_CreateRenderTargetView = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.resource = unsafe { mn_in(res) };
    p.desc = desc as usize as u64;
    let ptr = descriptor.ptr as u64;
    p.descriptor.0.copy_from_slice(&ptr.to_ne_bytes());
    unsafe {
        mn_proxy_call_descriptor_write(
            MN_D3D_ID_ID3D12Device_CreateRenderTargetView,
            ptr,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn create_dsv(
    this: *mut MnProxy,
    res: *mut c_void,
    desc: *const c_void,
    descriptor: MnCpuDescriptorHandle,
) {
    let mut p: mn_d3d_p_ID3D12Device_CreateDepthStencilView = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.resource = unsafe { mn_in(res) };
    p.desc = desc as usize as u64;
    let ptr = descriptor.ptr as u64;
    p.descriptor.0.copy_from_slice(&ptr.to_ne_bytes());
    unsafe {
        mn_proxy_call_descriptor_write(
            MN_D3D_ID_ID3D12Device_CreateDepthStencilView,
            ptr,
            D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn create_sampler(
    this: *mut MnProxy,
    desc: *const c_void,
    descriptor: MnCpuDescriptorHandle,
) {
    let mut p: mn_d3d_p_ID3D12Device_CreateSampler = unsafe { core::mem::zeroed() };
    p.self_ = this as usize as u64;
    p.desc = desc as usize as u64;
    let ptr = descriptor.ptr as u64;
    p.descriptor.0.copy_from_slice(&ptr.to_ne_bytes());
    unsafe {
        mn_proxy_call_descriptor_write(
            MN_D3D_ID_ID3D12Device_CreateSampler,
            ptr,
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            (&raw mut p).cast(),
        );
    }
}

unsafe extern "system" fn copy_descriptors(
    this: *mut MnProxy,
    ndst: u32,
    dst: *const usize,
    dst_sizes: *const u32,
    nsrc: u32,
    src: *const usize,
    src_sizes: *const u32,
    heap_type: u32,
) {
    unsafe {
        mn_proxy_copy_descriptors(
            this,
            ndst,
            dst,
            dst_sizes,
            nsrc,
            src,
            src_sizes,
            heap_type,
            MN_D3D_ID_ID3D12Device_CopyDescriptors,
        );
    }
}

unsafe extern "system" fn copy_descriptors_simple(
    this: *mut MnProxy,
    count: u32,
    dst: MnCpuDescriptorHandle,
    src: MnCpuDescriptorHandle,
    heap_type: u32,
) {
    unsafe {
        mn_proxy_copy_descriptors_simple(
            this,
            count,
            dst.ptr,
            src.ptr,
            heap_type,
            MN_D3D_ID_ID3D12Device_CopyDescriptorsSimple,
        );
    }
}

macro_rules! mn_map10 {
    ($fn_name:ident, $call_id:ident, $params_ty:ident, $out_ty:ty, $out_field:ident, ($($sub_arg:ident : u32,)?)) => {
        unsafe extern "system" fn $fn_name(
            this: *mut MnProxy,
            $($sub_arg: u32,)?
            map_type: u32,
            flags: u32,
            out: *mut $out_ty,
        ) -> i32 {
            let mut p: $params_ty;
            let mut m: $out_ty;
            let wait = would_wait(map_type, flags);
            let alloc = unsafe { mn_proxy_alloc_of(this) };
            let mut hr;
            let mut tries = 0usize;
            loop {
                p = unsafe { core::mem::zeroed() };
                m = unsafe { core::mem::zeroed() };
                p.self_ = this as usize as u64;
                p.MapType = map_type;
                p.$out_field = if out.is_null() { 0 } else { (&raw mut m) as usize as u64 };
                p.aux[0] = alloc;
                p.MapFlags = if wait && tries < K_MAP_TRIES {
                    flags | D3D10_MAP_FLAG_DO_NOT_WAIT
                } else {
                    flags
                };
                $(p.Subresource = $sub_arg;)?
                let s = unsafe { mn_d3d_call_with($call_id, MN_D3D_ARG_HANDOFF, (&raw mut p).cast()) };
                hr = if s != 0 { mn_d3d_hr(s) } else { p.ret as u32 as i32 };
                if !wait || tries == K_MAP_TRIES || hr != DXGI_ERROR_WAS_STILL_DRAWING {
                    break;
                }
                let ctx = unsafe { context_of(this.cast()) };
                if !ctx.is_null() {
                    unsafe {
                        wait_idle(ctx.cast::<MnProxy>());
                        cb_com_release(ctx);
                    }
                }
                tries += 1;
            }
            if hr >= 0 && !out.is_null() && p.aux[0] == 0 {
                hr = E_FAIL;
            }
            if !out.is_null() {
                unsafe {
                    *out = if hr >= 0 { m } else { core::mem::zeroed() };
                    *out.cast::<*mut c_void>() = if hr >= 0 {
                        p.aux[0] as usize as *mut c_void
                    } else {
                        ptr::null_mut()
                    };
                }
            }
            hr
        }
    };
}

mn_map10!(
    map10_buffer,
    MN_D3D_ID_ID3D10Buffer_Map,
    mn_d3d_p_ID3D10Buffer_Map,
    *mut c_void,
    ppData,
    ()
);
mn_map10!(
    map10_tex1d,
    MN_D3D_ID_ID3D10Texture1D_Map,
    mn_d3d_p_ID3D10Texture1D_Map,
    *mut c_void,
    ppData,
    (sub: u32,)
);
mn_map10!(
    map10_tex2d,
    MN_D3D_ID_ID3D10Texture2D_Map,
    mn_d3d_p_ID3D10Texture2D_Map,
    D3d10MappedTex2d,
    pMappedTex2D,
    (sub: u32,)
);
mn_map10!(
    map10_tex3d,
    MN_D3D_ID_ID3D10Texture3D_Map,
    mn_d3d_p_ID3D10Texture3D_Map,
    D3d10MappedTex3d,
    pMappedTex3D,
    (sub: u32,)
);

unsafe extern "system" fn om_uav(
    this: *mut MnProxy,
    nrtv: u32,
    mut rtvs: *const *mut c_void,
    dsv: *mut c_void,
    start: u32,
    nuav: u32,
    mut uavs: *const *mut c_void,
    mut counts: *const u32,
) {
    if nrtv == D3D11_KEEP_RTV_DSV {
        rtvs = ptr::null();
    }
    if nuav == D3D11_KEEP_UAVS {
        uavs = ptr::null();
        counts = ptr::null();
    }
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        *const *mut c_void,
        *mut c_void,
        u32,
        u32,
        *const *mut c_void,
        *const u32,
    ) = unsafe { core::mem::transmute(*(&raw const PX_OM_UAV)) };
    unsafe { next(this, nrtv, rtvs, dsv, start, nuav, uavs, counts) };
}

unsafe extern "system" fn clear_uav_uint(
    this: *mut MnProxy,
    gpu_handle: MnGpuDescriptorHandle,
    cpu_handle: MnCpuDescriptorHandle,
    resource: *mut c_void,
    values: *const u32,
    rect_count: u32,
    rects: *const c_void,
) {
    let mut snap = MnSpanSnap::default();
    let claimed = unsafe { mn_proxy_clear_uav_begin(cpu_handle.ptr as u64, &raw mut snap) };
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        MnGpuDescriptorHandle,
        MnCpuDescriptorHandle,
        *mut c_void,
        *const u32,
        u32,
        *const c_void,
    ) = unsafe { core::mem::transmute(*(&raw const PX_CLEAR_UAV_UINT)) };
    unsafe { next(this, gpu_handle, cpu_handle, resource, values, rect_count, rects) };
    unsafe { mn_proxy_clear_uav_end(&raw const snap, claimed) };
}

unsafe extern "system" fn clear_uav_float(
    this: *mut MnProxy,
    gpu_handle: MnGpuDescriptorHandle,
    cpu_handle: MnCpuDescriptorHandle,
    resource: *mut c_void,
    values: *const f32,
    rect_count: u32,
    rects: *const c_void,
) {
    let mut snap = MnSpanSnap::default();
    let claimed = unsafe { mn_proxy_clear_uav_begin(cpu_handle.ptr as u64, &raw mut snap) };
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        MnGpuDescriptorHandle,
        MnCpuDescriptorHandle,
        *mut c_void,
        *const f32,
        u32,
        *const c_void,
    ) = unsafe { core::mem::transmute(*(&raw const PX_CLEAR_UAV_FLOAT)) };
    unsafe { next(this, gpu_handle, cpu_handle, resource, values, rect_count, rects) };
    unsafe { mn_proxy_clear_uav_end(&raw const snap, claimed) };
}

#[cfg(target_pointer_width = "64")]
const RENDER_PASS_RT_DESC_STRIDE: usize = 88;
#[cfg(target_pointer_width = "32")]
const RENDER_PASS_RT_DESC_STRIDE: usize = 60;

unsafe extern "system" fn clear_dsv(
    this: *mut MnProxy,
    dsv: MnCpuDescriptorHandle,
    flags: u32,
    depth: f32,
    stencil: u8,
    rect_count: u32,
    rects: *mut c_void,
) {
    let _guard = descriptor_reads_guard(&[(dsv.ptr as u64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_DSV)]);
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        MnCpuDescriptorHandle,
        u32,
        f32,
        u8,
        u32,
        *mut c_void,
    ) = unsafe { core::mem::transmute(PX_CLEAR_DSV) };
    unsafe { next(this, dsv, flags, depth, stencil, rect_count, rects) };
}

unsafe extern "system" fn clear_rtv(
    this: *mut MnProxy,
    rtv: MnCpuDescriptorHandle,
    color: *mut c_void,
    rect_count: u32,
    rects: *mut c_void,
) {
    let _guard = descriptor_reads_guard(&[(rtv.ptr as u64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV)]);
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        MnCpuDescriptorHandle,
        *mut c_void,
        u32,
        *mut c_void,
    ) = unsafe { core::mem::transmute(PX_CLEAR_RTV) };
    unsafe { next(this, rtv, color, rect_count, rects) };
}

unsafe extern "system" fn om_set_render_targets(
    this: *mut MnProxy,
    rtv_count: u32,
    rtvs: *mut c_void,
    single_handle: i32,
    dsv: *mut c_void,
) {
    let mut reads = [(0u64, 0u64, 0u32); 9];
    let mut n = 0usize;
    let cnt = rtv_count.min(8);
    if cnt > 0 && !rtvs.is_null() {
        let handles = rtvs.cast::<MnCpuDescriptorHandle>();
        if single_handle != 0 {
            let base = unsafe { ptr::read_unaligned(handles) };
            reads[n] = (base.ptr as u64, u64::from(cnt), D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
            n += 1;
        } else {
            for i in 0..cnt as usize {
                let h = unsafe { ptr::read_unaligned(handles.add(i)) };
                reads[n] = (h.ptr as u64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
                n += 1;
            }
        }
    }
    if !dsv.is_null() {
        let h = unsafe { ptr::read_unaligned(dsv.cast::<MnCpuDescriptorHandle>()) };
        reads[n] = (h.ptr as u64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        n += 1;
    }
    let _guard = descriptor_reads_guard(&reads[..n]);
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        *mut c_void,
        i32,
        *mut c_void,
    ) = unsafe { core::mem::transmute(PX_OM_SET_RENDER_TARGETS) };
    unsafe { next(this, rtv_count, rtvs, single_handle, dsv) };
}

unsafe extern "system" fn begin_render_pass(
    this: *mut MnProxy,
    render_targets_count: u32,
    render_targets: *mut c_void,
    depth_stencil: *mut c_void,
    flags: u32,
) {
    let mut reads = [(0u64, 0u64, 0u32); 9];
    let mut n = 0usize;
    let cnt = render_targets_count.min(8);
    if cnt > 0 && !render_targets.is_null() {
        let base = render_targets.cast::<u8>();
        for i in 0..cnt as usize {
            let h = unsafe {
                ptr::read_unaligned(
                    base.add(i * RENDER_PASS_RT_DESC_STRIDE)
                        .cast::<MnCpuDescriptorHandle>(),
                )
            };
            reads[n] = (h.ptr as u64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
            n += 1;
        }
    }
    if !depth_stencil.is_null() {
        let h = unsafe { ptr::read_unaligned(depth_stencil.cast::<MnCpuDescriptorHandle>()) };
        reads[n] = (h.ptr as u64, 1, D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        n += 1;
    }
    let _guard = descriptor_reads_guard(&reads[..n]);
    let next: unsafe extern "system" fn(
        *mut MnProxy,
        u32,
        *mut c_void,
        *mut c_void,
        u32,
    ) = unsafe { core::mem::transmute(PX_BEGIN_RENDER_PASS) };
    unsafe { next(this, render_targets_count, render_targets, depth_stencil, flags) };
}

unsafe extern "system" fn barrier(
    this: *mut MnProxy,
    count: u32,
    groups: *const D3d12BarrierGroup,
) {
    thread_local! {
        static LEGACY: RefCell<Vec<D3d12ResourceBarrier>> = const { RefCell::new(Vec::new()) };
    }
    LEGACY.with(|cell| {
        let mut legacy = cell.borrow_mut();
        unsafe { legacy_barriers(count, groups, &mut legacy) };
        if !legacy.is_empty() {
            // `ID3D12GraphicsCommandList::ResourceBarrier` = slot 26.
            let rb: unsafe extern "system" fn(
                *mut MnProxy,
                u32,
                *const D3d12ResourceBarrier,
            ) = unsafe { vslot(this.cast(), 26) };
            unsafe { rb(this, legacy.len() as u32, legacy.as_ptr()) };
        }
    });
}

unsafe extern "system" fn meta_commands(
    _this: *mut MnProxy,
    count: *mut u32,
    _desc: *mut c_void,
) -> i32 {
    unsafe { mn_proxy_meta_commands(count) }
}

unsafe extern "system" fn meta_command_parameters(
    _this: *mut MnProxy,
    _id: *const MnGuid,
    _stage: u32,
    _total_size: *mut u32,
    _count: *mut u32,
    _desc: *mut c_void,
) -> i32 {
    mn_proxy_meta_command_parameters()
}

// ---- Special Hook Dispatch Table ----

/// Resolves guest special/wrapped hook pointer for COM method `name`, or returns `fallback`.
///
/// # Safety
/// `name` must be a valid NUL-terminated static C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_d3d_special(
    name: *const c_char,
    fallback: *const c_void,
) -> *const c_void {
    init_proxy_core();
    if name.is_null() {
        return fallback;
    }
    let s = unsafe { core::ffi::CStr::from_ptr(name) }.to_bytes();
    let table: &[(&[u8], *const c_void, Option<*mut *const c_void>)] = &[
        (b"IDXGIFactory::CreateSwapChain", create_swapchain as *const c_void, Some(&raw mut PX_CREATE_SWAPCHAIN)),
        (b"IDXGIFactory2::CreateSwapChainForHwnd", create_for_hwnd as *const c_void, Some(&raw mut PX_CREATE_FOR_HWND)),
        (b"IDXGISwapChain::ResizeBuffers", resize as *const c_void, Some(&raw mut PX_RESIZE)),
        (b"IDXGISwapChain3::ResizeBuffers1", resize1 as *const c_void, Some(&raw mut PX_RESIZE1)),
        (b"IDXGISwapChain::ResizeTarget", resize_target as *const c_void, Some(&raw mut PX_RESIZE_TARGET)),
        (b"IDXGISwapChain::SetFullscreenState", fullscreen as *const c_void, Some(&raw mut PX_FULLSCREEN)),
        (b"IDXGISwapChain::Present", present as *const c_void, Some(&raw mut PX_PRESENT)),
        (b"IDXGISwapChain1::Present1", present1 as *const c_void, Some(&raw mut PX_PRESENT1)),
        (b"IDXGISwapChain::GetBuffer", get_buffer as *const c_void, Some(&raw mut PX_GET_BUFFER)),
        (b"IDXGISwapChain3::GetCurrentBackBufferIndex", current_back_buffer_index as *const c_void, Some(&raw mut PX_CURRENT_BACK_BUFFER_INDEX)),
        (b"IDXGISwapChain::GetLastPresentCount", last_present_count as *const c_void, Some(&raw mut PX_LAST_PRESENT_COUNT)),
        (b"IDXGISwapChain::GetFullscreenState", get_fullscreen_state as *const c_void, Some(&raw mut PX_GET_FULLSCREEN)),
        (b"IDXGISwapChain::GetContainingOutput", containing_output as *const c_void, Some(&raw mut PX_CONTAINING_OUTPUT)),
        (b"IDXGIAdapter::EnumOutputs", enum_outputs as *const c_void, Some(&raw mut PX_ENUM_OUTPUTS)),
        (b"IDXGISwapChain2::GetFrameLatencyWaitableObject", hook_latency_object as *const c_void, None),
        (b"IDXGIDevice1::SetMaximumFrameLatency", device_latency as *const c_void, Some(&raw mut PX_DEVICE_LATENCY)),
        (b"ID3D11Device5::CreateFence", create_fence11 as *const c_void, None),
        (b"ID3D11Fence::GetCompletedValue", completed_value11 as *const c_void, None),
        (b"ID3D11Fence::SetEventOnCompletion", set_event11 as *const c_void, None),
        (b"ID3D11DeviceContext3::Flush1", flush1 as *const c_void, None),
        (b"ID3D12DescriptorHeap::GetCPUDescriptorHandleForHeapStart", heap_start as *const c_void, Some(&raw mut PX_HEAP_START)),
        (b"ID3D12DescriptorHeap::GetGPUDescriptorHandleForHeapStart", gpu_heap_start as *const c_void, Some(&raw mut PX_GPU_HEAP_START)),
        (b"ID3D12DescriptorHeap::GetDesc", heap_desc as *const c_void, Some(&raw mut PX_HEAP_DESC)),
        (b"ID3D12Device::CreateDescriptorHeap", create_descriptor_heap as *const c_void, Some(&raw mut PX_CREATE_DESCRIPTOR_HEAP)),
        (b"ID3D12Device::GetDescriptorHandleIncrementSize", descriptor_increment_size as *const c_void, Some(&raw mut PX_DESCRIPTOR_INCREMENT_SIZE)),
        (b"ID3D12Device::CreateCommandAllocator", create_command_allocator as *const c_void, Some(&raw mut PX_CREATE_COMMAND_ALLOCATOR)),
        (b"ID3D12Device::CreateCommandList", create_command_list as *const c_void, Some(&raw mut PX_CREATE_COMMAND_LIST)),
        (b"ID3D12Device4::CreateCommandList1", create_command_list1 as *const c_void, Some(&raw mut PX_CREATE_COMMAND_LIST1)),
        (b"ID3D12GraphicsCommandList::Close", list_close as *const c_void, Some(&raw mut PX_LIST_CLOSE)),
        (b"ID3D12GraphicsCommandList::Reset", list_reset as *const c_void, Some(&raw mut PX_LIST_RESET)),
        (b"ID3D12CommandAllocator::Reset", allocator_reset as *const c_void, Some(&raw mut PX_ALLOCATOR_RESET)),
        (b"IMTLD3D12DeviceExt::CreateTemporalScaler", create_temporal_scaler as *const c_void, Some(&raw mut PX_CREATE_TEMPORAL_SCALER)),
        (b"IMTLD3D12CommandListExt::TemporalUpscale", temporal_upscale as *const c_void, Some(&raw mut PX_TEMPORAL_UPSCALE)),
        (b"ID3D12Device::GetDeviceRemovedReason", removed_reason as *const c_void, Some(&raw mut PX_REMOVED_REASON)),
        (b"ID3D12CommandQueue::GetTimestampFrequency", frequency as *const c_void, Some(&raw mut PX_FREQUENCY)),
        (b"ID3D12CommandQueue::GetDesc", queue_desc as *const c_void, Some(&raw mut PX_QUEUE_DESC)),
        (b"ID3D12CommandQueue::ExecuteCommandLists", execute_command_lists as *const c_void, Some(&raw mut PX_EXECUTE_COMMAND_LISTS)),
        (b"ID3D12Resource::GetDesc", resource_desc as *const c_void, Some(&raw mut PX_RESOURCE_DESC)),
        (b"ID3D12Resource::GetGPUVirtualAddress", gpu_virtual_address as *const c_void, Some(&raw mut PX_GPU_VIRTUAL_ADDRESS)),
        (b"ID3D12Resource::Unmap", unmap12 as *const c_void, Some(&raw mut PX_UNMAP12)),
        (b"ID3D12Resource2::GetDesc1", resource_desc1 as *const c_void, Some(&raw mut PX_RESOURCE_DESC1)),
        (b"ID3D12Device::CreateCommittedResource", create_committed_resource as *const c_void, Some(&raw mut PX_CREATE_COMMITTED_RESOURCE)),
        (b"ID3D12Device4::CreateCommittedResource1", create_committed_resource1 as *const c_void, Some(&raw mut PX_CREATE_COMMITTED_RESOURCE1)),
        (b"ID3D12Device8::CreateCommittedResource2", create_committed_resource2 as *const c_void, Some(&raw mut PX_CREATE_COMMITTED_RESOURCE2)),
        (b"ID3D12Device10::CreateCommittedResource3", create_committed_resource3 as *const c_void, Some(&raw mut PX_CREATE_COMMITTED_RESOURCE3)),
        (b"ID3D12Device::CreatePlacedResource", create_placed_resource as *const c_void, Some(&raw mut PX_CREATE_PLACED_RESOURCE)),
        (b"ID3D12Device8::CreatePlacedResource1", create_placed_resource1 as *const c_void, Some(&raw mut PX_CREATE_PLACED_RESOURCE1)),
        (b"ID3D12Device10::CreatePlacedResource2", create_placed_resource2 as *const c_void, Some(&raw mut PX_CREATE_PLACED_RESOURCE2)),
        (b"ID3D12Device::CreateReservedResource", create_reserved_resource as *const c_void, Some(&raw mut PX_CREATE_RESERVED_RESOURCE)),
        (b"ID3D12Device4::CreateReservedResource1", create_reserved_resource1 as *const c_void, Some(&raw mut PX_CREATE_RESERVED_RESOURCE1)),
        (b"ID3D12Device10::CreateReservedResource2", create_reserved_resource2 as *const c_void, Some(&raw mut PX_CREATE_RESERVED_RESOURCE2)),
        (b"IDXGIAdapter3::QueryVideoMemoryInfo", video_memory as *const c_void, Some(&raw mut PX_VIDEO_MEMORY)),
        (b"IDXGIAdapter3::SetVideoMemoryReservation", reservation as *const c_void, Some(&raw mut PX_RESERVATION)),
        (b"ID3D12Device::CreateConstantBufferView", create_cbv as *const c_void, None),
        (b"ID3D12Device::CreateShaderResourceView", create_srv as *const c_void, None),
        (b"ID3D12Device::CreateUnorderedAccessView", create_uav as *const c_void, None),
        (b"ID3D12Device::CreateRenderTargetView", create_rtv as *const c_void, None),
        (b"ID3D12Device::CreateDepthStencilView", create_dsv as *const c_void, None),
        (b"ID3D12Device::CreateSampler", create_sampler as *const c_void, None),
        (b"ID3D12Device::CopyDescriptors", copy_descriptors as *const c_void, None),
        (b"ID3D12Device::CopyDescriptorsSimple", copy_descriptors_simple as *const c_void, None),
        (b"ID3D12GraphicsCommandList::OMSetRenderTargets", om_set_render_targets as *const c_void, Some(&raw mut PX_OM_SET_RENDER_TARGETS)),
        (b"ID3D12GraphicsCommandList::ClearDepthStencilView", clear_dsv as *const c_void, Some(&raw mut PX_CLEAR_DSV)),
        (b"ID3D12GraphicsCommandList::ClearRenderTargetView", clear_rtv as *const c_void, Some(&raw mut PX_CLEAR_RTV)),
        (b"ID3D12GraphicsCommandList::ClearUnorderedAccessViewUint", clear_uav_uint as *const c_void, Some(&raw mut PX_CLEAR_UAV_UINT)),
        (b"ID3D12GraphicsCommandList::ClearUnorderedAccessViewFloat", clear_uav_float as *const c_void, Some(&raw mut PX_CLEAR_UAV_FLOAT)),
        (b"ID3D12GraphicsCommandList4::BeginRenderPass", begin_render_pass as *const c_void, Some(&raw mut PX_BEGIN_RENDER_PASS)),
        (b"ID3D12Object::GetPrivateData", get_private_data as *const c_void, None),
        (b"ID3D12Object::SetPrivateData", set_private_data as *const c_void, None),
        (b"ID3D12Object::SetPrivateDataInterface", set_private_data_interface as *const c_void, None),
        (b"IDXGIObject::GetPrivateData", get_private_data as *const c_void, None),
        (b"IDXGIObject::SetPrivateData", set_private_data as *const c_void, None),
        (b"IDXGIObject::SetPrivateDataInterface", set_private_data_interface as *const c_void, None),
        (b"ID3D11Device::GetPrivateData", get_private_data as *const c_void, None),
        (b"ID3D11Device::SetPrivateData", set_private_data as *const c_void, None),
        (b"ID3D11Device::SetPrivateDataInterface", set_private_data_interface as *const c_void, None),
        (b"ID3D11DeviceChild::GetPrivateData", get_private_data as *const c_void, None),
        (b"ID3D11DeviceChild::SetPrivateData", set_private_data as *const c_void, None),
        (b"ID3D11DeviceChild::SetPrivateDataInterface", set_private_data_interface as *const c_void, None),
        (b"ID3D10Device::GetPrivateData", get_private_data as *const c_void, None),
        (b"ID3D10Device::SetPrivateData", set_private_data as *const c_void, None),
        (b"ID3D10Device::SetPrivateDataInterface", set_private_data_interface as *const c_void, None),
        (b"ID3D10DeviceChild::GetPrivateData", get_private_data as *const c_void, None),
        (b"ID3D10DeviceChild::SetPrivateData", set_private_data as *const c_void, None),
        (b"ID3D10DeviceChild::SetPrivateDataInterface", set_private_data_interface as *const c_void, None),
        (b"ID3D11Multithread::Enter", mt_enter as *const c_void, None),
        (b"ID3D11Multithread::Leave", mt_leave as *const c_void, None),
        (b"IDXGISwapChain2::SetMaximumFrameLatency", set_latency as *const c_void, Some(&raw mut PX_SET_LATENCY)),
        (b"IDXGISwapChain1::GetRestrictToOutput", restrict_to_output as *const c_void, None),
        (b"IDXGISwapChain1::SetBackgroundColor", set_background as *const c_void, None),
        (b"IDXGISwapChain1::GetBackgroundColor", get_background as *const c_void, None),
        (b"IDXGISwapChain1::SetRotation", set_rotation as *const c_void, None),
        (b"IDXGISwapChain1::GetRotation", get_rotation as *const c_void, None),
        (b"IDXGISwapChain2::SetSourceSize", set_source_size as *const c_void, None),
        (b"IDXGISwapChain2::GetSourceSize", get_source_size as *const c_void, None),
        (b"ID3D12GraphicsCommandList7::Barrier", barrier as *const c_void, None),
        (b"ID3D12Device5::EnumerateMetaCommands", meta_commands as *const c_void, None),
        (b"ID3D12Device5::EnumerateMetaCommandParameters", meta_command_parameters as *const c_void, None),
        (b"ID3D12Device::CheckFeatureSupport", check_feature as *const c_void, None),
        (b"ID3D11Device::CreateBuffer", create_buffer11 as *const c_void, None),
        (b"ID3D11Device::CreateTexture1D", create_tex1d11 as *const c_void, None),
        (b"ID3D11Device::CreateTexture2D", create_tex2d11 as *const c_void, None),
        (b"ID3D11Device::CreateTexture3D", create_tex3d11 as *const c_void, None),
        (b"ID3D11Device3::CreateTexture2D1", create_tex2d1_11 as *const c_void, None),
        (b"ID3D11Device3::CreateTexture3D1", create_tex3d1_11 as *const c_void, None),
        (b"ID3D10Device::CreateBuffer", create_buffer10 as *const c_void, None),
        (b"ID3D10Device::CreateTexture1D", create_tex1d10 as *const c_void, None),
        (b"ID3D10Device::CreateTexture2D", create_tex2d10 as *const c_void, None),
        (b"ID3D10Device::CreateTexture3D", create_tex3d10 as *const c_void, None),
        (b"ID3D11DeviceContext::UpdateSubresource", update11 as *const c_void, None),
        (b"ID3D11DeviceContext1::UpdateSubresource1", update1_11 as *const c_void, None),
        (b"ID3D10Device::UpdateSubresource", update10 as *const c_void, None),
        (b"ID3D11DeviceContext::Map", map11 as *const c_void, None),
        (b"ID3D11DeviceContext::Unmap", unmap11 as *const c_void, Some(&raw mut PX_UNMAP11)),
        (b"ID3D11DeviceContext::FinishCommandList", finish_list as *const c_void, Some(&raw mut PX_FINISH)),
        (b"ID3D11DeviceContext::ExecuteCommandList", execute_list as *const c_void, Some(&raw mut PX_EXECUTE)),
        (b"ID3D10Buffer::Map", map10_buffer as *const c_void, None),
        (b"ID3D10Texture1D::Map", map10_tex1d as *const c_void, None),
        (b"ID3D10Texture2D::Map", map10_tex2d as *const c_void, None),
        (b"ID3D10Texture3D::Map", map10_tex3d as *const c_void, None),
        (b"ID3D11DeviceContext::OMSetRenderTargetsAndUnorderedAccessViews", om_uav as *const c_void, Some(&raw mut PX_OM_UAV)),
        (b"ID3D12Device2::CreatePipelineState", create_pipeline_state as *const c_void, None),
        (b"ID3D12PipelineLibrary1::LoadPipeline", load_pipeline as *const c_void, None),
        (b"ID3D12Device::CreateFence", create_fence as *const c_void, None),
        (b"ID3D12Fence::GetCompletedValue", completed_value as *const c_void, None),
        (b"ID3D12Fence::Signal", fence_signal as *const c_void, None),
        (b"ID3D12Fence::SetEventOnCompletion", set_event as *const c_void, None),
        (b"ID3D12Device1::SetEventOnMultipleFenceCompletion", set_event_multiple as *const c_void, None),
        (b"ID3D12Device::CreateSharedHandle", create_shared_handle as *const c_void, None),
        (b"ID3D12Device::OpenSharedHandle", open_shared_handle as *const c_void, None),
        (b"ID3D12Resource::Map", map as *const c_void, None),
        (b"ID3D12Object::SetName", set_name as *const c_void, None),
        (b"ID3D10Blob::GetBufferPointer", blob_pointer as *const c_void, None),
        (b"ID3D10Blob::GetBufferSize", blob_size as *const c_void, None),
    ];
    for &(entry_name, func, next_slot) in table {
        if entry_name == s {
            if let Some(slot) = next_slot {
                unsafe { *slot = fallback };
            }
            return func;
        }
    }
    fallback
}

// ---- DXGIGetDebugInterface1 Wrapper & DllMain ----

static NVEXT_ONCE: Once = Once::new();

#[cfg(windows)]
fn nvext_registry() {
    use super::win32::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY_LOCAL_MACHINE,
        KEY_ALL_ACCESS, REG_DWORD, REG_SZ,
    };
    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(core::iter::once(0)).collect()
    }
    let sub1 = w("SOFTWARE\\NVIDIA Corporation\\Global");
    let sub2 = w("SYSTEM\\ControlSet001\\Services\\nvlddmkm");
    let sub3 = w("SOFTWARE\\NVIDIA Corporation\\Global\\NGXCore");
    let name1 = w("{41FCC608-8496-4DEF-B43E-7D9BD675A6FF}");
    let name2 = w("FullPath");
    let value3 = w("C:\\Windows\\System32");

    let mut key1 = ptr::null_mut();
    let mut key2 = ptr::null_mut();
    let mut key3 = ptr::null_mut();
    let ok = unsafe {
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, sub1.as_ptr(), 0, ptr::null_mut(), 0, KEY_ALL_ACCESS, ptr::null_mut(), &raw mut key1, ptr::null_mut()) == 0
            && RegCreateKeyExW(HKEY_LOCAL_MACHINE, sub2.as_ptr(), 0, ptr::null_mut(), 0, KEY_ALL_ACCESS, ptr::null_mut(), &raw mut key2, ptr::null_mut()) == 0
            && RegCreateKeyExW(HKEY_LOCAL_MACHINE, sub3.as_ptr(), 0, ptr::null_mut(), 0, KEY_ALL_ACCESS, ptr::null_mut(), &raw mut key3, ptr::null_mut()) == 0
    };
    if ok {
        if std::env::var("DXMT_ENABLE_NVEXT").as_deref() == Ok("1") {
            let one = 1u32.to_ne_bytes();
            let val_bytes = unsafe {
                core::slice::from_raw_parts(value3.as_ptr().cast::<u8>(), value3.len() * 2)
            };
            unsafe {
                RegSetValueExW(key1, name1.as_ptr(), 0, REG_DWORD, one.as_ptr(), 4);
                RegSetValueExW(key2, name1.as_ptr(), 0, REG_DWORD, one.as_ptr(), 4);
                RegSetValueExW(key3, name2.as_ptr(), 0, REG_SZ, val_bytes.as_ptr(), val_bytes.len() as u32);
            }
        } else {
            unsafe {
                RegDeleteValueW(key1, name1.as_ptr());
                RegDeleteValueW(key2, name1.as_ptr());
                RegDeleteValueW(key3, name2.as_ptr());
            }
        }
    }
    unsafe {
        if !key1.is_null() {
            RegCloseKey(key1);
        }
        if !key2.is_null() {
            RegCloseKey(key2);
        }
        if !key3.is_null() {
            RegCloseKey(key3);
        }
    }
}

#[cfg(not(windows))]
fn nvext_registry() {}

/// Wrapped `DXGIGetDebugInterface1` DLL export.
///
/// # Safety
/// Must match DXGI `DXGIGetDebugInterface1` C ABI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DXGIGetDebugInterface1(
    flags: u32,
    iid: *const MnGuid,
    debug: *mut *mut c_void,
) -> i32 {
    if !iid.is_null() && unsafe { ptr::read_unaligned(iid) } == NVEXT_GUID {
        NVEXT_ONCE.call_once(nvext_registry);
    }
    unsafe { mn_px_DXGIGetDebugInterface1(flags, iid.cast(), debug.cast()) }
}

/// Windows DLL entrypoint for `mnd3d.dll`.
///
/// # Safety
/// Standard `DllMain` OS contract.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    _hinst: *mut c_void,
    reason: u32,
    _reserved: *mut c_void,
) -> i32 {
    if reason == 1 {
        init_proxy_core();
        NVEXT_ONCE.call_once(nvext_registry);
    }
    1
}

/// Retains every generated/hooked COM export symbol when building staticlibs/loopback dylibs.
pub fn keep_hook_exports() {
    #[cfg(has_proxies)]
    super::proxies::keep_exports();
    let hooks: [*const (); 8] = [
        DXGIGetDebugInterface1 as *const (),
        D3D11CreateDeviceAndSwapChain as *const (),
        mn_d3d_special as *const (),
        mn_d3d_unhandled as *const (),
        mn_d3d_call as *const (),
        mn_px_QueryInterface as *const (),
        mn_px_AddRef as *const (),
        mn_px_Release as *const (),
    ];
    core::hint::black_box(hooks);
}
