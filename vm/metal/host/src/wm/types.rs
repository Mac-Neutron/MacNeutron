//! C ABI types, constants, and thunks structs for the winemetal host forwarder.
//!
//! Matches `vm/metal/wm/{calls,handles,marshal,notify,cmdlist,sm50-wire}.h`,
//! `vm/metal/wm/host/dispatch.h`, and `dxmt/src/winemetal/{winemetal,winemetal_thunks,airconv_thunks}.h`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64};

use crate::ring::{MnMark, MN_PAGE, MN_REC_MAX, MN_REPLY_BYTES};

// ---- calls.h ----

pub const MN_WM_SLOTS: usize = 168;
pub const MN_WM_D3D: usize = 155;
pub const MN_WM_STATS: u32 = 0x800;
pub const MN_OP_WM: u32 = 0x1000;

pub type NtStatus = u32;

pub const MN_STATUS_UNSUCCESSFUL: NtStatus = 0xC000_0001;
pub const MN_STATUS_NOT_IMPLEMENTED: NtStatus = 0xC000_0002;
pub const MN_STATUS_NO_MEMORY: NtStatus = 0xC000_0017;
pub const MN_STATUS_INVALID_HANDLE: NtStatus = 0xC000_0008;
pub const MN_STATUS_INVALID_PARAMETER: NtStatus = 0xC000_000D;
pub const MN_STATUS_BUFFER_TOO_SMALL: NtStatus = 0xC000_0023;
pub const MN_STATUS_NOT_SUPPORTED: NtStatus = 0xC000_00BB;

pub const WMF_HANDLE_IN: u8 = 1;
pub const WMF_HANDLE_OUT: u8 = 2;
pub const WMF_IN: u8 = 3;
pub const WMF_OUT: u8 = 4;
pub const WMF_INOUT: u8 = 5;
pub const WMF_STR_IN: u8 = 6;
pub const WMF_VALUE_HANDLE: u8 = 7;
pub const WMF_BLOB_PTR: u8 = 8;
pub const WMF_WSTR_IN: u8 = 9;
pub const WMF_UNION: u8 = 10;

#[cfg(feature = "d3d-loopback")]
pub const MN_WM_GUEST_WCHAR: usize = 4;
#[cfg(not(feature = "d3d-loopback"))]
pub const MN_WM_GUEST_WCHAR: usize = 2;

pub const WMF_ARRAY: u8 = 1;
pub const WMF_DEREF: u8 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmField {
    pub offset: u16,
    pub kind: u8,
    pub hkind: u8,
    pub own: u8,
    pub flags: u8,
    pub size: u32,
    pub count_offset: u16,
    pub count_width: u8,
    pub nested: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmNested {
    pub nfields: u16,
    pub fields: *const MnWmField,
}

// SAFETY: `MnWmNested` points to immutable static descriptor tables.
unsafe impl Sync for MnWmNested {}
// SAFETY: `MnWmNested` points to immutable static descriptor tables.
unsafe impl Send for MnWmNested {}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmUnion {
    pub nvalues: u16,
    pub values: *const u32,
    pub nested: *const u8,
}

// SAFETY: `MnWmUnion` points to immutable static descriptor tables.
unsafe impl Sync for MnWmUnion {}
// SAFETY: `MnWmUnion` points to immutable static descriptor tables.
unsafe impl Send for MnWmUnion {}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmTables {
    pub nested: *const MnWmNested,
    pub unions: *const MnWmUnion,
}

// SAFETY: `MnWmTables` points to immutable static descriptor tables.
unsafe impl Sync for MnWmTables {}
// SAFETY: `MnWmTables` points to immutable static descriptor tables.
unsafe impl Send for MnWmTables {}

pub const MN_WM_QUEUED: u8 = 0;
pub const MN_WM_SYNC: u8 = 1;
pub const MN_WM_REFUSED: u8 = 2;
pub const MN_WM_LOCAL: u8 = 3;
pub const MN_WM_SUBMIT: u8 = 4;

pub const MN_SP_NONE: u8 = 0;
pub const MN_SP_RETAIN: u8 = 1;
pub const MN_SP_RELEASE: u8 = 2;
pub const MN_SP_BUFFER: u8 = 3;
pub const MN_SP_ENCODE: u8 = 4;
pub const MN_SP_REGION: u8 = 5;
pub const MN_SP_UPDATE: u8 = 6;
pub const MN_SP_HEAP: u8 = 7;
pub const MN_SP_RESIDENCY: u8 = 8;
pub const MN_SP_LISTENER: u8 = 9;
pub const MN_SP_PATH: u8 = 10;
pub const MN_SP_SM50: u8 = 11;
pub const MN_SP_ENUMERATE: u8 = 12;
pub const MN_SP_CONSTANTS: u8 = 13;
pub const MN_SP_PRESENT: u8 = 14;
pub const MN_SP_LAYER: u8 = 15;
pub const MN_SP_VIEW: u8 = 16;
pub const MN_SP_D3D: u8 = 17;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmCall {
    pub name: *const c_char,
    pub params_size: u32,
    pub mode: u8,
    pub special: u8,
    pub nfields: u16,
    pub refuse_status: u32,
    pub fields: *const MnWmField,
    pub tables: *const MnWmTables,
}

// SAFETY: `MnWmCall` holds static call-descriptor metadata pointers.
unsafe impl Sync for MnWmCall {}
// SAFETY: `MnWmCall` holds static call-descriptor metadata pointers.
unsafe impl Send for MnWmCall {}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnWmStats {
    pub live: u64,
    pub deferred: u64,
    pub failures: u64,
}

// ---- handles.h ----

pub type MnHandle = u64;

#[inline]
pub const fn mn_h_index(h: MnHandle) -> u32 {
    h as u32
}

#[inline]
pub const fn mn_h_gen(h: MnHandle) -> u32 {
    (h >> 32) as u32
}

pub const MN_H_MAX: u32 = 1 << 20;
pub const MN_H_QUARANTINE: u32 = 65536;
pub const MN_H_WAIT_MS: u64 = 5000;

/// Host handle kind (`enum mn_hkind` in `handles.h`, 32-bit C enum ABI).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnHkind(pub u32);

pub const MN_HK_ANY: MnHkind = MnHkind(0);
pub const MN_HK_OBJC: MnHkind = MnHkind(1);
pub const MN_HK_SM50_SHADER: MnHkind = MnHkind(2);
pub const MN_HK_SM50_BITCODE: MnHkind = MnHkind(3);
pub const MN_HK_SM50_ERROR: MnHkind = MnHkind(4);
pub const MN_HK_LISTENER: MnHkind = MnHkind(5);
pub const MN_HK_HEAP_EMU: MnHkind = MnHkind(6);
pub const MN_HK_POOL: MnHkind = MnHkind(7);
pub const MN_HK_ANY_OBJC: MnHkind = MnHkind(8);
pub const MN_HK_VIEW: MnHkind = MnHkind(9);
pub const MN_HK_ATTACHED_VIEW: MnHkind = MnHkind(10);
pub const MN_HK_D3D: MnHkind = MnHkind(11);

/// Ownership mode (`enum mn_own` in `handles.h`, 32-bit C enum ABI).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnOwn(pub u32);

pub const MN_OWN_PLUS1: MnOwn = MnOwn(0);
pub const MN_OWN_AUTORELEASED: MnOwn = MnOwn(1);
pub const MN_OWN_BORROWED: MnOwn = MnOwn(2);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MnHtRings {
    pub ctx: *mut c_void,
    pub snapshot: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            except: *mut c_void,
            marks: *mut MnMark,
            cap: usize,
        ) -> usize,
    >,
    pub passed:
        Option<unsafe extern "C" fn(ctx: *mut c_void, marks: *const MnMark, n: usize) -> c_int>,
}

// ---- notify.h ----

pub const MN_NOTIFY_SLOTS: usize = 4096;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnNotifyRec {
    pub msg_type: u32,
    pub reserved: u32,
    pub value: u64,
}

#[repr(C, align(64))]
pub struct MnNotify {
    pub head: AtomicU64,
    _pad0: [u8; 56],
    pub tail: AtomicU64,
    _pad1: [u8; 56],
    pub recs: [MnNotifyRec; MN_NOTIFY_SLOTS],
}

pub const MN_NOTIFY_BYTES: usize = size_of::<MnNotify>().div_ceil(MN_PAGE) * MN_PAGE;

pub const MN_NOTIFY_REGION_FREE: u32 = 1;
pub const MN_NOTIFY_EVENT: u32 = 2;
pub const MN_NOTIFY_STOP: u32 = 3;
pub const MN_NOTIFY_SET: u32 = 4;

#[inline]
pub const fn mn_region(blob_id: u64, page: u32) -> u64 {
    (blob_id << 32) | (page as u64)
}

pub const MN_WM_NOTIFY_ATTACH: u32 = 0x801;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnWmNotifyAttach {
    pub blob_id: u64,
    pub listener: u64,
}

// ---- marshal.h ----

pub const MN_RH_NONE: u32 = 0;
pub const MN_RH_INLINE: u32 = 1;
pub const MN_RH_SCRATCH: u32 = 2;
pub const MN_RH_BLOB: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnWmRhdr {
    pub len: u32,
    pub how: u32,
}

pub const MN_WM_SCRATCH_IN: u32 = MN_REC_MAX / 2;
pub const MN_WM_SCRATCH_OUT: usize = MN_REPLY_BYTES / 4;
pub const MN_WM_MAX_OUTS: usize = 4;
pub const MN_WM_MAX_REGIONS: usize = 64;
pub const MN_WM_MAX_HOLDS: usize = 4;

#[repr(C)]
pub struct MnNotifyq {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MnWmCtx {
    pub ctx_id: u32,
    pub ht: *mut super::htable::MnHt,
    pub failures: AtomicU64,
    pub presented: AtomicU64,
    pub notify: AtomicPtr<MnNotifyq>,
    pub d3d_removed: AtomicU32,
    pub refused_said: AtomicU32,
    pub nil_present_logs: AtomicU32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmHold {
    pub hold: *mut c_void,
    pub ptr: *mut u8,
    pub blob: u64,
    pub offset: u64,
    pub len: u64,
    pub region: u64,
    pub taken: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmHregion {
    pub host: *mut u8,
    pub guest: *const u8,
    pub scratch: *mut u8,
    pub len: u32,
    pub kind: u8,
    pub how: u8,
    pub f: *const MnWmField,
}

#[repr(C)]
pub struct MnWmState {
    pub c: *mut MnWmCtx,
    pub ring: *mut c_void,
    pub slot: u32,
    pub call: *const MnWmCall,
    pub sync: c_int,
    pub rec: *const u8,
    pub len: u32,
    pub pos: u32,
    pub p: *mut u8,
    pub status: NtStatus,
    pub nholds: u32,
    pub holds: [MnWmHold; MN_WM_MAX_HOLDS],
    pub prefix_hold: *mut MnWmHold,
    pub data: *mut u8,
    pub data_len: u32,
    pub nregions: u32,
    pub regions: [MnWmHregion; MN_WM_MAX_REGIONS],
    pub out_bytes: u32,
    pub out_kind: [u8; MN_WM_MAX_OUTS],
    pub arena: *mut c_void,
}

// ---- cmdlist.h ----

pub const MN_WM_MAX_NODES: u32 = 65536;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmNode {
    pub size: u16,
    pub nhandles: u8,
    pub handles: [u8; 4],
    pub payload: u8,
    pub count: u8,
    pub count_width: u8,
    pub elem: u8,
}

// ---- loader.h ----

pub type WmUnixFn = unsafe extern "C-unwind" fn(params: *mut c_void) -> NtStatus;

// ---- winemetal.h & winemetal_thunks.h ----

pub type ObjHandle = u64;

pub const WMT_COMMAND_BUFFER_STATUS_NOT_ENQUEUED: u64 = 0;
pub const WMT_COMMAND_BUFFER_STATUS_ENQUEUED: u64 = 1;
pub const WMT_COMMAND_BUFFER_STATUS_COMMITTED: u64 = 2;
pub const WMT_COMMAND_BUFFER_STATUS_SCHEDULED: u64 = 3;
pub const WMT_COMMAND_BUFFER_STATUS_COMPLETED: u64 = 4;
pub const WMT_COMMAND_BUFFER_STATUS_ERROR: u64 = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtMemoryPointer {
    pub ptr: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtConstMemoryPointer {
    pub ptr: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjRet {
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjNoret {
    pub handle: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjObjRet {
    pub handle: ObjHandle,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjUint64ObjRet {
    pub handle: ObjHandle,
    pub arg: u64,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjUint64Ret {
    pub handle: ObjHandle,
    pub ret: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjUint64Noret {
    pub handle: ObjHandle,
    pub arg: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjPtrNoret {
    pub handle: ObjHandle,
    pub arg: WmtMemoryPointer,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjConstptrNoret {
    pub handle: ObjHandle,
    pub arg: WmtConstMemoryPointer,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjCmdNoret {
    pub encoder: ObjHandle,
    pub cmd_head: WmtConstMemoryPointer,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewBuffer {
    pub device: ObjHandle,
    pub info: WmtMemoryPointer,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewHeap {
    pub device: ObjHandle,
    pub info: WmtConstMemoryPointer,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlHeapNewBuffer {
    pub heap: ObjHandle,
    pub info: WmtMemoryPointer,
    pub offset: u64,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlHeapNewTexture {
    pub heap: ObjHandle,
    pub info: WmtMemoryPointer,
    pub offset: u64,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlResidencySetAddAllocations {
    pub set: ObjHandle,
    pub allocations: WmtConstMemoryPointer,
    pub count: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlBufferUpdateContents {
    pub buffer: ObjHandle,
    pub offset: u64,
    pub data: WmtConstMemoryPointer,
    pub length: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtSize {
    pub width: u64,
    pub height: u64,
    pub depth: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtOrigin {
    pub x: u64,
    pub y: u64,
    pub z: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlTextureReplaceRegion {
    pub texture: ObjHandle,
    pub origin: WmtOrigin,
    pub size: WmtSize,
    pub level: u64,
    pub slice: u64,
    pub data: WmtMemoryPointer,
    pub bytes_per_row: u64,
    pub bytes_per_image: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewRenderPso {
    pub device: ObjHandle,
    pub info: WmtConstMemoryPointer,
    pub ret_error: ObjHandle,
    pub ret_pso: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewRenderPsoVertex {
    pub device: ObjHandle,
    pub info: WmtConstMemoryPointer,
    pub vertex: WmtConstMemoryPointer,
    pub ret_error: ObjHandle,
    pub ret_pso: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallWmtAttachMetalView {
    pub hwnd: u64,
    pub device: ObjHandle,
    pub desc: WmtConstMemoryPointer,
    pub out_poll: WmtMemoryPointer,
    pub ret_view: ObjHandle,
    pub ret_layer: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlSharedEventSetEvent {
    pub shared_event: ObjHandle,
    pub event_handle: ObjHandle,
    pub shared_event_listener: ObjHandle,
    pub value: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlSharedEventSetEventAtValues {
    pub shared_event_listener: ObjHandle,
    pub shared_events: WmtConstMemoryPointer,
    pub values: WmtConstMemoryPointer,
    pub count: u32,
    pub needed: u32,
    pub event_handle: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallEnumerate {
    pub enumerable: ObjHandle,
    pub start: u64,
    pub buffer_size: u64,
    pub buffer: WmtMemoryPointer,
    pub ret_read: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlLibraryNewFunctionWithConstants {
    pub library: ObjHandle,
    pub name: WmtConstMemoryPointer,
    pub constants: WmtConstMemoryPointer,
    pub num_constants: u64,
    pub ret: ObjHandle,
    pub ret_error: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlCaptureManagerStartCapture {
    pub capture_manager: ObjHandle,
    pub info: WmtMemoryPointer,
    pub ret: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewBinaryArchive {
    pub device: ObjHandle,
    pub url: WmtConstMemoryPointer,
    pub ret_archive: ObjHandle,
    pub ret_error: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlBinaryArchiveSerialize {
    pub archive: ObjHandle,
    pub url: WmtConstMemoryPointer,
    pub ret_error: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallCacheAllocInit {
    pub path: WmtConstMemoryPointer,
    pub version: u64,
    pub ret_cache: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallSetMetalCachePath {
    pub path: WmtConstMemoryPointer,
    pub ret_success: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtBufferInfo {
    pub length: u64,
    pub options: u64,
    pub memory: WmtMemoryPointer,
    pub gpu_address: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtHeapInfo {
    pub size: u64,
    pub options: u64,
    pub heap_type: u32,
    pub sparse_page_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtLayerProps {
    pub device: ObjHandle,
    pub contents_scale: f64,
    pub drawable_width: f64,
    pub drawable_height: f64,
    pub opaque: bool,
    pub display_sync_enabled: bool,
    pub framebuffer_only: bool,
    pub pixel_format: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtColorAttachmentBlendInfo {
    pub pixel_format: u32,
    pub rgb_blend_operation: u8,
    pub alpha_blend_operation: u8,
    pub src_rgb_blend_factor: u8,
    pub dst_rgb_blend_factor: u8,
    pub src_alpha_blend_factor: u8,
    pub dst_alpha_blend_factor: u8,
    pub write_mask: u8,
    pub blending_enabled: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtRenderPipelineInfo {
    pub colors: [WmtColorAttachmentBlendInfo; 8],
    pub alpha_to_coverage_enabled: bool,
    pub logic_operation_enabled: bool,
    pub logic_operation: u8,
    pub rasterization_enabled: bool,
    pub raster_sample_count: u8,
    pub depth_pixel_format: u32,
    pub stencil_pixel_format: u32,
    pub vertex_function: ObjHandle,
    pub fragment_function: ObjHandle,
    pub immutable_vertex_buffers: u32,
    pub immutable_fragment_buffers: u32,
    pub input_primitive_topology: u32,
    pub tessellation_partition_mode: u8,
    pub max_tessellation_factor: u8,
    pub tessellation_output_winding_order: u8,
    pub tessellation_factor_step: u8,
    pub binary_archive_for_serialization: ObjHandle,
    pub binary_archives_for_lookup: WmtConstMemoryPointer,
    pub num_binary_archives_for_lookup: u8,
    pub fail_on_binary_archive_miss: bool,
    pub support_indirect_command_buffers: bool,
    pub padding: [u8; 5],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtFunctionConstant {
    pub data: WmtConstMemoryPointer,
    pub data_type: u16,
    pub index: u16,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtCaptureInfo {
    pub capture_object: ObjHandle,
    pub output_url: WmtConstMemoryPointer,
    pub destination: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WmtViewport {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
    pub znear: f64,
    pub zfar: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtScissorRect {
    pub x: u64,
    pub y: u64,
    pub width: u64,
    pub height: u64,
}

// ---- airconv_public.h, airconv_thunks.h, sm50-wire.h ----

pub const SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT: u32 = 1;
pub const SM50_SHADER_COMMON: u32 = 2;
pub const SM50_SHADER_PSO_PIXEL_SHADER: u32 = 3;
pub const SM50_SHADER_IA_INPUT_LAYOUT: u32 = 4;
pub const SM50_SHADER_GS_PASS_THROUGH: u32 = 5;
pub const SM50_SHADER_PSO_GEOMETRY_SHADER: u32 = 6;
pub const SM50_SHADER_PSO_TESSELLATOR: u32 = 7;
pub const SM50_SHADER_ROOT_SIGNATURE: u32 = 8;
pub const SM50_SHADER_ROOT_SIGNATURE2: u32 = 9;
pub const SM50_SHADER_D3D9: u32 = 10;
pub const SM50_SHADER_PSO_VERTEX_SHADER: u32 = 11;

pub const MN_SM50_D3D9_VS: usize = 6;
pub const MN_SM50_D3D9_PS: usize = 24;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MtlSm50ShaderArgument {
    pub arg_type: u32,
    pub sm50_binding_slot: u32,
    pub flags: u32,
    pub structure_ptr_offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MtlShaderReflection {
    pub constant_buffer_table_bind_index: u32,
    pub argument_buffer_bind_index: u32,
    pub num_constant_buffers: u32,
    pub num_arguments: u32,
    pub stage_union: [u32; 3],
    pub constant_buffer_slot_mask: u16,
    pub sampler_slot_mask: u16,
    pub uav_slot_mask: u64,
    pub srv_slot_mask_hi: u64,
    pub srv_slot_mask_lo: u64,
    pub num_output_element: u32,
    pub threads_per_patch: u32,
    pub argument_table_qwords: u32,
    pub writes_uav: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50CompiledBitcode {
    pub data: *mut c_void,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50StreamOutputElement {
    pub reg_id: u32,
    pub component: u32,
    pub output_slot: u32,
    pub offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50IaInputElement {
    pub reg: u32,
    pub slot: u32,
    pub aligned_byte_offset: u32,
    pub format: u32,
    pub step_packed: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Initialize {
    pub bytecode: u64,
    pub bytecode_size: u64,
    pub shader: u64,
    pub reflection: u64,
    pub error: u64,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Compile {
    pub shader: u64,
    pub args: u64,
    pub func_name: u64,
    pub bitcode: u64,
    pub error: u64,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Compile2 {
    pub shaders: [u64; 2],
    pub args: u64,
    pub func_name: u64,
    pub bitcode: u64,
    pub error: u64,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50GetCompiledBitcode {
    pub bitcode: u64,
    pub data_out: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50GetErrorMessage {
    pub error: u64,
    pub buffer: u64,
    pub buffer_size: u64,
    pub ret_size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50GetArgumentsInfo {
    pub shader: u64,
    pub constant_buffers: u64,
    pub arguments: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50InitializeParams {
    pub bytecode: *const c_void,
    pub bytecode_size: usize,
    pub shader: *mut *mut c_void,
    pub reflection: *mut c_void,
    pub error: *mut *mut c_void,
    pub ret: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50DestroyParams {
    pub shader: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50CompileParams {
    pub shader: *mut c_void,
    pub args: *mut c_void,
    pub func_name: *const c_char,
    pub bitcode: *mut *mut c_void,
    pub error: *mut *mut c_void,
    pub ret: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50GetCompiledBitcodeParams {
    pub bitcode: *mut c_void,
    pub data_out: *mut Sm50CompiledBitcode,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50DestroyBitcodeParams {
    pub bitcode: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50GetErrorMessageParams {
    pub error: *mut c_void,
    pub buffer: *mut c_char,
    pub buffer_size: usize,
    pub ret_size: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50FreeErrorParams {
    pub error: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sm50GetArgumentsInfoParams {
    pub shader: *mut c_void,
    pub constant_buffers: *mut MtlSm50ShaderArgument,
    pub arguments: *mut MtlSm50ShaderArgument,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Arg {
    pub next: u64,
    pub arg_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50StreamOutput {
    pub next: u64,
    pub arg_type: u32,
    pub num_output_slots: u32,
    pub num_elements: u32,
    pub strides: [u32; 4],
    pub elements: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Common {
    pub next: u64,
    pub arg_type: u32,
    pub metal_version: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Pixel {
    pub next: u64,
    pub arg_type: u32,
    pub sample_mask: u32,
    pub dual_source_blending: bool,
    pub disable_depth_output: bool,
    pub unorm_output_reg_mask: u32,
    pub pixel_formats: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50InputLayout {
    pub next: u64,
    pub arg_type: u32,
    pub index_buffer_format: u32,
    pub slot_mask: u32,
    pub num_elements: u32,
    pub elements: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50GsPassThrough {
    pub next: u64,
    pub arg_type: u32,
    pub data_encoded: u32,
    pub rasterization_disabled: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Geometry {
    pub next: u64,
    pub arg_type: u32,
    pub strip_topology: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Tessellator {
    pub next: u64,
    pub arg_type: u32,
    pub max_potential_tess_factor: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50RootSignature {
    pub next: u64,
    pub arg_type: u32,
    pub bytecode: u64,
    pub bytecode_length: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50D3d9 {
    pub next: u64,
    pub arg_type: u32,
    pub stage: u32,
    pub vs: [u8; MN_SM50_D3D9_VS],
    pub ps: [u8; MN_SM50_D3D9_PS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnSm50Vertex {
    pub next: u64,
    pub arg_type: u32,
    pub live_output_scalars: [u32; 4],
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn abi_layout_checks() {
        assert_eq!(size_of::<MnWmField>(), 16);
        assert_eq!(align_of::<MnWmField>(), 4);
        assert_eq!(size_of::<MnWmNested>(), 16);
        assert_eq!(size_of::<MnWmUnion>(), 24);
        assert_eq!(size_of::<MnWmTables>(), 16);
        assert_eq!(size_of::<MnWmCall>(), 40);
        assert_eq!(size_of::<MnWmStats>(), 24);
        assert_eq!(size_of::<MnHtRings>(), 24);
        assert_eq!(size_of::<MnHkind>(), 4);
        assert_eq!(size_of::<MnOwn>(), 4);

        assert_eq!(size_of::<MnNotifyRec>(), 16);
        assert_eq!(size_of::<MnNotify>(), 65664);
        assert_eq!(align_of::<MnNotify>(), 64);
        assert_eq!(offset_of!(MnNotify, head), 0);
        assert_eq!(offset_of!(MnNotify, tail), 64);
        assert_eq!(offset_of!(MnNotify, recs), 128);
        assert_eq!(size_of::<MnWmNotifyAttach>(), 16);

        assert_eq!(size_of::<MnWmRhdr>(), 8);
        assert_eq!(size_of::<MnWmCtx>(), 56);
        assert_eq!(offset_of!(MnWmCtx, ctx_id), 0);
        assert_eq!(offset_of!(MnWmCtx, ht), 8);
        assert_eq!(offset_of!(MnWmCtx, failures), 16);
        assert_eq!(offset_of!(MnWmCtx, presented), 24);
        assert_eq!(offset_of!(MnWmCtx, notify), 32);
        assert_eq!(offset_of!(MnWmCtx, d3d_removed), 40);
        assert_eq!(offset_of!(MnWmCtx, refused_said), 44);
        assert_eq!(offset_of!(MnWmCtx, nil_present_logs), 48);

        assert_eq!(size_of::<MnWmHold>(), 56);
        assert_eq!(size_of::<MnWmHregion>(), 40);
        assert_eq!(size_of::<MnWmState>(), 2896);
        assert_eq!(offset_of!(MnWmState, c), 0);
        assert_eq!(offset_of!(MnWmState, ring), 8);
        assert_eq!(offset_of!(MnWmState, slot), 16);
        assert_eq!(offset_of!(MnWmState, call), 24);
        assert_eq!(offset_of!(MnWmState, sync), 32);
        assert_eq!(offset_of!(MnWmState, rec), 40);
        assert_eq!(offset_of!(MnWmState, len), 48);
        assert_eq!(offset_of!(MnWmState, pos), 52);
        assert_eq!(offset_of!(MnWmState, p), 56);
        assert_eq!(offset_of!(MnWmState, status), 64);
        assert_eq!(offset_of!(MnWmState, nholds), 68);
        assert_eq!(offset_of!(MnWmState, holds), 72);
        assert_eq!(offset_of!(MnWmState, prefix_hold), 296);
        assert_eq!(offset_of!(MnWmState, data), 304);
        assert_eq!(offset_of!(MnWmState, data_len), 312);
        assert_eq!(offset_of!(MnWmState, nregions), 316);
        assert_eq!(offset_of!(MnWmState, regions), 320);
        assert_eq!(offset_of!(MnWmState, out_bytes), 2880);
        assert_eq!(offset_of!(MnWmState, out_kind), 2884);
        assert_eq!(offset_of!(MnWmState, arena), 2888);

        assert_eq!(size_of::<MnWmNode>(), 12);
        assert_eq!(align_of::<MnWmNode>(), 2);

        #[cfg(feature = "d3d-loopback")]
        assert_eq!(MN_WM_GUEST_WCHAR, 4);
        #[cfg(not(feature = "d3d-loopback"))]
        assert_eq!(MN_WM_GUEST_WCHAR, 2);
    }

    #[test]
    fn thunks_layout_checks() {
        assert_eq!(size_of::<UnixcallGenericObjRet>(), 8);
        assert_eq!(size_of::<UnixcallGenericObjNoret>(), 8);
        assert_eq!(size_of::<UnixcallGenericObjObjRet>(), 16);
        assert_eq!(size_of::<UnixcallGenericObjUint64ObjRet>(), 24);
        assert_eq!(size_of::<UnixcallGenericObjUint64Ret>(), 16);
        assert_eq!(size_of::<UnixcallGenericObjUint64Noret>(), 16);
        assert_eq!(size_of::<UnixcallGenericObjPtrNoret>(), 16);
        assert_eq!(size_of::<UnixcallGenericObjConstptrNoret>(), 16);
        assert_eq!(size_of::<UnixcallGenericObjCmdNoret>(), 16);
        assert_eq!(size_of::<UnixcallMtlDeviceNewBuffer>(), 24);
        assert_eq!(size_of::<UnixcallMtlDeviceNewHeap>(), 24);
        assert_eq!(size_of::<UnixcallMtlHeapNewBuffer>(), 32);
        assert_eq!(size_of::<UnixcallMtlHeapNewTexture>(), 32);
        assert_eq!(size_of::<UnixcallMtlResidencySetAddAllocations>(), 24);
        assert_eq!(size_of::<UnixcallMtlBufferUpdateContents>(), 32);
        assert_eq!(size_of::<UnixcallMtlTextureReplaceRegion>(), 96);
        assert_eq!(offset_of!(UnixcallMtlTextureReplaceRegion, origin), 8);
        assert_eq!(offset_of!(UnixcallMtlTextureReplaceRegion, size), 32);
        assert_eq!(offset_of!(UnixcallMtlTextureReplaceRegion, data), 72);
        assert_eq!(size_of::<UnixcallMtlDeviceNewRenderPso>(), 32);
        assert_eq!(size_of::<UnixcallMtlDeviceNewRenderPsoVertex>(), 40);
        assert_eq!(size_of::<UnixcallWmtAttachMetalView>(), 48);
        assert_eq!(size_of::<UnixcallMtlSharedEventSetEvent>(), 32);
        assert_eq!(size_of::<UnixcallMtlSharedEventSetEventAtValues>(), 40);
        assert_eq!(
            offset_of!(UnixcallMtlSharedEventSetEventAtValues, count),
            24
        );
        assert_eq!(
            offset_of!(UnixcallMtlSharedEventSetEventAtValues, needed),
            28
        );
        assert_eq!(
            offset_of!(UnixcallMtlSharedEventSetEventAtValues, event_handle),
            32
        );
        assert_eq!(size_of::<UnixcallEnumerate>(), 40);
        assert_eq!(size_of::<UnixcallMtlLibraryNewFunctionWithConstants>(), 48);
        assert_eq!(size_of::<UnixcallMtlCaptureManagerStartCapture>(), 24);
        assert_eq!(size_of::<UnixcallMtlDeviceNewBinaryArchive>(), 32);
        assert_eq!(size_of::<UnixcallMtlBinaryArchiveSerialize>(), 24);
        assert_eq!(size_of::<UnixcallCacheAllocInit>(), 24);
        assert_eq!(size_of::<UnixcallSetMetalCachePath>(), 16);

        assert_eq!(size_of::<WmtBufferInfo>(), 32);
        assert_eq!(size_of::<WmtHeapInfo>(), 24);
        assert_eq!(size_of::<WmtLayerProps>(), 40);
        assert_eq!(offset_of!(WmtLayerProps, pixel_format), 36);
        assert_eq!(size_of::<WmtColorAttachmentBlendInfo>(), 12);
        assert_eq!(size_of::<WmtRenderPipelineInfo>(), 168);
        assert_eq!(offset_of!(WmtRenderPipelineInfo, vertex_function), 112);
        assert_eq!(offset_of!(WmtRenderPipelineInfo, fragment_function), 120);
        assert_eq!(offset_of!(WmtRenderPipelineInfo, padding), 163);
        assert_eq!(size_of::<WmtFunctionConstant>(), 16);
        assert_eq!(offset_of!(WmtFunctionConstant, data_type), 8);
        assert_eq!(offset_of!(WmtFunctionConstant, index), 10);
        assert_eq!(size_of::<WmtCaptureInfo>(), 24);
        assert_eq!(size_of::<WmtViewport>(), 48);
        assert_eq!(size_of::<WmtScissorRect>(), 32);
        assert_eq!(size_of::<WmtOrigin>(), 24);
        assert_eq!(size_of::<WmtSize>(), 24);

        assert_eq!(size_of::<MtlSm50ShaderArgument>(), 16);
        assert_eq!(size_of::<MtlShaderReflection>(), 72);
        assert_eq!(offset_of!(MtlShaderReflection, uav_slot_mask), 32);
        assert_eq!(offset_of!(MtlShaderReflection, writes_uav), 68);
        assert_eq!(size_of::<Sm50CompiledBitcode>(), 16);
        assert_eq!(size_of::<Sm50StreamOutputElement>(), 16);
        assert_eq!(size_of::<Sm50IaInputElement>(), 20);
        assert_eq!(size_of::<MnSm50Initialize>(), 48);
        assert_eq!(size_of::<MnSm50Compile>(), 48);
        assert_eq!(size_of::<MnSm50Compile2>(), 56);
        assert_eq!(size_of::<MnSm50GetCompiledBitcode>(), 16);
        assert_eq!(size_of::<MnSm50GetErrorMessage>(), 32);
        assert_eq!(size_of::<MnSm50GetArgumentsInfo>(), 24);
        assert_eq!(size_of::<Sm50InitializeParams>(), 48);
        assert_eq!(size_of::<Sm50DestroyParams>(), 8);
        assert_eq!(size_of::<Sm50CompileParams>(), 48);
        assert_eq!(size_of::<Sm50GetCompiledBitcodeParams>(), 16);
        assert_eq!(size_of::<Sm50DestroyBitcodeParams>(), 8);
        assert_eq!(size_of::<Sm50GetErrorMessageParams>(), 32);
        assert_eq!(size_of::<Sm50FreeErrorParams>(), 8);
        assert_eq!(size_of::<Sm50GetArgumentsInfoParams>(), 24);
        assert_eq!(size_of::<MnSm50Arg>(), 16);
        assert_eq!(size_of::<MnSm50StreamOutput>(), 48);
        assert_eq!(size_of::<MnSm50Common>(), 24);
        assert_eq!(size_of::<MnSm50Pixel>(), 56);
        assert_eq!(offset_of!(MnSm50Pixel, dual_source_blending), 16);
        assert_eq!(offset_of!(MnSm50Pixel, unorm_output_reg_mask), 20);
        assert_eq!(offset_of!(MnSm50Pixel, pixel_formats), 24);
        assert_eq!(size_of::<MnSm50InputLayout>(), 32);
        assert_eq!(size_of::<MnSm50GsPassThrough>(), 24);
        assert_eq!(offset_of!(MnSm50GsPassThrough, data_encoded), 12);
        assert_eq!(offset_of!(MnSm50GsPassThrough, rasterization_disabled), 16);
        assert_eq!(size_of::<MnSm50Geometry>(), 16);
        assert_eq!(size_of::<MnSm50Tessellator>(), 16);
        assert_eq!(size_of::<MnSm50RootSignature>(), 32);
        assert_eq!(size_of::<MnSm50D3d9>(), 48);
        assert_eq!(offset_of!(MnSm50D3d9, stage), 12);
        assert_eq!(offset_of!(MnSm50D3d9, vs), 16);
        assert_eq!(offset_of!(MnSm50D3d9, ps), 22);
        assert_eq!(size_of::<MnSm50Vertex>(), 32);
        assert_eq!(offset_of!(MnSm50Vertex, live_output_scalars), 12);
    }
}
