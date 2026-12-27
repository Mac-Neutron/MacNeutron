//! Winemetal command-node tables (`vm/metal/wm/cmdlist.c`).

use core::ffi::c_uint;
use core::mem::{offset_of, size_of};
use core::ptr;

use crate::types::{
    MnWmNode, WmtScissorRect, WmtViewport, WmtcmdBase, WmtcmdBlitCopyFromBufferToBuffer,
    WmtcmdBlitCopyFromBufferToTexture, WmtcmdBlitCopyFromBufferToTextureWithBlitOption,
    WmtcmdBlitCopyFromTextureToBuffer, WmtcmdBlitCopyFromTextureToBufferWithBlitOption,
    WmtcmdBlitCopyFromTextureToTexture, WmtcmdBlitCopyTexture, WmtcmdBlitFenceOp,
    WmtcmdBlitFillbuffer, WmtcmdBlitGenerateMipmaps, WmtcmdBlitResetcommands,
    WmtcmdBlitResolvecounters, WmtcmdComputeDispatch, WmtcmdComputeDispatchIndirect,
    WmtcmdComputeExecutecommands, WmtcmdComputeExecutecommandsIndirect, WmtcmdComputeFenceOp,
    WmtcmdComputeMemoryBarrier, WmtcmdComputeSetbuffer, WmtcmdComputeSetbufferoffset,
    WmtcmdComputeSetbytes, WmtcmdComputeSetpso, WmtcmdComputeSettexture, WmtcmdComputeUseresource,
    WmtcmdRenderDispatchThreadsPerTile, WmtcmdRenderDraw, WmtcmdRenderDrawIndexed,
    WmtcmdRenderDrawIndexedIndirect, WmtcmdRenderDrawIndirect, WmtcmdRenderDrawMeshthreadgroups,
    WmtcmdRenderDrawMeshthreadgroupsIndirect, WmtcmdRenderDxmtGeometryDraw,
    WmtcmdRenderDxmtGeometryDrawIndexed, WmtcmdRenderDxmtGeometryDrawIndexedIndirect,
    WmtcmdRenderDxmtGeometryDrawIndirect, WmtcmdRenderDxmtTessellationMeshDraw,
    WmtcmdRenderDxmtTessellationMeshDrawIndexed,
    WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect,
    WmtcmdRenderDxmtTessellationMeshDrawIndirect, WmtcmdRenderExecutecommands,
    WmtcmdRenderExecutecommandsIndirect, WmtcmdRenderFenceOp, WmtcmdRenderMemoryBarrier,
    WmtcmdRenderSetblendcolor, WmtcmdRenderSetbuffer, WmtcmdRenderSetbufferoffset,
    WmtcmdRenderSetbytes, WmtcmdRenderSetdepthstencilstate, WmtcmdRenderSetdsso,
    WmtcmdRenderSetpso, WmtcmdRenderSetrasterizerstate, WmtcmdRenderSetsampler,
    WmtcmdRenderSetscissorrect, WmtcmdRenderSetscissorrects, WmtcmdRenderSetstencilref,
    WmtcmdRenderSettexture, WmtcmdRenderSetviewport, WmtcmdRenderSetviewports,
    WmtcmdRenderSetvisibilitymode, WmtcmdRenderUseresource,
};

const fn empty() -> MnWmNode {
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
    payload: usize,
    count: usize,
    count_width: usize,
    elem: usize,
) -> MnWmNode {
    MnWmNode {
        size: size as u16,
        nhandles: 0,
        handles: [0; 4],
        payload: payload as u8,
        count: count as u8,
        count_width: count_width as u8,
        elem: elem as u8,
    }
}

static BLIT: [MnWmNode; 14] = [
    // 0: WMTBlitCommandNop
    node_n(size_of::<WmtcmdBase>()),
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

static COMPUTE: [MnWmNode; 15] = [
    // 0: WMTComputeCommandNop
    node_n(size_of::<WmtcmdBase>()),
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
        8,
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

static RENDER: [MnWmNode; 51] = [
    // 0: WMTRenderCommandNop
    node_n(size_of::<WmtcmdBase>()),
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
        8,
        1,
    ),
    // 12: WMTRenderCommandSetRasterizerState
    node_n(size_of::<WmtcmdRenderSetrasterizerstate>()),
    // 13: WMTRenderCommandSetViewports
    node_np(
        size_of::<WmtcmdRenderSetviewports>(),
        offset_of!(WmtcmdRenderSetviewports, viewports),
        offset_of!(WmtcmdRenderSetviewports, viewport_count),
        1,
        size_of::<WmtViewport>(),
    ),
    // 14: WMTRenderCommandSetScissorRects
    node_np(
        size_of::<WmtcmdRenderSetscissorrects>(),
        offset_of!(WmtcmdRenderSetscissorrects, scissor_rects),
        offset_of!(WmtcmdRenderSetscissorrects, rect_count),
        1,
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
    // 26..=28: Unused0..=Unused2
    empty(),
    empty(),
    empty(),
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
        8,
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

/// Returns the node descriptor table and count for command encoder slot `36`, `37`, or `38`.
///
/// # Safety
/// `ntypes` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_nodes(slot: c_uint, ntypes: *mut c_uint) -> *const MnWmNode {
    let (ptr, len) = match slot {
        36 => (BLIT.as_ptr(), BLIT.len() as c_uint),
        37 => (COMPUTE.as_ptr(), COMPUTE.len() as c_uint),
        38 => (RENDER.as_ptr(), RENDER.len() as c_uint),
        _ => (ptr::null(), 0),
    };
    // SAFETY: Caller guarantees `ntypes` is valid.
    unsafe { *ntypes = len };
    ptr
}

/// Reads the payload byte length of `node` using descriptor `t`.
///
/// # Safety
/// `t` and `node` must point to valid `MnWmNode` and command node bytes of at least `t.size`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_node_payload(t: *const MnWmNode, node: *const u8) -> u64 {
    // SAFETY: Caller guarantees `t` and `node` are valid.
    unsafe {
        let t = &*t;
        if t.payload == 0 {
            return 0;
        }
        let mut n = 0u64;
        ptr::copy_nonoverlapping(
            node.add(t.count as usize),
            (&raw mut n).cast::<u8>(),
            t.count_width as usize,
        );
        n * (t.elem as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AlignU64, WmtMemPtr};

    #[test]
    fn table_counts_and_payload_sizes() {
        let mut n = 0u32;
        // SAFETY: `n` is a valid stack pointer.
        unsafe {
            assert!(!mn_wm_nodes(36, &raw mut n).is_null());
            assert_eq!(n, 14);
            let comp = mn_wm_nodes(37, &raw mut n);
            assert!(!comp.is_null());
            assert_eq!(n, 15);
            assert_eq!(
                (*comp.add(14)).size,
                size_of::<WmtcmdComputeExecutecommandsIndirect>() as u16
            );
            let render = mn_wm_nodes(38, &raw mut n);
            assert!(!render.is_null());
            assert_eq!(n, 51);

            assert_eq!((*render.add(26)).size, 0);
            assert_eq!((*render.add(27)).size, 0);
            assert_eq!((*render.add(28)).size, 0);
            assert_ne!((*render.add(49)).size, 0);
            assert_eq!(
                (*render.add(50)).size,
                size_of::<WmtcmdRenderExecutecommandsIndirect>() as u16
            );

            let cmd = WmtcmdRenderSetviewports {
                h: WmtcmdBase {
                    cmd_type: 13,
                    reserved: [0; 3],
                    next: WmtMemPtr::ZERO,
                },
                viewports: WmtMemPtr::ZERO,
                viewport_count: 3,
            };
            assert_eq!(
                mn_wm_node_payload(render.add(13), (&raw const cmd).cast()),
                3 * size_of::<WmtViewport>() as u64
            );

            let bytes_cmd = WmtcmdComputeSetbytes {
                h: WmtcmdBase {
                    cmd_type: 7,
                    reserved: [0; 3],
                    next: WmtMemPtr::ZERO,
                },
                bytes: WmtMemPtr::ZERO,
                length: AlignU64(128),
                index: 0,
            };
            let comp = mn_wm_nodes(37, &raw mut n);
            assert_eq!(
                mn_wm_node_payload(comp.add(7), (&raw const bytes_cmd).cast()),
                128
            );
        }
    }
}
