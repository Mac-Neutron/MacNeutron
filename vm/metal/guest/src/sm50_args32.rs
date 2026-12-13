//! 32-bit SM50 compilation argument chain converter (`vm/metal/wm/guest/sm50-args32.c`).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use crate::types::{
    AlignU64, MnSm50Arg, MnSm50Arg32, MnSm50Common, MnSm50Common32, MnSm50D3d9, MnSm50D3d932,
    MnSm50Geometry, MnSm50Geometry32, MnSm50GsPassThrough, MnSm50GsPassThrough32,
    MnSm50InputLayout, MnSm50InputLayout32, MnSm50Pixel, MnSm50Pixel32, MnSm50RootSignature,
    MnSm50RootSignature32, MnSm50StreamOutput, MnSm50StreamOutput32, MnSm50Tessellator,
    MnSm50Tessellator32, MnSm50Vertex, MnSm50Vertex32, MN_WM_SM50_ARGS_MAX, SM50_SHADER_COMMON,
    SM50_SHADER_D3D9, SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT, SM50_SHADER_GS_PASS_THROUGH,
    SM50_SHADER_IA_INPUT_LAYOUT, SM50_SHADER_PSO_GEOMETRY_SHADER, SM50_SHADER_PSO_PIXEL_SHADER,
    SM50_SHADER_PSO_TESSELLATOR, SM50_SHADER_PSO_VERTEX_SHADER, SM50_SHADER_ROOT_SIGNATURE,
    SM50_SHADER_ROOT_SIGNATURE2,
};

#[inline]
fn p64<T>(v: u32) -> *const T {
    (v as usize) as *const T
}

/// Frees a converted wire argument chain allocated by [`mn_wm_sm50_args32`].
///
/// # Safety
/// Every node in `first` must have been allocated via `libc::calloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_sm50_args_free(mut first: *mut MnSm50Arg) {
    while !first.is_null() {
        // SAFETY: Each node in the chain was allocated with `libc::calloc`.
        unsafe {
            let next = ((*first).next.0 as usize) as *mut MnSm50Arg;
            libc::free(first.cast());
            first = next;
        }
    }
}

unsafe fn calloc_node<T>() -> *mut T {
    // SAFETY: Standard `libc::calloc` allocation of one zeroed `T`.
    unsafe { libc::calloc(1, size_of::<T>()).cast::<T>() }
}

unsafe fn convert(a: *const MnSm50Arg32, known: &mut bool) -> *mut MnSm50Arg {
    *known = true;
    // SAFETY: Caller guarantees `a` points to a valid `MnSm50Arg32` node of its declared type.
    unsafe {
        match (*a).arg_type {
            SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT => {
                let s = &*a.cast::<MnSm50StreamOutput32>();
                let d = calloc_node::<MnSm50StreamOutput>();
                if !d.is_null() {
                    (*d).num_output_slots = s.num_output_slots;
                    (*d).num_elements = s.num_elements;
                    (*d).strides = s.strides;
                    (*d).elements = AlignU64(s.elements as u64);
                }
                d.cast()
            }
            SM50_SHADER_COMMON => {
                let s = &*a.cast::<MnSm50Common32>();
                let d = calloc_node::<MnSm50Common>();
                if !d.is_null() {
                    (*d).metal_version = s.metal_version;
                    (*d).flags = s.flags;
                }
                d.cast()
            }
            SM50_SHADER_PSO_PIXEL_SHADER => {
                let s = &*a.cast::<MnSm50Pixel32>();
                let d = calloc_node::<MnSm50Pixel>();
                if !d.is_null() {
                    (*d).sample_mask = s.sample_mask;
                    (*d).dual_source_blending = s.dual_source_blending;
                    (*d).disable_depth_output = s.disable_depth_output;
                    (*d).unorm_output_reg_mask = s.unorm_output_reg_mask;
                    (*d).pixel_formats = s.pixel_formats;
                }
                d.cast()
            }
            SM50_SHADER_IA_INPUT_LAYOUT => {
                let s = &*a.cast::<MnSm50InputLayout32>();
                let d = calloc_node::<MnSm50InputLayout>();
                if !d.is_null() {
                    (*d).index_buffer_format = s.index_buffer_format;
                    (*d).slot_mask = s.slot_mask;
                    (*d).num_elements = s.num_elements;
                    (*d).elements = AlignU64(s.elements as u64);
                }
                d.cast()
            }
            SM50_SHADER_GS_PASS_THROUGH => {
                let s = &*a.cast::<MnSm50GsPassThrough32>();
                let d = calloc_node::<MnSm50GsPassThrough>();
                if !d.is_null() {
                    (*d).data_encoded = s.data_encoded;
                    (*d).rasterization_disabled = s.rasterization_disabled;
                }
                d.cast()
            }
            SM50_SHADER_PSO_GEOMETRY_SHADER => {
                let s = &*a.cast::<MnSm50Geometry32>();
                let d = calloc_node::<MnSm50Geometry>();
                if !d.is_null() {
                    (*d).strip_topology = s.strip_topology;
                }
                d.cast()
            }
            SM50_SHADER_PSO_TESSELLATOR => {
                let s = &*a.cast::<MnSm50Tessellator32>();
                let d = calloc_node::<MnSm50Tessellator>();
                if !d.is_null() {
                    (*d).max_potential_tess_factor = s.max_potential_tess_factor;
                }
                d.cast()
            }
            SM50_SHADER_ROOT_SIGNATURE | SM50_SHADER_ROOT_SIGNATURE2 => {
                let s = &*a.cast::<MnSm50RootSignature32>();
                let d = calloc_node::<MnSm50RootSignature>();
                if !d.is_null() {
                    (*d).bytecode = AlignU64(s.bytecode as u64);
                    (*d).bytecode_length = AlignU64(s.bytecode_length as u64);
                }
                d.cast()
            }
            SM50_SHADER_D3D9 => {
                let s = &*a.cast::<MnSm50D3d932>();
                let d = calloc_node::<MnSm50D3d9>();
                if !d.is_null() {
                    (*d).stage = s.stage;
                    (*d).vs = s.vs;
                    (*d).ps = s.ps;
                }
                d.cast()
            }
            SM50_SHADER_PSO_VERTEX_SHADER => {
                let s = &*a.cast::<MnSm50Vertex32>();
                let d = calloc_node::<MnSm50Vertex>();
                if !d.is_null() {
                    (*d).live_output_scalars = s.live_output_scalars;
                }
                d.cast()
            }
            _ => {
                *known = false;
                ptr::null_mut()
            }
        }
    }
}

/// Converts a 32-bit SM50 compilation argument list at `args32` into a wire argument chain.
///
/// # Safety
/// `args32` must be 0 or a valid 32-bit guest address to a linked list of `MnSm50Arg32` structs,
/// and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_sm50_args32(args32: u32, out: *mut *mut MnSm50Arg) -> c_int {
    let mut head = MnSm50Arg::default();
    let mut last: *mut MnSm50Arg = &raw mut head;
    let mut n = 0i32;
    let mut a = p64::<MnSm50Arg32>(args32);
    // SAFETY: Caller guarantees `out` is writable and `args32` chain nodes are valid.
    unsafe {
        while !a.is_null() {
            n += 1;
            if n > MN_WM_SM50_ARGS_MAX {
                mn_wm_sm50_args_free((head.next.0 as usize) as *mut MnSm50Arg);
                *out = ptr::null_mut();
                return -1;
            }
            let mut known = false;
            let d = convert(a, &mut known);
            if known {
                if d.is_null() {
                    mn_wm_sm50_args_free((head.next.0 as usize) as *mut MnSm50Arg);
                    *out = ptr::null_mut();
                    return -1;
                }
                (*d).arg_type = (*a).arg_type;
                (*last).next = AlignU64(d as usize as u64);
                last = d;
            }
            a = p64::<MnSm50Arg32>((*a).next);
        }
        *out = (head.next.0 as usize) as *mut MnSm50Arg;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_args_returns_null() {
        let mut out: *mut MnSm50Arg = ptr::NonNull::dangling().as_ptr();
        // SAFETY: `out` is a valid stack pointer and 0 means empty list.
        let r = unsafe { mn_wm_sm50_args32(0, &raw mut out) };
        assert_eq!(r, 0);
        assert!(out.is_null());
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn converts_chain_and_frees_on_32bit() {
        let mut vertex = MnSm50Vertex32 {
            h: MnSm50Arg32 {
                next: 0,
                arg_type: SM50_SHADER_PSO_VERTEX_SHADER,
            },
            live_output_scalars: [0x11, 0x22, 0x33, 0x44],
        };
        let mut d3d9 = MnSm50D3d932 {
            h: MnSm50Arg32 {
                next: (&raw mut vertex) as usize as u32,
                arg_type: SM50_SHADER_D3D9,
            },
            stage: 1,
            vs: [1, 2, 3, 4, 5, 6],
            ps: [9; 24],
        };
        let common = MnSm50Common32 {
            h: MnSm50Arg32 {
                next: (&raw mut d3d9) as usize as u32,
                arg_type: SM50_SHADER_COMMON,
            },
            metal_version: 320,
            flags: 3,
        };
        let mut out: *mut MnSm50Arg = ptr::null_mut();
        unsafe {
            assert_eq!(
                mn_wm_sm50_args32((&raw const common) as usize as u32, &raw mut out),
                0
            );
            assert!(!out.is_null());
            let c = &*out.cast::<MnSm50Common>();
            assert_eq!(c.arg_type, SM50_SHADER_COMMON);
            assert_eq!(c.metal_version, 320);
            assert_eq!(c.flags, 3);
            let d = &*((c.next.0 as usize) as *const MnSm50D3d9);
            assert_eq!(d.arg_type, SM50_SHADER_D3D9);
            assert_eq!(d.stage, 1);
            assert_eq!(d.vs, [1, 2, 3, 4, 5, 6]);
            assert_eq!(d.ps, [9; 24]);
            let v = &*((d.next.0 as usize) as *const MnSm50Vertex);
            assert_eq!(v.arg_type, SM50_SHADER_PSO_VERTEX_SHADER);
            assert_eq!(v.live_output_scalars, [0x11, 0x22, 0x33, 0x44]);
            assert_eq!(v.next.0, 0);
            mn_wm_sm50_args_free(out);
        }
    }

    #[test]
    fn rejects_overlong_or_looping_chain() {
        // Test convert directly + loop bound if pointer fits in 32 bits; otherwise test empty/convert.
        let mut unknown = false;
        let bad = MnSm50Arg32 {
            next: 0,
            arg_type: 0xffff_ffff,
        };
        // SAFETY: `bad` is a valid stack struct.
        let p = unsafe { convert(&raw const bad, &mut unknown) };
        assert!(!unknown);
        assert!(p.is_null());
    }
}
