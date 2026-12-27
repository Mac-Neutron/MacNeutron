//! Guest-side Direct3D proxy core (`proxy.cpp` stateful runtime).
//!
//! All state previously held in `vm/d3d/guest/proxy.cpp` lives here behind
//! `#[cfg(any(test, feature = "proxy"))]`, keeping `mn-d3d-guest` default builds
//! free of proxy globals and symbols.

use core::ffi::{c_char, c_void, CStr};
use core::mem::{align_of, offset_of, size_of};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
#[cfg(any(not(feature = "proxy"), test))]
use std::sync::RwLock;
use std::time::Instant;

pub mod barriers;
pub mod cache;
pub mod descriptors;
#[cfg(all(not(test), feature = "proxy"))]
#[allow(non_snake_case)]
pub mod hooks;
#[cfg(all(not(test), feature = "proxy"))]
pub mod pacing;
pub mod pieces;
pub mod private_data;
#[cfg(all(not(test), feature = "proxy", has_proxies))]
#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code,
    unused_imports,
    unused_variables
)]
pub mod proxies {
    include!(env!("MN_D3D_PROXIES_RS"));
}
pub mod registry;
#[cfg(all(not(test), feature = "proxy"))]
pub mod shared_fence;
#[cfg(all(not(test), feature = "proxy"))]
pub mod win32;
#[cfg(all(not(test), feature = "proxy"))]
pub mod wsi_bridge;

#[cfg(all(not(test), feature = "proxy"))]
pub use hooks::{
    mn_d3d_call, mn_d3d_hr, mn_d3d_record, mn_d3d_special, mn_d3d_unhandled, mn_in,
    mn_px_AddRef, mn_px_QueryInterface, mn_px_Release,
};
#[cfg(all(not(test), feature = "proxy"))]
pub use registry::{mn_proxy_known, mn_proxy_out};

#[cfg(all(not(test), feature = "proxy", not(has_proxies)))]
#[allow(non_camel_case_types, non_snake_case, dead_code)]
pub(crate) mod proxies_fallback {
    use core::ffi::c_void;
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MnCpuDescriptorHandle {
        pub ptr: usize,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MnGpuDescriptorHandle {
        pub ptr: u64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MnAligned8<const N: usize>(pub [u8; N]);
    macro_rules! p_struct {
        ($name:ident { $($f:ident : $t:ty),* $(,)? }) => {
            #[repr(C)]
            pub struct $name {
                pub self_: u64,
                pub ret: u64,
                $(pub $f: $t,)*
                pub aux: [u64; 2],
            }
        };
    }
    p_struct!(mn_d3d_p_ID3D12Resource_Map { sub_resource: u32, read_range: u64, data: u64 });
    p_struct!(mn_d3d_p_ID3D12Device_CreateCommandList { node_mask: u32, r#type: u32, command_allocator: u64, initial_pipeline_state: u64, riid: u64, command_list: u64, command_list_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D12GraphicsCommandList_Close {});
    p_struct!(mn_d3d_p_ID3D12GraphicsCommandList_Reset { allocator: u64, initial_state: u64 });
    p_struct!(mn_d3d_p_ID3D12CommandAllocator_Reset {});
    p_struct!(mn_d3d_p_IMTLD3D12CommandListExt_TemporalUpscale { pScaler: u64, pDesc: u64 });
    p_struct!(mn_d3d_p_ID3D12Device_CreateFence { initial_value: u64, flags: u32, riid: u64, fence: u64, fence_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D12Fence_GetCompletedValue {});
    p_struct!(mn_d3d_p_ID3D12Fence_Signal { value: u64 });
    p_struct!(mn_d3d_p_ID3D12Fence_SetEventOnCompletion { value: u64, event: u64 });
    p_struct!(mn_d3d_p_ID3D12Device1_SetEventOnMultipleFenceCompletion { fences: u64, values: u64, fence_count: u32, flags: u32, event: u64 });
    p_struct!(mn_d3d_p_ID3D11Device5_CreateFence { initial_value: u64, flags: u32, iid: u64, fence: u64, fence_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11Fence_GetCompletedValue {});
    p_struct!(mn_d3d_p_ID3D11Fence_SetEventOnCompletion { value: u64, event: u64 });
    p_struct!(mn_d3d_p_ID3D11DeviceContext3_Flush1 { r#type: u32, event: u64 });
    p_struct!(mn_d3d_p_ID3D11Device_CreateBuffer { pDesc: u64, pInitialData: u64, ppBuffer: u64, ppBuffer_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11Device_CreateTexture1D { pDesc: u64, pInitialData: u64, ppTexture1D: u64, ppTexture1D_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11Device_CreateTexture2D { pDesc: u64, pInitialData: u64, ppTexture2D: u64, ppTexture2D_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11Device_CreateTexture3D { pDesc: u64, pInitialData: u64, ppTexture3D: u64, ppTexture3D_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11Device3_CreateTexture2D1 { desc: u64, initial_data: u64, texture: u64, texture_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11Device3_CreateTexture3D1 { desc: u64, initial_data: u64, texture: u64, texture_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D10Device_CreateBuffer { pDesc: u64, pInitialData: u64, ppBuffer: u64, ppBuffer_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D10Device_CreateTexture1D { pDesc: u64, pInitialData: u64, ppTexture1D: u64, ppTexture1D_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D10Device_CreateTexture2D { pDesc: u64, pInitialData: u64, ppTexture2D: u64, ppTexture2D_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D10Device_CreateTexture3D { pDesc: u64, pInitialData: u64, ppTexture3D: u64, ppTexture3D_ifaces: [u64; 9] });
    p_struct!(mn_d3d_p_ID3D11DeviceContext_UpdateSubresource { pDstResource: u64, DstSubresource: u32, pDstBox: u64, pSrcData: u64, SrcRowPitch: u32, SrcDepthPitch: u32 });
    p_struct!(mn_d3d_p_ID3D11DeviceContext1_UpdateSubresource1 { pDstResource: u64, DstSubresource: u32, pDstBox: u64, pSrcData: u64, SrcRowPitch: u32, SrcDepthPitch: u32, CopyFlags: u32 });
    p_struct!(mn_d3d_p_ID3D10Device_UpdateSubresource { pDstResource: u64, DstSubresource: u32, pDstBox: u64, pSrcData: u64, SrcRowPitch: u32, SrcDepthPitch: u32 });
    p_struct!(mn_d3d_p_ID3D11DeviceContext_Map { pResource: u64, Subresource: u32, MapType: u32, MapFlags: u32, pMappedResource: u64 });
    p_struct!(mn_d3d_p_ID3D10Buffer_Map { MapType: u32, MapFlags: u32, ppData: u64 });
    p_struct!(mn_d3d_p_ID3D10Texture1D_Map { Subresource: u32, MapType: u32, MapFlags: u32, ppData: u64 });
    p_struct!(mn_d3d_p_ID3D10Texture2D_Map { Subresource: u32, MapType: u32, MapFlags: u32, pMappedTex2D: u64 });
    p_struct!(mn_d3d_p_ID3D10Texture3D_Map { Subresource: u32, MapType: u32, MapFlags: u32, pMappedTex3D: u64 });
    p_struct!(mn_d3d_p_ID3D12Device_CreateConstantBufferView { desc: u64, descriptor: MnAligned8<8> });
    p_struct!(mn_d3d_p_ID3D12Device_CreateShaderResourceView { resource: u64, desc: u64, descriptor: MnAligned8<8> });
    p_struct!(mn_d3d_p_ID3D12Device_CreateUnorderedAccessView { resource: u64, counter_resource: u64, desc: u64, descriptor: MnAligned8<8> });
    p_struct!(mn_d3d_p_ID3D12Device_CreateRenderTargetView { resource: u64, desc: u64, descriptor: MnAligned8<8> });
    p_struct!(mn_d3d_p_ID3D12Device_CreateDepthStencilView { resource: u64, desc: u64, descriptor: MnAligned8<8> });
    p_struct!(mn_d3d_p_ID3D12Device_CreateSampler { desc: u64, descriptor: MnAligned8<8> });
    pub unsafe extern "system" fn mn_px_DXGIGetDebugInterface1(
        _flags: u32,
        _iid: *const c_void,
        _debug: *mut *mut c_void,
    ) -> i32 {
        super::E_NOTIMPL
    }
    pub unsafe extern "system" fn mn_px_D3D11CreateDeviceAndSwapChain(
        _adapter: *mut c_void,
        _driver_type: u32,
        _swrast: *mut c_void,
        _flags: u32,
        _feature_levels: *mut u32,
        _levels: u32,
        _sdk_version: u32,
        _swapchain_desc: *mut c_void,
        _swapchain: *mut *mut c_void,
        _device: *mut *mut c_void,
        _obtained_feature_level: *mut u32,
        _immediate_context: *mut *mut c_void,
    ) -> i32 {
        super::E_NOTIMPL
    }
}

pub const MN_PROXY_MAGIC: u32 = 0x4433_444e;
pub const MN_D3D_MASK_WORDS: usize = 4;
pub const MAX_IFACES: usize = MN_D3D_MASK_WORDS * 64;

pub const MN_D3D_ARG_HANDOFF: u32 = 1;
pub const MN_D3D_ARG_SYNC: u32 = 2;
pub const MN_D3D_ARG_ASYNC: u32 = 4;

pub const MN_D3D_OP_RELEASE: u32 = 0;
pub const MN_D3D_OP_TRACE: u32 = 3;
pub const MN_D3D_OP_QUERY: u32 = 4;
pub const MN_D3D_OP_BLOB: u32 = 5;
pub const MN_D3D_OP_LISTEN: u32 = 6;
pub const MN_D3D_OP_WINDOW: u32 = 7;
pub const MN_D3D_OP_DISPLAYS: u32 = 8;
pub const MN_D3D_OP_ACTIONS: u32 = 9;
pub const MN_D3D_OP_DRAWABLES: u32 = 10;
pub const MN_D3D_OP_SHOWN: u32 = 11;

pub const MN_D3D_ACTION_SAVE: u32 = 1;
pub const MN_D3D_ACTION_SET_MODE: u32 = 2;
pub const MN_D3D_ACTION_ENTER: u32 = 3;
pub const MN_D3D_ACTION_LEAVE: u32 = 4;
pub const MN_D3D_ACTION_RESTORE_MODE: u32 = 5;
pub const MN_D3D_ACTION_RESIZE: u32 = 6;
pub const MN_D3D_ACTION_UPDATE_FULLSCREEN: u32 = 7;
pub const MN_D3D_ACTION_MINIMIZE: u32 = 8;

pub const S_OK: i32 = 0;
pub const S_FALSE: i32 = 1;
pub const E_POINTER: i32 = 0x8000_4003u32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
pub const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
pub const E_FAIL: i32 = 0x8000_4005u32 as i32;
pub const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
pub const E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;

pub const DXGI_ERROR_INVALID_CALL: i32 = 0x887A_0001u32 as i32;
pub const DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002u32 as i32;
pub const DXGI_ERROR_MORE_DATA: i32 = 0x887A_0003u32 as i32;
pub const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
pub const DXGI_ERROR_WAS_STILL_DRAWING: i32 = 0x887A_000Au32 as i32;
pub const DXGI_STATUS_OCCLUDED: i32 = 0x087A_0001i32;

pub const DXGI_PRESENT_TEST: u32 = 0x0000_0001;
pub const DXGI_MAX_SWAP_CHAIN_BUFFERS: usize = 16;

/// Win32 `GUID` / `IID` representation (`#[repr(C)]`, 16 bytes, 4-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MnGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

pub static UNKNOWN_IID: MnGuid = MnGuid {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

pub static PROXY_IID: MnGuid = MnGuid {
    data1: 0x28fe_10af,
    data2: 0xdb41,
    data3: 0x4740,
    data4: [0x8b, 0x45, 0xb8, 0xff, 0x72, 0x4d, 0xe2, 0x12],
};

pub static DEBUG_NAME_GUID: MnGuid = MnGuid {
    data1: 0x4cca_5fd8,
    data2: 0x921f,
    data3: 0x42c8,
    data4: [0x85, 0x66, 0x70, 0xca, 0xf2, 0xa9, 0xb7, 0x41],
};

/// Guest proxy header matching `struct mn_proxy` in `proxy.h` and `mn_d3d_proxy_hdr` in `mn_d3d.h`.
#[repr(C)]
pub struct MnProxy {
    pub vtbl: *const *const c_void,
    pub magic: u32,
    pub iface: i32,
    pub handle: u64,
    pub obj: *mut c_void,
}

/// C/C++ callbacks provided by the thin `proxy.cpp` COM/Win32 shell.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MnProxyCallbacks {
    pub iface_count: Option<unsafe extern "C" fn() -> i32>,
    pub iface_base: Option<unsafe extern "C" fn(iface: i32) -> i32>,
    pub iface_of_iid: Option<unsafe extern "C" fn(iid: *const c_void) -> i32>,
    pub iface_name: Option<unsafe extern "C" fn(iface: i32) -> *const c_char>,
    pub vtable_of: Option<unsafe extern "C" fn(derived_iface: i32) -> *const *const c_void>,
    pub d3d_call: Option<unsafe extern "C" fn(id: u32, flags: u32, params: *mut c_void) -> i32>,
    pub com_addref: Option<unsafe extern "C" fn(iface_ptr: *mut c_void) -> u32>,
    pub com_release: Option<unsafe extern "C" fn(iface_ptr: *mut c_void) -> u32>,
    pub end_pacing: Option<unsafe extern "C" fn(pacing: *mut c_void)>,
    pub free_wsi_saved: Option<unsafe extern "C" fn(wsi_saved: *mut c_void)>,
}

/// Mirror of `struct mn_d3d_query` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dQuery {
    pub handle: u64,
    pub iid: [u8; 16],
    pub out: u64,
}

/// Mirror of `struct mn_d3d_query_reply` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dQueryReply {
    pub hr: i32,
    pub pad: i32,
    pub ifaces: [u64; 2 * MN_D3D_MASK_WORDS + 1],
}

/// Mirror of `struct mn_d3d_query_args` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dQueryArgs {
    pub handle: u64,
    pub iid: [u8; 16],
    pub out: u64,
    pub hr: i32,
    pub pad: i32,
    pub ifaces: [u64; 2 * MN_D3D_MASK_WORDS + 1],
}

/// Mirror of `struct mn_d3d_blob_args` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dBlobArgs {
    pub handle: u64,
    pub dst: u64,
    pub cap: u64,
    pub size: u64,
}

/// Mirror of `struct mn_d3d_window` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dWindow {
    pub hwnd: u64,
    pub monitor: u64,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
    pub x: i32,
    pub y: i32,
    pub monitor_width: u32,
    pub monitor_height: u32,
    pub pad: u32,
}

/// Mirror of `struct mn_d3d_sub` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dSub {
    pub offset: u32,
    pub pitch: u32,
    pub slice: u32,
    pub size: u32,
}

/// Mirror of `struct mn_d3d_action` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dAction {
    pub kind: u32,
    pub arg: u32,
    pub hwnd: u64,
    pub monitor: u64,
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub bits_per_pixel: u32,
    pub interlaced: u32,
}

/// Mirror of `struct mn_d3d_actions_args` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dActionsArgs {
    pub data: u64,
    pub cap: u32,
    pub len: u32,
}

/// Mirror of `struct mn_d3d_display` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dDisplay {
    pub monitor: u64,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub name: [u16; 32],
    pub modes: u32,
    pub pad: u32,
}

/// Mirror of `struct mn_d3d_mode` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dMode {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
}

/// Mirror of `struct mn_d3d_displays_args` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dDisplaysArgs {
    pub data: u64,
    pub len: u32,
    pub pad: u32,
}

/// Mirror of `struct mn_d3d_blob` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dBlob {
    pub handle: u64,
    pub offset: u64,
    pub len: u64,
}

/// Mirror of `struct mn_d3d_notify` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dNotify {
    pub queue_blob: u64,
    pub mirror_blob: u64,
    pub mirror_len: u64,
}

/// Mirror of `struct mn_d3d_arena` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dArena {
    pub blob_id: u64,
    pub offset: u64,
    pub len: u64,
}

/// Mirror of `struct mn_d3d_args` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dArgs {
    pub id: u32,
    pub flags: u32,
    pub params: u64,
}

/// Mirror of `struct mn_d3d_piece` in `mn_d3d.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dPiece {
    pub id: u64,
    pub blob: u64,
    pub offset: u64,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

const _: () = {
    assert!(size_of::<MnGuid>() == 16);
    assert!(align_of::<MnGuid>() == 4);

    assert!(size_of::<MnProxy>() == 32);
    assert!(align_of::<MnProxy>() == 8);
    assert!(offset_of!(MnProxy, magic) == size_of::<*const ()>());
    assert!(offset_of!(MnProxy, handle) == 16);
    assert!(offset_of!(MnProxy, obj) == 24);

    assert!(size_of::<MnD3dQuery>() == 32);
    assert!(offset_of!(MnD3dQuery, out) == 24);
    assert!(size_of::<MnD3dQueryReply>() == 80);
    assert!(offset_of!(MnD3dQueryReply, ifaces) == 8);
    assert!(size_of::<MnD3dQueryArgs>() == 112);
    assert!(offset_of!(MnD3dQueryArgs, out) == 24);
    assert!(offset_of!(MnD3dQueryArgs, hr) == 32);
    assert!(offset_of!(MnD3dQueryArgs, ifaces) == 40);

    assert!(size_of::<MnD3dBlobArgs>() == 32);
    assert!(offset_of!(MnD3dBlobArgs, size) == 24);
    assert!(size_of::<MnD3dWindow>() == 48);
    assert!(offset_of!(MnD3dWindow, monitor_height) == 40);
    assert!(size_of::<MnD3dSub>() == 16);
    assert!(size_of::<MnD3dAction>() == 48);
    assert!(offset_of!(MnD3dAction, monitor) == 16);
    assert!(size_of::<MnD3dActionsArgs>() == 16);
    assert!(offset_of!(MnD3dActionsArgs, len) == 12);
    assert!(size_of::<MnD3dDisplay>() == 96);
    assert!(offset_of!(MnD3dDisplay, modes) == 88);
    assert!(size_of::<MnD3dMode>() == 16);
    assert!(size_of::<MnD3dDisplaysArgs>() == 16);
    assert!(size_of::<MnD3dBlob>() == 24);
    assert!(size_of::<MnD3dNotify>() == 24);
    assert!(size_of::<MnD3dArena>() == 24);
    assert!(size_of::<MnD3dArgs>() == 16);
    assert!(size_of::<MnD3dPiece>() == 32);
    assert!(offset_of!(MnD3dPiece, depth_pitch) == 28);
};

#[repr(transparent)]
pub(crate) struct SendPtr<T>(pub *mut T);

impl<T> Clone for SendPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for SendPtr<T> {}

// SAFETY: Pointers stored in `MnObj` / `OBJS` represent thread-safe COM/proxy handles
// managed under explicit mutexes or atomic reference counts.
unsafe impl<T> Send for SendPtr<T> {}
// SAFETY: Shared access only occurs under synchronization or immutable lifetime invariants.
unsafe impl<T> Sync for SendPtr<T> {}

#[cfg(any(not(feature = "proxy"), test))]
static CALLBACKS: RwLock<MnProxyCallbacks> = RwLock::new(MnProxyCallbacks {
    iface_count: None,
    iface_base: None,
    iface_of_iid: None,
    iface_name: None,
    vtable_of: None,
    d3d_call: None,
    com_addref: None,
    com_release: None,
    end_pacing: None,
    free_wsi_saved: None,
});

static DEVICE_REMOVED: AtomicBool = AtomicBool::new(false);

const SAID_WORDS: usize = 32; // Covers 2048 call IDs (`MN_D3D_CALLS` is 944).
static SAID: [AtomicU64; SAID_WORDS] = [const { AtomicU64::new(0) }; SAID_WORDS];

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn callbacks() -> MnProxyCallbacks {
    *CALLBACKS.read().unwrap_or_else(|e| e.into_inner())
}

#[inline]
pub(crate) fn has_bit(mask: &[u64; MN_D3D_MASK_WORDS], k: i32) -> bool {
    if k < 0 {
        return false;
    }
    let idx = k as usize;
    let word = idx / 64;
    if word >= MN_D3D_MASK_WORDS {
        return false;
    }
    ((mask[word] >> (idx % 64)) & 1) != 0
}

#[inline]
pub(crate) fn set_bit(mask: &mut [u64; MN_D3D_MASK_WORDS], k: i32) {
    if k < 0 {
        return;
    }
    let idx = k as usize;
    let word = idx / 64;
    if word < MN_D3D_MASK_WORDS {
        mask[word] |= 1u64 << (idx % 64);
    }
}

#[inline]
pub(crate) fn clear_bit(mask: &mut [u64; MN_D3D_MASK_WORDS], k: i32) {
    if k < 0 {
        return;
    }
    let idx = k as usize;
    let word = idx / 64;
    if word < MN_D3D_MASK_WORDS {
        mask[word] &= !(1u64 << (idx % 64));
    }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_iface_count() -> i32 {
    hooks::cb_iface_count()
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_iface_count() -> i32 {
    let Some(f) = callbacks().iface_count else {
        return 0;
    };
    // SAFETY: [Category 8 — FFI] Callback is provided by host/C++ shell and returns interface count.
    unsafe { f() }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_iface_base(iface: i32) -> i32 {
    hooks::cb_iface_base(iface)
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_iface_base(iface: i32) -> i32 {
    let Some(f) = callbacks().iface_base else {
        return -1;
    };
    // SAFETY: [Category 8 — FFI] Callback returns base interface index or -1.
    unsafe { f(iface) }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_iface_of_iid(iid: *const c_void) -> i32 {
    if iid.is_null() {
        return -1;
    }
    // SAFETY: [Category 8 — FFI] `iid` is non-null 16-byte IID pointer.
    unsafe { hooks::cb_iface_of_iid(iid) }
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_iface_of_iid(iid: *const c_void) -> i32 {
    if iid.is_null() {
        return -1;
    }
    let Some(f) = callbacks().iface_of_iid else {
        return -1;
    };
    // SAFETY: [Category 8 — FFI] `iid` is non-null 16-byte IID pointer.
    unsafe { f(iid) }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_iface_name(iface: i32) -> &'static str {
    let p = hooks::cb_iface_name(iface);
    if p.is_null() {
        return "?";
    }
    // SAFETY: [Category 10 — Bounds] `hooks::cb_iface_name` returns static NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("?")
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_iface_name(iface: i32) -> &'static str {
    let Some(f) = callbacks().iface_name else {
        return "?";
    };
    // SAFETY: [Category 8 — FFI] Callback returns a static NUL-terminated ASCII name or null.
    let p = unsafe { f(iface) };
    if p.is_null() {
        return "?";
    }
    // SAFETY: [Category 10 — Bounds] Callback guarantees static NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("?")
}

pub(crate) fn find_iface_by_name(target: &str) -> Option<i32> {
    let count = cb_iface_count().min(MAX_IFACES as i32);
    (0..count).find(|&i| cb_iface_name(i) == target)
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_vtable_of(derived_iface: i32) -> *const *const c_void {
    hooks::cb_vtable_of(derived_iface)
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_vtable_of(derived_iface: i32) -> *const *const c_void {
    let Some(f) = callbacks().vtable_of else {
        return core::ptr::null();
    };
    // SAFETY: [Category 8 — FFI] Callback returns static vtable pointer for `derived_iface`.
    unsafe { f(derived_iface) }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_d3d_call(id: u32, flags: u32, params: *mut c_void) -> i32 {
    let handoff = (flags & MN_D3D_ARG_HANDOFF) != 0;
    let ep = if handoff {
        descriptors::begin_global_drain()
    } else {
        0
    };
    // SAFETY: [Category 8 — FFI] External transport invoked with NO proxy/registry locks held.
    let s = unsafe { hooks::call_raw(id, flags, params) };
    if handoff && s == 0 {
        descriptors::end_global_drain(ep);
    }
    if s == DXGI_ERROR_DEVICE_REMOVED {
        DEVICE_REMOVED.store(true, Ordering::Relaxed);
    }
    s
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_d3d_call(id: u32, flags: u32, params: *mut c_void) -> i32 {
    let Some(f) = callbacks().d3d_call else {
        return E_FAIL;
    };
    let handoff = (flags & MN_D3D_ARG_HANDOFF) != 0;
    let ep = if handoff {
        descriptors::begin_global_drain()
    } else {
        0
    };
    // SAFETY: [Category 8 — FFI] External callback invoked with NO proxy/registry locks held.
    let s = unsafe { f(id, flags, params) };
    if handoff && s == 0 {
        descriptors::end_global_drain(ep);
    }
    if s == DXGI_ERROR_DEVICE_REMOVED {
        DEVICE_REMOVED.store(true, Ordering::Relaxed);
    }
    s
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_com_addref(iface_ptr: *mut c_void) -> u32 {
    if iface_ptr.is_null() {
        return 0;
    }
    // SAFETY: [Category 8 — FFI] External COM AddRef invoked outside all locks.
    unsafe { hooks::cb_com_addref(iface_ptr) }
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_com_addref(iface_ptr: *mut c_void) -> u32 {
    if iface_ptr.is_null() {
        return 0;
    }
    let Some(f) = callbacks().com_addref else {
        return 0;
    };
    // SAFETY: [Category 8 — FFI] External COM AddRef invoked outside all locks.
    unsafe { f(iface_ptr) }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_com_release(iface_ptr: *mut c_void) -> u32 {
    if iface_ptr.is_null() {
        return 0;
    }
    // SAFETY: [Category 8 — FFI] External COM Release invoked outside all locks.
    unsafe { hooks::cb_com_release(iface_ptr) }
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_com_release(iface_ptr: *mut c_void) -> u32 {
    if iface_ptr.is_null() {
        return 0;
    }
    let Some(f) = callbacks().com_release else {
        return 0;
    };
    // SAFETY: [Category 8 — FFI] External COM Release invoked outside all locks.
    unsafe { f(iface_ptr) }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_end_pacing(pacing: *mut c_void) {
    if pacing.is_null() {
        return;
    }
    // SAFETY: [Category 8 — FFI] `end_pacing` invoked outside all locks during teardown.
    unsafe { hooks::cb_end_pacing(pacing) };
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_end_pacing(pacing: *mut c_void) {
    if pacing.is_null() {
        return;
    }
    if let Some(f) = callbacks().end_pacing {
        // SAFETY: [Category 8 — FFI] `end_pacing` invoked outside all locks during teardown.
        unsafe { f(pacing) };
    }
}

#[cfg(all(feature = "proxy", not(test)))]
#[inline(always)]
pub(crate) fn cb_free_wsi_saved(wsi_saved: *mut c_void) {
    if wsi_saved.is_null() {
        return;
    }
    hooks::cb_free_wsi_saved(wsi_saved);
}

#[cfg(any(not(feature = "proxy"), test))]
#[inline]
pub(crate) fn cb_free_wsi_saved(wsi_saved: *mut c_void) {
    if wsi_saved.is_null() {
        return;
    }
    if let Some(f) = callbacks().free_wsi_saved {
        // SAFETY: [Category 8 — FFI] `free_wsi_saved` invoked outside all locks during teardown.
        unsafe { f(wsi_saved) };
    }
}

/// Converts a transport/dispatcher status into a COM `HRESULT` (`mn_d3d_hr`).
#[must_use]
pub const fn d3d_hr(status: i32) -> i32 {
    let u = status as u32;
    if (u >> 28) == 0x8 {
        status
    } else if (u >> 28) == 0xC {
        E_INVALIDARG
    } else {
        E_FAIL
    }
}

/// Returns `true` if `MACNEUTRON_VM_D3D_TRACE=1` was set.
#[must_use]
pub fn tracing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("MACNEUTRON_VM_D3D_TRACE").ok().as_deref() == Some("1"))
}

/// Returns monotonic microseconds since first call (always `>= 1`).
#[must_use]
pub fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let origin = START.get_or_init(Instant::now);
    (origin.elapsed().as_micros() as u64).saturating_add(1)
}

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn set_test_device_removed(removed: bool) {
    DEVICE_REMOVED.store(removed, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn reset_said_for_test() {
    for word in &SAID {
        word.store(0, Ordering::Relaxed);
    }
}

/// Registers the C/C++ callbacks used by the proxy core.
///
/// # Safety
/// If `cb` is non-null, it must point to an initialized `MnProxyCallbacks` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_init_callbacks(cb: *const MnProxyCallbacks) {
    #[cfg(any(not(feature = "proxy"), test))]
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `cb` points to a valid `MnProxyCallbacks`.
    if let Some(src) = unsafe { cb.as_ref() } {
        let mut guard = CALLBACKS.write().unwrap_or_else(|e| e.into_inner());
        *guard = *src;
    }
    #[cfg(all(feature = "proxy", not(test)))]
    let _ = cb;
}

/// C ABI wrapper for [`d3d_hr`].
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_hr(status: i32) -> i32 {
    d3d_hr(status)
}

/// Dispatches a D3D call via the registered `d3d_call` callback and updates device-removed state.
///
/// # Safety
/// `params` must be valid for the duration of `id` as required by the D3D dispatcher.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_call(id: u32, flags: u32, params: *mut c_void) -> i32 {
    cb_d3d_call(id, flags, params)
}

/// Logs an unhandled or refused method once and forwards `MN_D3D_OP_TRACE`.
///
/// # Safety
/// If `name` is non-null, it must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_unhandled(id: u32, name: *const c_char, refused: i32) {
    #[cfg(all(not(test), feature = "proxy"))]
    hooks::init_proxy_core();
    let word = (id as usize) / 64;
    let bit = 1u64 << (id % 64);
    if word < SAID_WORDS && (SAID[word].fetch_or(bit, Ordering::SeqCst) & bit) != 0 {
        return;
    }
    let name_str = if name.is_null() {
        "?"
    } else {
        // SAFETY: [Category 10 — Bounds] Caller guarantees `name` is NUL-terminated.
        unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("?")
    };
    if refused != 0 {
        eprintln!("mn-d3d: {name_str} is refused");
    } else {
        eprintln!("mn-d3d: {name_str} has no guest code");
    }
    let mut trace_args = [id, refused as u32];
    cb_d3d_call(MN_D3D_OP_TRACE, 0, trace_args.as_mut_ptr().cast());
}

/// Returns `1` if any D3D call has returned `DXGI_ERROR_DEVICE_REMOVED`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_is_device_removed() -> u8 {
    u8::from(DEVICE_REMOVED.load(Ordering::Relaxed))
}

/// Returns `1` if `MACNEUTRON_VM_D3D_TRACE=1` is active.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_tracing() -> u8 {
    u8::from(tracing())
}

/// Returns monotonic microseconds since first call (always `>= 1`).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_now_us() -> u64 {
    now_us()
}

/// Returns a pointer to the internal proxy marker IID (`PROXY_IID`).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_iid() -> *const c_void {
    core::ptr::from_ref(&PROXY_IID).cast()
}

/// Returns `1` if `object` is non-null and starts with `MN_PROXY_MAGIC`.
///
/// # Safety
/// If `object` is non-null, it must be readable for at least `size_of::<MnProxy>()` (or proxy header).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_is_ours(object: *const c_void) -> u8 {
    if object.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees readable COM object header when non-null.
    let p = unsafe { &*object.cast::<MnProxy>() };
    u8::from(p.magic == MN_PROXY_MAGIC)
}

/// Ensures the linker retains all `proxy` C ABI symbols when feature `proxy` is enabled.
pub fn keep_ffi_exports() {
    let exports: [*const (); 65] = [
        mn_proxy_init_callbacks as *const (),
        mn_proxy_hr as *const (),
        mn_proxy_call as *const (),
        mn_proxy_unhandled as *const (),
        mn_proxy_is_device_removed as *const (),
        mn_proxy_tracing as *const (),
        mn_proxy_now_us as *const (),
        mn_proxy_iid as *const (),
        mn_proxy_is_ours as *const (),
        registry::mn_proxy_out as *const (),
        registry::mn_proxy_known as *const (),
        registry::mn_proxy_query_interface as *const (),
        registry::mn_proxy_add_ref as *const (),
        registry::mn_proxy_release as *const (),
        registry::mn_proxy_handle as *const (),
        registry::mn_proxy_iface as *const (),
        registry::mn_proxy_mt_enter as *const (),
        registry::mn_proxy_mt_leave as *const (),
        registry::mn_proxy_mt_entered as *const (),
        registry::mn_proxy_record as *const (),
        registry::mn_proxy_take_idle_fence as *const (),
        registry::mn_proxy_install_idle_fence as *const (),
        registry::mn_proxy_proxy_for_iface_name as *const (),
        private_data::mn_proxy_get_private_data as *const (),
        private_data::mn_proxy_set_private_data as *const (),
        private_data::mn_proxy_set_private_data_interface as *const (),
        private_data::mn_proxy_set_name_w as *const (),
        descriptors::mn_proxy_descriptor_inc as *const (),
        descriptors::mn_proxy_set_descriptor_inc as *const (),
        descriptors::mn_proxy_heap_start_cached as *const (),
        descriptors::mn_proxy_heap_start_record as *const (),
        descriptors::mn_proxy_call_descriptor_write as *const (),
        descriptors::mn_proxy_copy_descriptors as *const (),
        descriptors::mn_proxy_copy_descriptors_simple as *const (),
        descriptors::mn_proxy_clear_uav_begin as *const (),
        descriptors::mn_proxy_clear_uav_end as *const (),
        pieces::mn_proxy_blob_pointer as *const (),
        pieces::mn_proxy_blob_size as *const (),
        pieces::mn_proxy_pack_subresources as *const (),
        pieces::mn_proxy_free_bytes as *const (),
        pieces::mn_proxy_set_res as *const (),
        pieces::mn_proxy_get_res as *const (),
        pieces::mn_proxy_alloc_of as *const (),
        pieces::mn_proxy_piece_map as *const (),
        pieces::mn_proxy_map11_fallback_note as *const (),
        pieces::mn_proxy_unmap11 as *const (),
        pieces::mn_proxy_finish_list_commit as *const (),
        pieces::mn_proxy_execute_list_invalidate as *const (),
        pieces::mn_proxy_read_stream as *const (),
        pieces::mn_proxy_check_feature as *const (),
        pieces::mn_proxy_meta_commands as *const (),
        pieces::mn_proxy_meta_command_parameters as *const (),
        cache::mn_proxy_note_present as *const (),
        cache::mn_proxy_presents_count as *const (),
        cache::mn_proxy_frequency_get as *const (),
        cache::mn_proxy_frequency_set as *const (),
        cache::mn_proxy_resource_desc_get as *const (),
        cache::mn_proxy_resource_desc_set as *const (),
        cache::mn_proxy_queue_desc_get as *const (),
        cache::mn_proxy_queue_desc_set as *const (),
        cache::mn_proxy_video_memory_get as *const (),
        cache::mn_proxy_video_memory_set as *const (),
        cache::mn_proxy_video_memory_invalidate as *const (),
        cache::mn_proxy_set_mirror as *const (),
        cache::mn_proxy_mirror_load as *const (),
    ];
    core::hint::black_box(exports);
    let cache_exports: [*const (); 30] = [
        cache::mn_proxy_max_unshown_drawables as *const (),
        cache::mn_proxy_record_present_latency as *const (),
        cache::mn_proxy_mirror_store as *const (),
        cache::mn_proxy_set_latency as *const (),
        cache::mn_proxy_get_latency as *const (),
        cache::mn_proxy_set_pace as *const (),
        cache::mn_proxy_get_pace as *const (),
        cache::mn_proxy_take_pace as *const (),
        cache::mn_proxy_bind_window as *const (),
        cache::mn_proxy_window_of as *const (),
        cache::mn_proxy_push_window as *const (),
        cache::mn_proxy_push_displays as *const (),
        cache::mn_proxy_take_actions as *const (),
        cache::mn_proxy_get_wsi_saved as *const (),
        cache::mn_proxy_set_wsi_saved as *const (),
        cache::mn_proxy_set_wsi_saved_ptr as *const (),
        cache::mn_proxy_get_wsi_saved_ptr as *const (),
        cache::mn_proxy_set_background as *const (),
        cache::mn_proxy_get_background as *const (),
        cache::mn_proxy_set_source_size as *const (),
        cache::mn_proxy_get_source_size as *const (),
        cache::mn_proxy_set_buffer_count as *const (),
        cache::mn_proxy_get_buffer_count as *const (),
        cache::mn_proxy_resized as *const (),
        cache::mn_proxy_swapchain_presented as *const (),
        cache::mn_proxy_last_present_count as *const (),
        cache::mn_proxy_current_back_buffer_index as *const (),
        cache::mn_proxy_clear_swapchain_buffers as *const (),
        cache::mn_proxy_take_cached_buffer as *const (),
        cache::mn_proxy_store_cached_buffer as *const (),
    ];
    core::hint::black_box(cache_exports);
    let fs_exports: [*const (); 6] = [
        cache::mn_proxy_invalidate_fullscreen as *const (),
        cache::mn_proxy_get_cached_fullscreen as *const (),
        cache::mn_proxy_update_fullscreen_cache as *const (),
        cache::mn_proxy_resource_desc1_get as *const (),
        cache::mn_proxy_resource_desc1_set as *const (),
        cache::mn_proxy_resource_desc_set_from_create as *const (),
    ];
    core::hint::black_box(fs_exports);
    #[cfg(all(not(test), feature = "proxy"))]
    hooks::keep_hook_exports();
}

#[cfg(test)]
mod tests {
    use super::registry::test_helpers::*;
    use super::*;

    #[test]
    fn unhandled_logs_once_and_call_tracks_device_removed() {
        let _guard = test_lock();
        install_mock_callbacks();
        reset_said_for_test();
        set_test_device_removed(false);

        unsafe {
            mn_proxy_unhandled(19, c"ID3D12Object::SetName".as_ptr(), 0);
            mn_proxy_unhandled(19, c"ID3D12Object::SetName".as_ptr(), 0);
        }
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), 1);
        assert_eq!(LAST_CALL_ID.load(Ordering::Relaxed), MN_D3D_OP_TRACE);

        unsafe extern "C" fn removed_call(_id: u32, _flags: u32, _params: *mut c_void) -> i32 {
            DXGI_ERROR_DEVICE_REMOVED
        }
        let mut cb = callbacks();
        cb.d3d_call = Some(removed_call);
        unsafe { mn_proxy_init_callbacks(&raw const cb) };

        assert_eq!(mn_proxy_is_device_removed(), 0);
        assert_eq!(
            unsafe { mn_proxy_call(100, 0, core::ptr::null_mut()) },
            DXGI_ERROR_DEVICE_REMOVED
        );
        assert_eq!(mn_proxy_is_device_removed(), 1);
        set_test_device_removed(false);
    }

    #[test]
    fn hr_mapping_matches_proxy_cpp() {
        assert_eq!(d3d_hr(0), E_FAIL);
        assert_eq!(d3d_hr(E_NOTIMPL), E_NOTIMPL);
        assert_eq!(d3d_hr(DXGI_ERROR_DEVICE_REMOVED), DXGI_ERROR_DEVICE_REMOVED);
        assert_eq!(d3d_hr(0xC000_000Du32 as i32), E_INVALIDARG);
        assert_eq!(d3d_hr(-22), E_FAIL);
    }

    #[test]
    fn bit_helpers_respect_bounds() {
        let mut mask = [0u64; MN_D3D_MASK_WORDS];
        assert!(!has_bit(&mask, -1));
        assert!(!has_bit(&mask, 256));
        set_bit(&mut mask, 0);
        set_bit(&mut mask, 206);
        assert!(has_bit(&mask, 0));
        assert!(has_bit(&mask, 206));
        clear_bit(&mut mask, 206);
        assert!(!has_bit(&mask, 206));
    }
}
