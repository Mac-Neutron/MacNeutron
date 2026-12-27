//! Command-node tables and host-side command list decoding (`vm/metal/wm/cmdlist.c`).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::Ordering;

use super::htable::mn_ht_get;
use super::invoke::mn_wm_invoke;
use super::marshal::mn_wm_alloc;
use super::types::{
    MN_HK_ANY, MN_HK_OBJC, MN_STATUS_INVALID_HANDLE, MN_STATUS_INVALID_PARAMETER,
    MN_STATUS_UNSUCCESSFUL, MN_WM_MAX_NODES, MnHandle, MnWmCtx, MnWmNode, MnWmState, NtStatus,
    UnixcallGenericObjCmdNoret, WmtOrigin, WmtScissorRect, WmtSize, WmtViewport,
};

#[inline]
const fn pad8(n: u64) -> u64 {
    (n + 7) & !7
}

const fn node_empty() -> MnWmNode {
    MnWmNode {
        size: 0,
        nhandles: 0,
        handles: [0; 4],
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const fn node_n(size: usize) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 0,
        handles: [0; 4],
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const fn node_n1(size: usize, a: usize) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 1,
        handles: [a as u8, 0, 0, 0],
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const fn node_n2(size: usize, a: usize, b: usize) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 2,
        handles: [a as u8, b as u8, 0, 0],
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const fn node_n3(size: usize, a: usize, b: usize, c: usize) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 3,
        handles: [a as u8, b as u8, c as u8, 0],
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const fn node_n4(size: usize, a: usize, b: usize, c: usize, d: usize) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 4,
        handles: [a as u8, b as u8, c as u8, d as u8],
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const fn node_np(
    size: usize,
    ptr_off: usize,
    cnt_off: usize,
    cnt_w: usize,
    elem: usize,
) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 0,
        handles: [0; 4],
        payload: ptr_off as u8,
        count: cnt_off as u8,
        count_width: cnt_w as u8,
        elem: elem as u8,
    }
}

#[repr(C)]
struct WmtcmdHeader {
    cmd_type: u16,
    reserved: [u16; 3],
    next: u64,
}

#[repr(C)]
struct WmtcmdBlitCopyFromBufferToBuffer {
    h: WmtcmdHeader,
    src: u64,
    src_offset: u64,
    dst: u64,
    dst_offset: u64,
    copy_length: u64,
}

#[repr(C)]
struct WmtcmdBlitCopyFromBufferToTexture {
    h: WmtcmdHeader,
    src: u64,
    src_offset: u64,
    bytes_per_row: u32,
    bytes_per_image: u32,
    size: WmtSize,
    dst: u64,
    slice: u32,
    level: u32,
    origin: WmtOrigin,
}

#[repr(C)]
struct WmtcmdBlitCopyFromBufferToTextureWithBlitOption {
    h: WmtcmdHeader,
    src: u64,
    src_offset: u64,
    bytes_per_row: u32,
    bytes_per_image: u32,
    size: WmtSize,
    dst: u64,
    slice: u32,
    level: u16,
    options: u16,
    origin: WmtOrigin,
}

#[repr(C)]
struct WmtcmdBlitCopyFromTextureToTexture {
    h: WmtcmdHeader,
    src: u64,
    src_slice: u32,
    src_level: u32,
    src_origin: WmtOrigin,
    src_size: WmtSize,
    dst: u64,
    dst_slice: u32,
    dst_level: u32,
    dst_origin: WmtOrigin,
}

#[repr(C)]
struct WmtcmdBlitCopyFromTextureToBuffer {
    h: WmtcmdHeader,
    src: u64,
    slice: u32,
    level: u32,
    origin: WmtOrigin,
    size: WmtSize,
    dst: u64,
    offset: u64,
    bytes_per_row: u32,
    bytes_per_image: u32,
}

#[repr(C)]
struct WmtcmdBlitCopyFromTextureToBufferWithBlitOption {
    h: WmtcmdHeader,
    src: u64,
    slice: u32,
    level: u16,
    options: u16,
    origin: WmtOrigin,
    size: WmtSize,
    dst: u64,
    offset: u64,
    bytes_per_row: u32,
    bytes_per_image: u32,
}

#[repr(C)]
struct WmtcmdBlitGenerateMipmaps {
    h: WmtcmdHeader,
    texture: u64,
}

#[repr(C)]
struct WmtcmdBlitFenceOp {
    h: WmtcmdHeader,
    fence: u64,
}

#[repr(C)]
struct WmtcmdBlitFillbuffer {
    h: WmtcmdHeader,
    buffer: u64,
    offset: u64,
    length: u64,
    value: u8,
}

#[repr(C)]
struct WmtcmdBlitResolvecounters {
    h: WmtcmdHeader,
    sample_buffer: u64,
    start: u32,
    len: u32,
    dst_buffer: u64,
    dst_offset: u64,
}

#[repr(C)]
struct WmtcmdBlitResetcommands {
    h: WmtcmdHeader,
    indirect_command_buffer: u64,
    location: u32,
    length: u32,
}

#[repr(C)]
struct WmtcmdBlitCopyTexture {
    h: WmtcmdHeader,
    src: u64,
    dst: u64,
}

#[repr(C)]
struct WmtcmdComputeDispatch {
    h: WmtcmdHeader,
    size: WmtSize,
}

#[repr(C)]
struct WmtcmdComputeDispatchIndirect {
    h: WmtcmdHeader,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
}

#[repr(C)]
struct WmtcmdComputeSetpso {
    h: WmtcmdHeader,
    pso: u64,
    threadgroup_size: WmtSize,
}

#[repr(C)]
struct WmtcmdComputeSetbuffer {
    h: WmtcmdHeader,
    buffer: u64,
    offset: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdComputeSetbufferoffset {
    h: WmtcmdHeader,
    offset: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdComputeUseresource {
    h: WmtcmdHeader,
    resource: u64,
    usage: u32,
}

#[repr(C)]
struct WmtcmdComputeSetbytes {
    h: WmtcmdHeader,
    bytes: u64,
    length: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdComputeSettexture {
    h: WmtcmdHeader,
    texture: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdComputeFenceOp {
    h: WmtcmdHeader,
    fence: u64,
}

#[repr(C)]
struct WmtcmdComputeMemoryBarrier {
    h: WmtcmdHeader,
    scope: u8,
}

#[repr(C)]
struct WmtcmdComputeExecutecommands {
    h: WmtcmdHeader,
    indirect_command_buffer: u64,
    location: u32,
    length: u32,
}

#[repr(C)]
struct WmtcmdComputeExecutecommandsIndirect {
    h: WmtcmdHeader,
    indirect_command_buffer: u64,
    indirect_range_buffer: u64,
    indirect_range_offset: u64,
}

#[repr(C)]
struct WmtcmdRenderUseresource {
    h: WmtcmdHeader,
    resource: u64,
    usage: u32,
    stages: u8,
}

#[repr(C)]
struct WmtcmdRenderSetbuffer {
    h: WmtcmdHeader,
    buffer: u64,
    offset: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdRenderSetbytes {
    h: WmtcmdHeader,
    bytes: u64,
    length: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdRenderSettexture {
    h: WmtcmdHeader,
    texture: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdRenderSetbufferoffset {
    h: WmtcmdHeader,
    offset: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdRenderSetrasterizerstate {
    h: WmtcmdHeader,
    fill_mode: u8,
    cull_mode: u8,
    depth_clip_mode: u8,
    winding: u8,
    depth_bias: f32,
    scole_scale: f32,
    depth_bias_clamp: f32,
}

#[repr(C)]
struct WmtcmdRenderSetpso {
    h: WmtcmdHeader,
    pso: u64,
}

#[repr(C)]
struct WmtcmdRenderSetvisibilitymode {
    h: WmtcmdHeader,
    offset: u64,
    mode: u8,
}

#[repr(C)]
struct WmtcmdRenderDraw {
    h: WmtcmdHeader,
    primitive_type: u8,
    vertex_start: u64,
    vertex_count: u64,
    instance_count: u32,
    base_instance: u32,
}

#[repr(C)]
struct WmtcmdRenderDrawIndirect {
    h: WmtcmdHeader,
    primitive_type: u8,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
}

#[repr(C)]
struct WmtcmdRenderDrawIndexed {
    h: WmtcmdHeader,
    primitive_type: u8,
    index_type: u8,
    index_count: u64,
    index_buffer: u64,
    index_buffer_offset: u64,
    instance_count: u32,
    base_vertex: i32,
    base_instance: u32,
}

#[repr(C)]
struct WmtcmdRenderDrawIndexedIndirect {
    h: WmtcmdHeader,
    primitive_type: u8,
    index_type: u8,
    index_buffer: u64,
    index_buffer_offset: u64,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
}

#[repr(C)]
struct WmtcmdRenderDrawMeshthreadgroups {
    h: WmtcmdHeader,
    threadgroup_per_grid: WmtSize,
    object_threadgroup_size: WmtSize,
    mesh_threadgroup_size: WmtSize,
}

#[repr(C)]
struct WmtcmdRenderDrawMeshthreadgroupsIndirect {
    h: WmtcmdHeader,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
    object_threadgroup_size: WmtSize,
    mesh_threadgroup_size: WmtSize,
}

#[repr(C)]
struct WmtcmdRenderMemoryBarrier {
    h: WmtcmdHeader,
    scope: u8,
    stages_before: u8,
    stages_after: u8,
}

#[repr(C)]
struct WmtcmdRenderSetviewports {
    h: WmtcmdHeader,
    viewports: u64,
    viewport_count: u8,
}

#[repr(C)]
struct WmtcmdRenderSetviewport {
    h: WmtcmdHeader,
    viewport: WmtViewport,
}

#[repr(C)]
struct WmtcmdRenderSetscissorrects {
    h: WmtcmdHeader,
    scissor_rects: u64,
    rect_count: u8,
}

#[repr(C)]
struct WmtcmdRenderSetscissorrect {
    h: WmtcmdHeader,
    scissor_rect: WmtScissorRect,
}

#[repr(C)]
struct WmtcmdRenderSetdsso {
    h: WmtcmdHeader,
    dsso: u64,
    stencil_ref: u8,
}

#[repr(C)]
struct WmtcmdRenderSetdepthstencilstate {
    h: WmtcmdHeader,
    depth_stencil_state: u64,
}

#[repr(C)]
struct WmtcmdRenderSetsampler {
    h: WmtcmdHeader,
    sampler: u64,
    index: u8,
}

#[repr(C)]
struct WmtcmdRenderSetblendcolor {
    h: WmtcmdHeader,
    red: f32,
    green: f32,
    blue: f32,
    alpha: f32,
    stencil_ref: u8,
}

#[repr(C)]
struct WmtcmdRenderSetstencilref {
    h: WmtcmdHeader,
    stencil_ref: u8,
}

#[repr(C)]
struct WmtcmdRenderDxmtGeometryDraw {
    h: WmtcmdHeader,
    draw_arguments_offset: u64,
    warp_count: u32,
    instance_count: u32,
    vertex_per_warp: u32,
}

#[repr(C)]
struct WmtcmdRenderDxmtGeometryDrawIndexed {
    h: WmtcmdHeader,
    draw_arguments_offset: u64,
    index_buffer: u64,
    index_buffer_offset: u64,
    warp_count: u32,
    instance_count: u32,
    vertex_per_warp: u32,
}

#[repr(C)]
struct WmtcmdRenderDxmtGeometryDrawIndirect {
    h: WmtcmdHeader,
    imm_draw_arguments: u64,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
    dispatch_args_buffer: u64,
    dispatch_args_offset: u64,
    vertex_per_warp: u32,
}

#[repr(C)]
struct WmtcmdRenderDxmtGeometryDrawIndexedIndirect {
    h: WmtcmdHeader,
    index_buffer: u64,
    index_buffer_offset: u64,
    imm_draw_arguments: u64,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
    dispatch_args_buffer: u64,
    dispatch_args_offset: u64,
    vertex_per_warp: u32,
}

#[repr(C)]
struct WmtcmdRenderFenceOp {
    h: WmtcmdHeader,
    fence: u64,
    stages: u8,
}

#[repr(C)]
struct WmtcmdRenderDxmtTessellationMeshDraw {
    h: WmtcmdHeader,
    draw_arguments_offset: u64,
    instance_count: u32,
    threads_per_patch: u32,
    patch_per_group: u32,
    patch_per_mesh_instance: u32,
}

#[repr(C)]
struct WmtcmdRenderDxmtTessellationMeshDrawIndexed {
    h: WmtcmdHeader,
    draw_arguments_offset: u64,
    index_buffer: u64,
    index_buffer_offset: u64,
    instance_count: u32,
    threads_per_patch: u32,
    patch_per_group: u32,
    patch_per_mesh_instance: u32,
}

#[repr(C)]
struct WmtcmdRenderDxmtTessellationMeshDrawIndirect {
    h: WmtcmdHeader,
    imm_draw_arguments: u64,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
    dispatch_args_buffer: u64,
    dispatch_args_offset: u64,
    threads_per_patch: u32,
    patch_per_group: u32,
}

#[repr(C)]
struct WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect {
    h: WmtcmdHeader,
    imm_draw_arguments: u64,
    indirect_args_buffer: u64,
    indirect_args_offset: u64,
    dispatch_args_buffer: u64,
    dispatch_args_offset: u64,
    index_buffer: u64,
    index_buffer_offset: u64,
    threads_per_patch: u32,
    patch_per_group: u32,
}

#[repr(C)]
struct WmtcmdRenderDispatchThreadsPerTile {
    h: WmtcmdHeader,
    width: u32,
    height: u32,
}

#[repr(C)]
struct WmtcmdRenderExecutecommands {
    h: WmtcmdHeader,
    indirect_command_buffer: u64,
    location: u32,
    length: u32,
}

#[repr(C)]
struct WmtcmdRenderExecutecommandsIndirect {
    h: WmtcmdHeader,
    indirect_command_buffer: u64,
    indirect_range_buffer: u64,
    indirect_range_offset: u64,
}

pub(crate) static BLIT_NODES: [MnWmNode; 14] = [
    // 0: WMTBlitCommandNop
    node_n(size_of::<WmtcmdHeader>()),
    // 1: WMTBlitCommandCopyFromBufferToBuffer
    node_n2(
        size_of::<WmtcmdBlitCopyFromBufferToBuffer>(),
        offset_of!(WmtcmdBlitCopyFromBufferToBuffer, src),
        offset_of!(WmtcmdBlitCopyFromBufferToBuffer, dst),
    ),
    // 2: WMTBlitCommandCopyFromBufferToTexture
    node_n2(
        size_of::<WmtcmdBlitCopyFromBufferToTexture>(),
        offset_of!(WmtcmdBlitCopyFromBufferToTexture, src),
        offset_of!(WmtcmdBlitCopyFromBufferToTexture, dst),
    ),
    // 3: WMTBlitCommandCopyFromTextureToBuffer
    node_n2(
        size_of::<WmtcmdBlitCopyFromTextureToBuffer>(),
        offset_of!(WmtcmdBlitCopyFromTextureToBuffer, src),
        offset_of!(WmtcmdBlitCopyFromTextureToBuffer, dst),
    ),
    // 4: WMTBlitCommandCopyFromTextureToTexture
    node_n2(
        size_of::<WmtcmdBlitCopyFromTextureToTexture>(),
        offset_of!(WmtcmdBlitCopyFromTextureToTexture, src),
        offset_of!(WmtcmdBlitCopyFromTextureToTexture, dst),
    ),
    // 5: WMTBlitCommandGenerateMipmaps
    node_n1(
        size_of::<WmtcmdBlitGenerateMipmaps>(),
        offset_of!(WmtcmdBlitGenerateMipmaps, texture),
    ),
    // 6: WMTBlitCommandWaitForFence
    node_n1(
        size_of::<WmtcmdBlitFenceOp>(),
        offset_of!(WmtcmdBlitFenceOp, fence),
    ),
    // 7: WMTBlitCommandUpdateFence
    node_n1(
        size_of::<WmtcmdBlitFenceOp>(),
        offset_of!(WmtcmdBlitFenceOp, fence),
    ),
    // 8: WMTBlitCommandFillBuffer
    node_n1(
        size_of::<WmtcmdBlitFillbuffer>(),
        offset_of!(WmtcmdBlitFillbuffer, buffer),
    ),
    // 9: WMTBlitCommandResolveCounters
    node_n2(
        size_of::<WmtcmdBlitResolvecounters>(),
        offset_of!(WmtcmdBlitResolvecounters, sample_buffer),
        offset_of!(WmtcmdBlitResolvecounters, dst_buffer),
    ),
    // 10: WMTBlitCommandCopyFromBufferToTextureWithBlitOption
    node_n2(
        size_of::<WmtcmdBlitCopyFromBufferToTextureWithBlitOption>(),
        offset_of!(WmtcmdBlitCopyFromBufferToTextureWithBlitOption, src),
        offset_of!(WmtcmdBlitCopyFromBufferToTextureWithBlitOption, dst),
    ),
    // 11: WMTBlitCommandCopyFromTextureToBufferWithBlitOption
    node_n2(
        size_of::<WmtcmdBlitCopyFromTextureToBufferWithBlitOption>(),
        offset_of!(WmtcmdBlitCopyFromTextureToBufferWithBlitOption, src),
        offset_of!(WmtcmdBlitCopyFromTextureToBufferWithBlitOption, dst),
    ),
    // 12: WMTBlitCommandResetCommandsInBuffer
    node_n1(
        size_of::<WmtcmdBlitResetcommands>(),
        offset_of!(WmtcmdBlitResetcommands, indirect_command_buffer),
    ),
    // 13: WMTBlitCommandCopyTexture
    node_n2(
        size_of::<WmtcmdBlitCopyTexture>(),
        offset_of!(WmtcmdBlitCopyTexture, src),
        offset_of!(WmtcmdBlitCopyTexture, dst),
    ),
];

pub(crate) static COMPUTE_NODES: [MnWmNode; 15] = [
    // 0: WMTComputeCommandNop
    node_n(size_of::<WmtcmdHeader>()),
    // 1: WMTComputeCommandDispatch
    node_n(size_of::<WmtcmdComputeDispatch>()),
    // 2: WMTComputeCommandDispatchIndirect
    node_n1(
        size_of::<WmtcmdComputeDispatchIndirect>(),
        offset_of!(WmtcmdComputeDispatchIndirect, indirect_args_buffer),
    ),
    // 3: WMTComputeCommandSetPSO
    node_n1(
        size_of::<WmtcmdComputeSetpso>(),
        offset_of!(WmtcmdComputeSetpso, pso),
    ),
    // 4: WMTComputeCommandSetBuffer
    node_n1(
        size_of::<WmtcmdComputeSetbuffer>(),
        offset_of!(WmtcmdComputeSetbuffer, buffer),
    ),
    // 5: WMTComputeCommandSetBufferOffset
    node_n(size_of::<WmtcmdComputeSetbufferoffset>()),
    // 6: WMTComputeCommandUseResource
    node_n1(
        size_of::<WmtcmdComputeUseresource>(),
        offset_of!(WmtcmdComputeUseresource, resource),
    ),
    // 7: WMTComputeCommandSetBytes
    node_np(
        size_of::<WmtcmdComputeSetbytes>(),
        offset_of!(WmtcmdComputeSetbytes, bytes),
        offset_of!(WmtcmdComputeSetbytes, length),
        size_of::<u64>(),
        1,
    ),
    // 8: WMTComputeCommandSetTexture
    node_n1(
        size_of::<WmtcmdComputeSettexture>(),
        offset_of!(WmtcmdComputeSettexture, texture),
    ),
    // 9: WMTComputeCommandDispatchThreads
    node_n(size_of::<WmtcmdComputeDispatch>()),
    // 10: WMTComputeCommandWaitForFence
    node_n1(
        size_of::<WmtcmdComputeFenceOp>(),
        offset_of!(WmtcmdComputeFenceOp, fence),
    ),
    // 11: WMTComputeCommandUpdateFence
    node_n1(
        size_of::<WmtcmdComputeFenceOp>(),
        offset_of!(WmtcmdComputeFenceOp, fence),
    ),
    // 12: WMTComputeCommandMemoryBarrier
    node_n(size_of::<WmtcmdComputeMemoryBarrier>()),
    // 13: WMTComputeCommandExecuteCommandsInBuffer
    node_n1(
        size_of::<WmtcmdComputeExecutecommands>(),
        offset_of!(WmtcmdComputeExecutecommands, indirect_command_buffer),
    ),
    // 14: WMTComputeCommandExecuteCommandsInBufferIndirect
    node_n2(
        size_of::<WmtcmdComputeExecutecommandsIndirect>(),
        offset_of!(
            WmtcmdComputeExecutecommandsIndirect,
            indirect_command_buffer
        ),
        offset_of!(WmtcmdComputeExecutecommandsIndirect, indirect_range_buffer),
    ),
];

pub(crate) static RENDER_NODES: [MnWmNode; 51] = [
    // 0: WMTRenderCommandNop
    node_n(size_of::<WmtcmdHeader>()),
    // 1: WMTRenderCommandUseResource
    node_n1(
        size_of::<WmtcmdRenderUseresource>(),
        offset_of!(WmtcmdRenderUseresource, resource),
    ),
    // 2: WMTRenderCommandSetVertexBuffer
    node_n1(
        size_of::<WmtcmdRenderSetbuffer>(),
        offset_of!(WmtcmdRenderSetbuffer, buffer),
    ),
    // 3: WMTRenderCommandSetVertexBufferOffset
    node_n(size_of::<WmtcmdRenderSetbufferoffset>()),
    // 4: WMTRenderCommandSetFragmentBuffer
    node_n1(
        size_of::<WmtcmdRenderSetbuffer>(),
        offset_of!(WmtcmdRenderSetbuffer, buffer),
    ),
    // 5: WMTRenderCommandSetFragmentBufferOffset
    node_n(size_of::<WmtcmdRenderSetbufferoffset>()),
    // 6: WMTRenderCommandSetMeshBuffer
    node_n1(
        size_of::<WmtcmdRenderSetbuffer>(),
        offset_of!(WmtcmdRenderSetbuffer, buffer),
    ),
    // 7: WMTRenderCommandSetMeshBufferOffset
    node_n(size_of::<WmtcmdRenderSetbufferoffset>()),
    // 8: WMTRenderCommandSetObjectBuffer
    node_n1(
        size_of::<WmtcmdRenderSetbuffer>(),
        offset_of!(WmtcmdRenderSetbuffer, buffer),
    ),
    // 9: WMTRenderCommandSetObjectBufferOffset
    node_n(size_of::<WmtcmdRenderSetbufferoffset>()),
    // 10: WMTRenderCommandSetFragmentTexture
    node_n1(
        size_of::<WmtcmdRenderSettexture>(),
        offset_of!(WmtcmdRenderSettexture, texture),
    ),
    // 11: WMTRenderCommandSetFragmentBytes
    node_np(
        size_of::<WmtcmdRenderSetbytes>(),
        offset_of!(WmtcmdRenderSetbytes, bytes),
        offset_of!(WmtcmdRenderSetbytes, length),
        size_of::<u64>(),
        1,
    ),
    // 12: WMTRenderCommandSetRasterizerState
    node_n(size_of::<WmtcmdRenderSetrasterizerstate>()),
    // 13: WMTRenderCommandSetViewports
    node_np(
        size_of::<WmtcmdRenderSetviewports>(),
        offset_of!(WmtcmdRenderSetviewports, viewports),
        offset_of!(WmtcmdRenderSetviewports, viewport_count),
        size_of::<u8>(),
        size_of::<WmtViewport>(),
    ),
    // 14: WMTRenderCommandSetScissorRects
    node_np(
        size_of::<WmtcmdRenderSetscissorrects>(),
        offset_of!(WmtcmdRenderSetscissorrects, scissor_rects),
        offset_of!(WmtcmdRenderSetscissorrects, rect_count),
        size_of::<u8>(),
        size_of::<WmtScissorRect>(),
    ),
    // 15: WMTRenderCommandSetPSO
    node_n1(
        size_of::<WmtcmdRenderSetpso>(),
        offset_of!(WmtcmdRenderSetpso, pso),
    ),
    // 16: WMTRenderCommandSetDSSO
    node_n1(
        size_of::<WmtcmdRenderSetdsso>(),
        offset_of!(WmtcmdRenderSetdsso, dsso),
    ),
    // 17: WMTRenderCommandSetBlendFactorAndStencilRef
    node_n(size_of::<WmtcmdRenderSetblendcolor>()),
    // 18: WMTRenderCommandSetVisibilityMode
    node_n(size_of::<WmtcmdRenderSetvisibilitymode>()),
    // 19: WMTRenderCommandDraw
    node_n(size_of::<WmtcmdRenderDraw>()),
    // 20: WMTRenderCommandDrawIndexed
    node_n1(
        size_of::<WmtcmdRenderDrawIndexed>(),
        offset_of!(WmtcmdRenderDrawIndexed, index_buffer),
    ),
    // 21: WMTRenderCommandDrawIndirect
    node_n1(
        size_of::<WmtcmdRenderDrawIndirect>(),
        offset_of!(WmtcmdRenderDrawIndirect, indirect_args_buffer),
    ),
    // 22: WMTRenderCommandDrawIndexedIndirect
    node_n2(
        size_of::<WmtcmdRenderDrawIndexedIndirect>(),
        offset_of!(WmtcmdRenderDrawIndexedIndirect, index_buffer),
        offset_of!(WmtcmdRenderDrawIndexedIndirect, indirect_args_buffer),
    ),
    // 23: WMTRenderCommandDrawMeshThreadgroups
    node_n(size_of::<WmtcmdRenderDrawMeshthreadgroups>()),
    // 24: WMTRenderCommandDrawMeshThreadgroupsIndirect
    node_n1(
        size_of::<WmtcmdRenderDrawMeshthreadgroupsIndirect>(),
        offset_of!(
            WmtcmdRenderDrawMeshthreadgroupsIndirect,
            indirect_args_buffer
        ),
    ),
    // 25: WMTRenderCommandMemoryBarrier
    node_n(size_of::<WmtcmdRenderMemoryBarrier>()),
    // 26..28: Unused0..2
    node_empty(),
    node_empty(),
    node_empty(),
    // 29: WMTRenderCommandDXMTGeometryDraw
    node_n(size_of::<WmtcmdRenderDxmtGeometryDraw>()),
    // 30: WMTRenderCommandDXMTGeometryDrawIndexed
    node_n1(
        size_of::<WmtcmdRenderDxmtGeometryDrawIndexed>(),
        offset_of!(WmtcmdRenderDxmtGeometryDrawIndexed, index_buffer),
    ),
    // 31: WMTRenderCommandDXMTGeometryDrawIndirect
    node_n3(
        size_of::<WmtcmdRenderDxmtGeometryDrawIndirect>(),
        offset_of!(WmtcmdRenderDxmtGeometryDrawIndirect, imm_draw_arguments),
        offset_of!(WmtcmdRenderDxmtGeometryDrawIndirect, indirect_args_buffer),
        offset_of!(WmtcmdRenderDxmtGeometryDrawIndirect, dispatch_args_buffer),
    ),
    // 32: WMTRenderCommandDXMTGeometryDrawIndexedIndirect
    node_n4(
        size_of::<WmtcmdRenderDxmtGeometryDrawIndexedIndirect>(),
        offset_of!(WmtcmdRenderDxmtGeometryDrawIndexedIndirect, index_buffer),
        offset_of!(
            WmtcmdRenderDxmtGeometryDrawIndexedIndirect,
            imm_draw_arguments
        ),
        offset_of!(
            WmtcmdRenderDxmtGeometryDrawIndexedIndirect,
            indirect_args_buffer
        ),
        offset_of!(
            WmtcmdRenderDxmtGeometryDrawIndexedIndirect,
            dispatch_args_buffer
        ),
    ),
    // 33: WMTRenderCommandWaitForFence
    node_n1(
        size_of::<WmtcmdRenderFenceOp>(),
        offset_of!(WmtcmdRenderFenceOp, fence),
    ),
    // 34: WMTRenderCommandUpdateFence
    node_n1(
        size_of::<WmtcmdRenderFenceOp>(),
        offset_of!(WmtcmdRenderFenceOp, fence),
    ),
    // 35: WMTRenderCommandSetViewport
    node_n(size_of::<WmtcmdRenderSetviewport>()),
    // 36: WMTRenderCommandSetScissorRect
    node_n(size_of::<WmtcmdRenderSetscissorrect>()),
    // 37: WMTRenderCommandDXMTTessellationMeshDraw
    node_n(size_of::<WmtcmdRenderDxmtTessellationMeshDraw>()),
    // 38: WMTRenderCommandDXMTTessellationMeshDrawIndexed
    node_n1(
        size_of::<WmtcmdRenderDxmtTessellationMeshDrawIndexed>(),
        offset_of!(WmtcmdRenderDxmtTessellationMeshDrawIndexed, index_buffer),
    ),
    // 39: WMTRenderCommandDXMTTessellationMeshDrawIndirect
    node_n3(
        size_of::<WmtcmdRenderDxmtTessellationMeshDrawIndirect>(),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndirect,
            imm_draw_arguments
        ),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndirect,
            indirect_args_buffer
        ),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndirect,
            dispatch_args_buffer
        ),
    ),
    // 40: WMTRenderCommandDXMTTessellationMeshDrawIndexedIndirect
    node_n4(
        size_of::<WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect>(),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect,
            imm_draw_arguments
        ),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect,
            indirect_args_buffer
        ),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect,
            dispatch_args_buffer
        ),
        offset_of!(
            WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect,
            index_buffer
        ),
    ),
    // 41: WMTRenderCommandDispatchThreadsPerTile
    node_n(size_of::<WmtcmdRenderDispatchThreadsPerTile>()),
    // 42: WMTRenderCommandExecuteCommandsInBuffer
    node_n1(
        size_of::<WmtcmdRenderExecutecommands>(),
        offset_of!(WmtcmdRenderExecutecommands, indirect_command_buffer),
    ),
    // 43: WMTRenderCommandSetBlendFactor
    node_n(size_of::<WmtcmdRenderSetblendcolor>()),
    // 44: WMTRenderCommandSetStencilRef
    node_n(size_of::<WmtcmdRenderSetstencilref>()),
    // 45: WMTRenderCommandSetDepthStencilState
    node_n1(
        size_of::<WmtcmdRenderSetdepthstencilstate>(),
        offset_of!(WmtcmdRenderSetdepthstencilstate, depth_stencil_state),
    ),
    // 46: WMTRenderCommandSetVertexBytes
    node_np(
        size_of::<WmtcmdRenderSetbytes>(),
        offset_of!(WmtcmdRenderSetbytes, bytes),
        offset_of!(WmtcmdRenderSetbytes, length),
        size_of::<u64>(),
        1,
    ),
    // 47: WMTRenderCommandSetVertexTexture
    node_n1(
        size_of::<WmtcmdRenderSettexture>(),
        offset_of!(WmtcmdRenderSettexture, texture),
    ),
    // 48: WMTRenderCommandSetVertexSamplerState
    node_n1(
        size_of::<WmtcmdRenderSetsampler>(),
        offset_of!(WmtcmdRenderSetsampler, sampler),
    ),
    // 49: WMTRenderCommandSetFragmentSamplerState
    node_n1(
        size_of::<WmtcmdRenderSetsampler>(),
        offset_of!(WmtcmdRenderSetsampler, sampler),
    ),
    // 50: WMTRenderCommandExecuteCommandsInBufferIndirect
    node_n2(
        size_of::<WmtcmdRenderExecutecommandsIndirect>(),
        offset_of!(WmtcmdRenderExecutecommandsIndirect, indirect_command_buffer),
        offset_of!(WmtcmdRenderExecutecommandsIndirect, indirect_range_buffer),
    ),
];

pub(crate) fn nodes_for_slot(slot: u32) -> &'static [MnWmNode] {
    match slot {
        36 => &BLIT_NODES,
        37 => &COMPUTE_NODES,
        38 => &RENDER_NODES,
        _ => &[],
    }
}

/// # Safety
/// `node` must point to at least `t.count + t.count_width` readable bytes when `t.payload != 0`.
pub(crate) unsafe fn node_payload(t: &MnWmNode, node: *const u8) -> u64 {
    if t.payload == 0 {
        return 0;
    }
    let mut n = 0u64;
    // SAFETY: Caller guarantees `node` spans the descriptor node size (`count + count_width <= size`).
    unsafe {
        ptr::copy_nonoverlapping(
            node.add(t.count as usize),
            (&raw mut n).cast::<u8>(),
            t.count_width as usize,
        );
    }
    n.saturating_mul(t.elem as u64)
}

unsafe fn bad_handle(c: *mut MnWmCtx, slot: u32, node: u32, node_type: u16, h: MnHandle) {
    // SAFETY: `c` is valid per caller.
    let ctx = unsafe { &*c };
    if ctx.refused_said.fetch_add(1, Ordering::SeqCst) >= 32 {
        return;
    }
    let mut any: c_int = 0;
    // SAFETY: `ctx.ht` is valid.
    unsafe { mn_ht_get(ctx.ht, h, MN_HK_ANY, &raw mut any) };
    let msg = if any != 0 {
        "is not an Objective-C object"
    } else {
        "is not bound (released, or never bound)"
    };
    eprintln!(
        "mn-wm: context {} slot {slot} list node {node} (type {node_type}): handle {h:#x} {msg}",
        ctx.ctx_id
    );
}

/// Rebuilds the guest's flat command list (`k->data`) as winemetal's host-pointer linked list and
/// invokes slot `36`, `37`, or `38`.
///
/// # Safety
/// `k` must point to a valid `MnWmState` prepared by the marshaller.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_encode(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallGenericObjCmdNoret>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    unsafe { (*a).cmd_head.ptr = ptr::null() };
    if state.data.is_null() {
        // SAFETY: Empty list passes directly to winemetal.
        return unsafe { mn_wm_invoke(state.slot, a.cast::<c_void>()) };
    }
    let r = state.data as *const u8;
    let len = state.data_len as u64;
    let mut at = 8u64;
    let tab = nodes_for_slot(state.slot);
    if len < 8 || tab.is_empty() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `len >= 8` and `r` is valid for `len` bytes.
    let count = unsafe { ptr::read_unaligned(r.cast::<u32>()) };
    if count == 0 || count > MN_WM_MAX_NODES {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let mut head: *mut u8 = ptr::null_mut();
    let mut prev: *mut u8 = ptr::null_mut();
    for i in 0..count {
        if len - at < 16 {
            return MN_STATUS_INVALID_PARAMETER;
        }
        // SAFETY: `len - at >= 16` guarantees 2 readable bytes at `r + at`.
        let node_type = unsafe { ptr::read_unaligned(r.add(at as usize).cast::<u16>()) };
        let Some(t) = tab.get(node_type as usize) else {
            return MN_STATUS_INVALID_PARAMETER;
        };
        if t.size == 0 || (t.size as u64) > len - at {
            return MN_STATUS_INVALID_PARAMETER;
        }
        // SAFETY: `k` has a valid arena.
        let n = unsafe { mn_wm_alloc(k, t.size as usize) }.cast::<u8>();
        if n.is_null() {
            return MN_STATUS_UNSUCCESSFUL;
        }
        // SAFETY: `r + at` has `t.size` readable bytes and `n` has `t.size` writable bytes.
        unsafe {
            ptr::copy_nonoverlapping(r.add(at as usize), n, t.size as usize);
            ptr::write_unaligned(n.cast::<u16>(), node_type);
            ptr::write_bytes(n.add(8), 0, 8);
        }
        for &off_u8 in t.handles.iter().take(t.nhandles as usize) {
            let off = off_u8 as usize;
            // SAFETY: `off + 8 <= t.size`.
            let g = unsafe { ptr::read_unaligned(n.add(off).cast::<MnHandle>()) };
            if g == 0 {
                continue;
            }
            let mut ok: c_int = 0;
            // SAFETY: `state.c` and `(*state.c).ht` are valid.
            let obj = unsafe { mn_ht_get((*state.c).ht, g, MN_HK_OBJC, &raw mut ok) };
            if ok == 0 {
                // SAFETY: `state.c` is valid.
                unsafe { bad_handle(state.c, state.slot, i, node_type, g) };
                return MN_STATUS_INVALID_HANDLE;
            }
            // SAFETY: `off + 8 <= t.size`.
            unsafe { ptr::write_unaligned(n.add(off).cast::<*mut c_void>(), obj) };
        }
        if t.payload != 0 {
            // SAFETY: `n` spans `t.size` bytes.
            let plen = unsafe { node_payload(t, n) };
            // SAFETY: `t.payload + 8 <= t.size`.
            let off = unsafe { ptr::read_unaligned(n.add(t.payload as usize).cast::<u64>()) };
            let mut p: *const u8 = ptr::null();
            if plen != 0 {
                if off < 8 || off > len || plen > len - off {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                // SAFETY: `off + plen <= len` within `r`.
                p = unsafe { r.add(off as usize) };
            }
            // SAFETY: `t.payload + 8 <= t.size`.
            unsafe { ptr::write_unaligned(n.add(t.payload as usize).cast::<*const u8>(), p) };
        }
        if !prev.is_null() {
            // SAFETY: `prev` has at least 16 bytes; offset 8 is `next`.
            unsafe { ptr::write_unaligned(prev.add(8).cast::<*mut u8>(), n) };
        } else {
            head = n;
        }
        prev = n;
        at += pad8(t.size as u64);
        if at > len {
            return MN_STATUS_INVALID_PARAMETER;
        }
    }
    // SAFETY: `a` is valid.
    unsafe { (*a).cmd_head.ptr = head.cast::<c_void>() };
    // SAFETY: `a` points to `UnixcallGenericObjCmdNoret` with rebuilt host list.
    unsafe { mn_wm_invoke(state.slot, a.cast::<c_void>()) }
}

#[cfg(test)]
mod tests {
    use super::super::htable::{mn_ht_bind, mn_ht_free, mn_ht_new};
    use super::super::loader::mn_wm_funcs;
    use super::super::marshal::{mn_wm_ring_end, set_test_arena_for_state};
    use super::super::types::{
        MN_OWN_PLUS1, MN_WM_SLOTS, MnHtRings, WmUnixFn, WmtConstMemoryPointer,
    };
    use super::*;
    use crate::ring::MnMark;
    use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64};

    static LAST_HEAD: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    unsafe extern "C-unwind" fn mock_encode_slot(params: *mut c_void) -> NtStatus {
        // SAFETY: `params` is `UnixcallGenericObjCmdNoret`.
        let a = unsafe { &*(params.cast::<UnixcallGenericObjCmdNoret>()) };
        LAST_HEAD.store(a.cmd_head.ptr.cast_mut(), Ordering::SeqCst);
        0
    }

    #[test]
    fn node_table_counts_and_encode_checks() {
        assert_eq!(BLIT_NODES.len(), 14);
        assert_eq!(COMPUTE_NODES.len(), 15);
        assert_eq!(RENDER_NODES.len(), 51);
        assert_eq!(RENDER_NODES.iter().filter(|n| n.size != 0).count(), 48);
        assert_eq!(RENDER_NODES[26].size, 0);
        assert_eq!(RENDER_NODES[27].size, 0);
        assert_eq!(RENDER_NODES[28].size, 0);
        assert_eq!(RENDER_NODES[13].elem, size_of::<WmtViewport>() as u8);
        assert_eq!(RENDER_NODES[14].elem, size_of::<WmtScissorRect>() as u8);
        assert!(nodes_for_slot(99).is_empty());

        let _guard = super::super::tests::test_lock();
        let prev_funcs = mn_wm_funcs.load(Ordering::Acquire);
        let mut table: [Option<WmUnixFn>; MN_WM_SLOTS] = [None; MN_WM_SLOTS];
        table[37] = Some(mock_encode_slot);
        mn_wm_funcs.store(table.as_mut_ptr(), Ordering::Release);

        unsafe extern "C" fn no_snap(
            _c: *mut c_void,
            _e: *mut c_void,
            _m: *mut MnMark,
            _cap: usize,
        ) -> usize {
            0
        }
        unsafe extern "C" fn all_pass(_c: *mut c_void, _m: *const MnMark, _n: usize) -> c_int {
            1
        }
        let rings = MnHtRings {
            ctx: ptr::null_mut(),
            snapshot: Some(no_snap),
            passed: Some(all_pass),
        };
        // SAFETY: `rings` is valid.
        let ht = unsafe { mn_ht_new(&raw const rings, None) };
        let mut ring_state = [0u64; 8];
        let dummy_obj = 0x1234_5678usize as *mut c_void;
        // SAFETY: Binding handle `(1, 1)` to `dummy_obj`.
        assert_eq!(
            unsafe {
                mn_ht_bind(
                    ht,
                    ring_state.as_mut_ptr().cast(),
                    (1u64 << 32) | 1,
                    MN_HK_OBJC,
                    dummy_obj,
                    MN_OWN_PLUS1,
                )
            },
            0
        );

        let mut ctx = MnWmCtx {
            ctx_id: 1,
            ht,
            failures: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            notify: AtomicPtr::new(ptr::null_mut()),
            d3d_removed: AtomicU32::new(0),
            refused_said: AtomicU32::new(0),
            nil_present_logs: AtomicU32::new(0),
        };

        // Build flat list with 1 compute SetBuffer node (type 4, size 40) + payload check via SetBytes (type 7, size 40).
        let mut flat = vec![0u8; 8 + 40 + 40 + 16];
        flat[0..4].copy_from_slice(&2u32.to_le_bytes());
        // Node 0: type 4 (SetBuffer), buffer handle at offset 16 = (1<<32)|1, index = 3 at offset 32.
        flat[8..10].copy_from_slice(&4u16.to_le_bytes());
        flat[8 + 16..8 + 24].copy_from_slice(&((1u64 << 32) | 1).to_le_bytes());
        flat[8 + 32] = 3;
        // Node 1: type 7 (SetBytes), bytes offset = 8 + 40 + 40 = 88 at offset 16, length = 4 at offset 24, index = 1 at offset 32.
        let n1 = 8 + 40;
        flat[n1..n1 + 2].copy_from_slice(&7u16.to_le_bytes());
        flat[n1 + 16..n1 + 24].copy_from_slice(&88u64.to_le_bytes());
        flat[n1 + 24..n1 + 32].copy_from_slice(&4u64.to_le_bytes());
        flat[n1 + 32] = 1;
        flat[88..92].copy_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd]);

        let mut param = UnixcallGenericObjCmdNoret {
            encoder: dummy_obj as usize as u64,
            cmd_head: WmtConstMemoryPointer { ptr: ptr::null() },
        };
        let mut state = MnWmState {
            c: &raw mut ctx,
            ring: ring_state.as_mut_ptr().cast(),
            slot: 37,
            call: ptr::null(),
            sync: 0,
            rec: ptr::null(),
            len: 0,
            pos: 0,
            p: (&raw mut param).cast(),
            status: 0,
            nholds: 0,
            holds: [super::super::types::MnWmHold {
                hold: ptr::null_mut(),
                ptr: ptr::null_mut(),
                blob: 0,
                offset: 0,
                len: 0,
                region: 0,
                taken: 0,
            }; super::super::types::MN_WM_MAX_HOLDS],
            prefix_hold: ptr::null_mut(),
            data: flat.as_mut_ptr(),
            data_len: flat.len() as u32,
            nregions: 0,
            regions: [super::super::types::MnWmHregion {
                host: ptr::null_mut(),
                guest: ptr::null(),
                scratch: ptr::null_mut(),
                len: 0,
                kind: 0,
                how: 0,
                f: ptr::null(),
            }; super::super::types::MN_WM_MAX_REGIONS],
            out_bytes: 0,
            out_kind: [0; super::super::types::MN_WM_MAX_OUTS],
            arena: ptr::null_mut(),
        };
        // SAFETY: Initialize arena on `ring_state` for `state`.
        unsafe { set_test_arena_for_state(&raw mut state, ring_state.as_mut_ptr().cast()) };

        LAST_HEAD.store(ptr::null_mut(), Ordering::SeqCst);
        // SAFETY: `state` is initialized with valid flat command list.
        assert_eq!(unsafe { mn_wm_encode(&raw mut state) }, 0);
        let head = LAST_HEAD.load(Ordering::SeqCst).cast::<u8>();
        assert!(!head.is_null());
        // SAFETY: `head` and `next` were allocated in `state.arena`.
        unsafe {
            assert_eq!(ptr::read_unaligned(head.cast::<u16>()), 4);
            assert_eq!(
                ptr::read_unaligned(head.add(16).cast::<*mut c_void>()),
                dummy_obj
            );
            let next = ptr::read_unaligned(head.add(8).cast::<*mut u8>());
            assert!(!next.is_null());
            assert_eq!(ptr::read_unaligned(next.cast::<u16>()), 7);
            let payload_ptr = ptr::read_unaligned(next.add(16).cast::<*const u8>());
            assert_eq!(
                core::slice::from_raw_parts(payload_ptr, 4),
                &[0xaa, 0xbb, 0xcc, 0xdd]
            );
            mn_wm_ring_end(ring_state.as_mut_ptr().cast());
            mn_ht_free(ht);
        }
        mn_wm_funcs.store(prev_funcs, Ordering::Release);
    }
}
