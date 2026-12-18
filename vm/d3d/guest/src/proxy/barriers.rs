//! Translates D3D12 enhanced barriers (`ID3D12GraphicsCommandList7::Barrier`) into
//! legacy `D3D12_RESOURCE_BARRIER` transitions (`d3d12_barrier_legacy.hpp`).

use core::ffi::c_void;

pub const D3D12_BARRIER_SYNC_NONE: u32 = 0;

pub const D3D12_BARRIER_ACCESS_VERTEX_BUFFER: u32 = 0x1;
pub const D3D12_BARRIER_ACCESS_CONSTANT_BUFFER: u32 = 0x2;
pub const D3D12_BARRIER_ACCESS_INDEX_BUFFER: u32 = 0x4;
pub const D3D12_BARRIER_ACCESS_RENDER_TARGET: u32 = 0x8;
pub const D3D12_BARRIER_ACCESS_UNORDERED_ACCESS: u32 = 0x10;
pub const D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub const D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
pub const D3D12_BARRIER_ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub const D3D12_BARRIER_ACCESS_STREAM_OUTPUT: u32 = 0x100;
pub const D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub const D3D12_BARRIER_ACCESS_COPY_DEST: u32 = 0x400;
pub const D3D12_BARRIER_ACCESS_COPY_SOURCE: u32 = 0x800;
pub const D3D12_BARRIER_ACCESS_RESOLVE_DEST: u32 = 0x1000;
pub const D3D12_BARRIER_ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
pub const D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE: u32 = 0x1_0000;
pub const D3D12_BARRIER_ACCESS_NO_ACCESS: u32 = 0x8000_0000;

pub const D3D12_RESOURCE_STATE_COMMON: u32 = 0x0;
pub const D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER: u32 = 0x1;
pub const D3D12_RESOURCE_STATE_INDEX_BUFFER: u32 = 0x2;
pub const D3D12_RESOURCE_STATE_RENDER_TARGET: u32 = 0x4;
pub const D3D12_RESOURCE_STATE_UNORDERED_ACCESS: u32 = 0x8;
pub const D3D12_RESOURCE_STATE_DEPTH_WRITE: u32 = 0x10;
pub const D3D12_RESOURCE_STATE_DEPTH_READ: u32 = 0x20;
pub const D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
pub const D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE: u32 = 0x80;
pub const D3D12_RESOURCE_STATE_STREAM_OUT: u32 = 0x100;
pub const D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT: u32 = 0x200;
pub const D3D12_RESOURCE_STATE_COPY_DEST: u32 = 0x400;
pub const D3D12_RESOURCE_STATE_COPY_SOURCE: u32 = 0x800;
pub const D3D12_RESOURCE_STATE_RESOLVE_DEST: u32 = 0x1000;
pub const D3D12_RESOURCE_STATE_RESOLVE_SOURCE: u32 = 0x2000;
pub const D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE: u32 = 0x100_0000;

pub const D3D12_BARRIER_TYPE_GLOBAL: u32 = 0;
pub const D3D12_BARRIER_TYPE_TEXTURE: u32 = 1;
pub const D3D12_BARRIER_TYPE_BUFFER: u32 = 2;

pub const D3D12_RESOURCE_BARRIER_TYPE_TRANSITION: u32 = 0;
pub const D3D12_RESOURCE_BARRIER_TYPE_ALIASING: u32 = 1;
pub const D3D12_RESOURCE_BARRIER_TYPE_UAV: u32 = 2;
pub const D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES: u32 = 0xFFFF_FFFF;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12GlobalBarrier {
    pub sync_before: u32,
    pub sync_after: u32,
    pub access_before: u32,
    pub access_after: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12TextureBarrier {
    pub sync_before: u32,
    pub sync_after: u32,
    pub access_before: u32,
    pub access_after: u32,
    pub layout_before: u32,
    pub layout_after: u32,
    pub p_resource: *mut c_void,
    pub subresources_rest: [u32; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12BufferBarrier {
    pub sync_before: u32,
    pub sync_after: u32,
    pub access_before: u32,
    pub access_after: u32,
    pub p_resource: *mut c_void,
    pub offset: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union D3d12BarrierGroupPtr {
    pub global: *const D3d12GlobalBarrier,
    pub texture: *const D3d12TextureBarrier,
    pub buffer: *const D3d12BufferBarrier,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12BarrierGroup {
    pub r#type: u32,
    pub num_barriers: u32,
    pub barriers: D3d12BarrierGroupPtr,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12ResourceTransitionBarrier {
    pub p_resource: *mut c_void,
    pub subresource: u32,
    pub state_before: u32,
    pub state_after: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12ResourceAliasingBarrier {
    pub p_resource_before: *mut c_void,
    pub p_resource_after: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12ResourceUavBarrier {
    pub p_resource: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union D3d12ResourceBarrierUnion {
    pub transition: D3d12ResourceTransitionBarrier,
    pub aliasing: D3d12ResourceAliasingBarrier,
    pub uav: D3d12ResourceUavBarrier,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d12ResourceBarrier {
    pub r#type: u32,
    pub flags: u32,
    pub u: D3d12ResourceBarrierUnion,
}

const _: () = {
    assert!(core::mem::size_of::<D3d12GlobalBarrier>() == 16);
    assert!(core::mem::offset_of!(D3d12TextureBarrier, p_resource) == 24);
    assert!(core::mem::offset_of!(D3d12BufferBarrier, p_resource) == 16);
    assert!(core::mem::offset_of!(D3d12BarrierGroup, barriers) == 8);
    assert!(core::mem::offset_of!(D3d12ResourceBarrier, u) == 8);
};

fn legacy_state(access: u32) -> (u32, bool) {
    const TABLE: [(u32, u32); 14] = [
        (
            D3D12_BARRIER_ACCESS_VERTEX_BUFFER | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER,
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        ),
        (
            D3D12_BARRIER_ACCESS_INDEX_BUFFER,
            D3D12_RESOURCE_STATE_INDEX_BUFFER,
        ),
        (
            D3D12_BARRIER_ACCESS_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        ),
        (
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ),
        (
            D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
        ),
        (
            D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ,
            D3D12_RESOURCE_STATE_DEPTH_READ,
        ),
        (
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ),
        (
            D3D12_BARRIER_ACCESS_STREAM_OUTPUT,
            D3D12_RESOURCE_STATE_STREAM_OUT,
        ),
        (
            D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        ),
        (
            D3D12_BARRIER_ACCESS_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
        ),
        (
            D3D12_BARRIER_ACCESS_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        ),
        (
            D3D12_BARRIER_ACCESS_RESOLVE_DEST,
            D3D12_RESOURCE_STATE_RESOLVE_DEST,
        ),
        (
            D3D12_BARRIER_ACCESS_RESOLVE_SOURCE,
            D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
        ),
        (
            D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        ),
    ];
    let mut left = access;
    let mut state = 0u32;
    for &(acc, st) in &TABLE {
        if (left & acc) != 0 {
            state |= st;
            left &= !acc;
        }
    }
    (state, left == 0)
}

#[inline]
fn read_only_access(access: u32) -> bool {
    const READS: u32 = D3D12_BARRIER_ACCESS_VERTEX_BUFFER
        | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER
        | D3D12_BARRIER_ACCESS_INDEX_BUFFER
        | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ
        | D3D12_BARRIER_ACCESS_SHADER_RESOURCE
        | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT
        | D3D12_BARRIER_ACCESS_COPY_SOURCE
        | D3D12_BARRIER_ACCESS_RESOLVE_SOURCE
        | D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE;
    access != 0 && (access & !READS) == 0
}

#[inline]
fn any_resource_barrier() -> D3d12ResourceBarrier {
    D3d12ResourceBarrier {
        r#type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        flags: 0,
        u: D3d12ResourceBarrierUnion {
            aliasing: D3d12ResourceAliasingBarrier {
                p_resource_before: core::ptr::null_mut(),
                p_resource_after: core::ptr::null_mut(),
            },
        },
    }
}

#[inline]
fn uav_barrier(resource: *mut c_void) -> D3d12ResourceBarrier {
    D3d12ResourceBarrier {
        r#type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        flags: 0,
        u: D3d12ResourceBarrierUnion {
            uav: D3d12ResourceUavBarrier {
                p_resource: resource,
            },
        },
    }
}

fn legacy_resource_barrier(
    sync_before: u32,
    before: u32,
    after: u32,
    resource: *mut c_void,
    out: &mut Vec<D3d12ResourceBarrier>,
) {
    if sync_before == D3D12_BARRIER_SYNC_NONE {
        return;
    }
    if before == D3D12_BARRIER_ACCESS_NO_ACCESS {
        out.push(any_resource_barrier());
        return;
    }
    let (state_before, known_before) = legacy_state(before);
    let (state_after, known_after) = if after == D3D12_BARRIER_ACCESS_NO_ACCESS {
        (D3D12_RESOURCE_STATE_COMMON, true)
    } else {
        legacy_state(after)
    };
    if !known_before || !known_after {
        out.push(any_resource_barrier());
    } else if before == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
        && after == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
    {
        out.push(uav_barrier(resource));
    } else {
        out.push(D3d12ResourceBarrier {
            r#type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            flags: 0,
            u: D3d12ResourceBarrierUnion {
                transition: D3d12ResourceTransitionBarrier {
                    p_resource: resource,
                    subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    state_before,
                    state_after,
                },
            },
        });
    }
}

/// Translates `groups[..group_count]` into legacy `D3d12ResourceBarrier` items appended to `out`.
///
/// # Safety
/// If `group_count > 0`, `groups` and each typed `barriers` array within must be valid for read.
pub unsafe fn legacy_barriers(
    group_count: u32,
    groups: *const D3d12BarrierGroup,
    out: &mut Vec<D3d12ResourceBarrier>,
) {
    out.clear();
    if groups.is_null() {
        return;
    }
    for g in 0..group_count as usize {
        // SAFETY: `g < group_count`.
        let group = unsafe { &*groups.add(g) };
        for i in 0..group.num_barriers as usize {
            match group.r#type {
                D3D12_BARRIER_TYPE_GLOBAL => {
                    let p = unsafe { group.barriers.global };
                    if p.is_null() {
                        break;
                    }
                    let b = unsafe { &*p.add(i) };
                    let reads = read_only_access(b.access_before);
                    if b.sync_before == D3D12_BARRIER_SYNC_NONE
                        || (reads
                            && (read_only_access(b.access_after)
                                || b.access_after == D3D12_BARRIER_ACCESS_NO_ACCESS))
                    {
                        continue;
                    }
                    let uav = b.access_before == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                        || (reads && b.access_after == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
                    out.push(if uav {
                        uav_barrier(core::ptr::null_mut())
                    } else {
                        any_resource_barrier()
                    });
                }
                D3D12_BARRIER_TYPE_TEXTURE => {
                    let p = unsafe { group.barriers.texture };
                    if p.is_null() {
                        break;
                    }
                    let b = unsafe { &*p.add(i) };
                    legacy_resource_barrier(
                        b.sync_before,
                        b.access_before,
                        b.access_after,
                        b.p_resource,
                        out,
                    );
                }
                D3D12_BARRIER_TYPE_BUFFER => {
                    let p = unsafe { group.barriers.buffer };
                    if p.is_null() {
                        break;
                    }
                    let b = unsafe { &*p.add(i) };
                    legacy_resource_barrier(
                        b.sync_before,
                        b.access_before,
                        b.access_after,
                        b.p_resource,
                        out,
                    );
                }
                _ => out.push(any_resource_barrier()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_uav_transition_and_noop_barriers() {
        let res = 0x1234_usize as *mut c_void;
        let tex = [
            D3d12TextureBarrier {
                sync_before: D3D12_BARRIER_SYNC_NONE,
                sync_after: 1,
                access_before: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                access_after: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                layout_before: 0,
                layout_after: 0,
                p_resource: res,
                subresources_rest: [0; 7],
            },
            D3d12TextureBarrier {
                sync_before: 1,
                sync_after: 1,
                access_before: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                access_after: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                layout_before: 0,
                layout_after: 0,
                p_resource: res,
                subresources_rest: [0; 7],
            },
            D3d12TextureBarrier {
                sync_before: 1,
                sync_after: 1,
                access_before: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                access_after: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                layout_before: 0,
                layout_after: 0,
                p_resource: res,
                subresources_rest: [0; 7],
            },
        ];
        let grp = D3d12BarrierGroup {
            r#type: D3D12_BARRIER_TYPE_TEXTURE,
            num_barriers: tex.len() as u32,
            barriers: D3d12BarrierGroupPtr {
                texture: tex.as_ptr(),
            },
        };
        let mut out = Vec::new();
        unsafe { legacy_barriers(1, &raw const grp, &mut out) };
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].r#type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
        assert_eq!(unsafe { out[0].u.uav.p_resource }, res);
        assert_eq!(out[1].r#type, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION);
        let tr = unsafe { out[1].u.transition };
        assert_eq!(tr.state_before, D3D12_RESOURCE_STATE_RENDER_TARGET);
        assert_eq!(
            tr.state_after,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        );
    }
}
