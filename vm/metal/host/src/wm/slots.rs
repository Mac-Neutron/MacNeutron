//! Host-side special slots (`vm/metal/wm/slots.c`): SM50 (74-88), enumerate (91),
//! function constants (98), and cache/capture paths (54, 112, 113, 115, 117, 119).

use core::ffi::{c_char, c_int, c_void, CStr};
use core::mem::{offset_of, size_of};
use core::ptr;
use std::sync::OnceLock;

use super::htable::{mn_ht_get, mn_ht_release};
use super::invoke::mn_wm_invoke;
use super::marshal::{mn_wm_alloc, mn_wm_bind_out, mn_wm_take};
use super::types::{
    MnHandle, MnHkind, MnSm50Common, MnSm50Compile, MnSm50Compile2, MnSm50D3d9, MnSm50Geometry,
    MnSm50GsPassThrough, MnSm50InputLayout, MnSm50Pixel, MnSm50RootSignature, MnSm50StreamOutput,
    MnSm50Tessellator, MnSm50Vertex, MnWmState, MtlShaderReflection, MtlSm50ShaderArgument,
    NtStatus,
    Sm50CompiledBitcode, Sm50DestroyBitcodeParams, Sm50DestroyParams, Sm50FreeErrorParams,
    Sm50GetArgumentsInfoParams, Sm50GetCompiledBitcodeParams, Sm50GetErrorMessageParams,
    Sm50IaInputElement, Sm50InitializeParams, Sm50StreamOutputElement, UnixcallCacheAllocInit,
    UnixcallEnumerate, UnixcallMtlBinaryArchiveSerialize, UnixcallMtlCaptureManagerStartCapture,
    UnixcallMtlDeviceNewBinaryArchive, UnixcallMtlLibraryNewFunctionWithConstants,
    UnixcallSetMetalCachePath, WmtCaptureInfo, WmtFunctionConstant, MN_HK_OBJC, MN_HK_SM50_BITCODE,
    MN_HK_SM50_ERROR, MN_HK_SM50_SHADER, MN_OWN_AUTORELEASED, MN_OWN_PLUS1,
    MN_STATUS_INVALID_HANDLE, MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_IMPLEMENTED,
    MN_STATUS_UNSUCCESSFUL, SM50_SHADER_COMMON, SM50_SHADER_D3D9,
    SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT, SM50_SHADER_GS_PASS_THROUGH,
    SM50_SHADER_IA_INPUT_LAYOUT, SM50_SHADER_PSO_GEOMETRY_SHADER, SM50_SHADER_PSO_PIXEL_SHADER,
    SM50_SHADER_PSO_TESSELLATOR, SM50_SHADER_PSO_VERTEX_SHADER, SM50_SHADER_ROOT_SIGNATURE,
    SM50_SHADER_ROOT_SIGNATURE2, WMF_IN,
    WMF_OUT, WMF_STR_IN,
};

const MAX_ARGS: u32 = 64;
const MAX_LOGS: u64 = 64;

#[inline]
const fn pad8(n: u64) -> u64 {
    (n + 7) & !7
}

#[derive(Clone, Copy)]
struct CompileLayout {
    shaders: u8,
    args: u8,
    name: u8,
    bitcode: u8,
    error: u8,
    ret: u8,
}

const COMPILE_ONE: CompileLayout = CompileLayout {
    shaders: 1,
    args: offset_of!(MnSm50Compile, args) as u8,
    name: offset_of!(MnSm50Compile, func_name) as u8,
    bitcode: offset_of!(MnSm50Compile, bitcode) as u8,
    error: offset_of!(MnSm50Compile, error) as u8,
    ret: offset_of!(MnSm50Compile, ret) as u8,
};

const COMPILE_TWO: CompileLayout = CompileLayout {
    shaders: 2,
    args: offset_of!(MnSm50Compile2, args) as u8,
    name: offset_of!(MnSm50Compile2, func_name) as u8,
    bitcode: offset_of!(MnSm50Compile2, bitcode) as u8,
    error: offset_of!(MnSm50Compile2, error) as u8,
    ret: offset_of!(MnSm50Compile2, ret) as u8,
};

const fn compile_layout(slot: u32) -> Option<&'static CompileLayout> {
    match slot {
        76 => Some(&COMPILE_ONE),
        81 | 82 | 84 | 85 => Some(&COMPILE_TWO),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct ArgType {
    size: u8,
    payload: u8,
    count: u8,
    count_width: u8,
    elem: u8,
}

const ARG_EMPTY: ArgType = ArgType {
    size: 0,
    payload: 0,
    count: 0,
    count_width: 0,
    elem: 0,
};

const fn arg_plain(size: usize) -> ArgType {
    ArgType {
        size: size as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    }
}

const ARG_TYPES: [ArgType; 12] = [
    // 0: unused
    ARG_EMPTY,
    // 1: SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT
    ArgType {
        size: size_of::<MnSm50StreamOutput>() as u8,
        payload: offset_of!(MnSm50StreamOutput, elements) as u8,
        count: offset_of!(MnSm50StreamOutput, num_elements) as u8,
        count_width: 4,
        elem: size_of::<Sm50StreamOutputElement>() as u8,
    },
    // 2: SM50_SHADER_COMMON
    arg_plain(size_of::<MnSm50Common>()),
    // 3: SM50_SHADER_PSO_PIXEL_SHADER
    arg_plain(size_of::<MnSm50Pixel>()),
    // 4: SM50_SHADER_IA_INPUT_LAYOUT
    ArgType {
        size: size_of::<MnSm50InputLayout>() as u8,
        payload: offset_of!(MnSm50InputLayout, elements) as u8,
        count: offset_of!(MnSm50InputLayout, num_elements) as u8,
        count_width: 4,
        elem: size_of::<Sm50IaInputElement>() as u8,
    },
    // 5: SM50_SHADER_GS_PASS_THROUGH
    arg_plain(size_of::<MnSm50GsPassThrough>()),
    // 6: SM50_SHADER_PSO_GEOMETRY_SHADER
    arg_plain(size_of::<MnSm50Geometry>()),
    // 7: SM50_SHADER_PSO_TESSELLATOR
    arg_plain(size_of::<MnSm50Tessellator>()),
    // 8: SM50_SHADER_ROOT_SIGNATURE
    ArgType {
        size: size_of::<MnSm50RootSignature>() as u8,
        payload: offset_of!(MnSm50RootSignature, bytecode) as u8,
        count: offset_of!(MnSm50RootSignature, bytecode_length) as u8,
        count_width: 8,
        elem: 1,
    },
    // 9: SM50_SHADER_ROOT_SIGNATURE2
    ArgType {
        size: size_of::<MnSm50RootSignature>() as u8,
        payload: offset_of!(MnSm50RootSignature, bytecode) as u8,
        count: offset_of!(MnSm50RootSignature, bytecode_length) as u8,
        count_width: 8,
        elem: 1,
    },
    // 10: SM50_SHADER_D3D9
    arg_plain(size_of::<MnSm50D3d9>()),
    // 11: SM50_SHADER_PSO_VERTEX_SHADER
    arg_plain(size_of::<MnSm50Vertex>()),
];

const _: () = {
    assert!(SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT == 1);
    assert!(SM50_SHADER_COMMON == 2);
    assert!(SM50_SHADER_PSO_PIXEL_SHADER == 3);
    assert!(SM50_SHADER_IA_INPUT_LAYOUT == 4);
    assert!(SM50_SHADER_GS_PASS_THROUGH == 5);
    assert!(SM50_SHADER_PSO_GEOMETRY_SHADER == 6);
    assert!(SM50_SHADER_PSO_TESSELLATOR == 7);
    assert!(SM50_SHADER_ROOT_SIGNATURE == 8);
    assert!(SM50_SHADER_ROOT_SIGNATURE2 == 9);
    assert!(SM50_SHADER_D3D9 == 10);
    assert!(SM50_SHADER_PSO_VERTEX_SHADER == 11);
};

/// # Safety
/// `node` must point to at least 12 readable bytes.
unsafe fn arg_type(node: *const u8) -> Option<&'static ArgType> {
    // SAFETY: Caller guarantees `node + 8` has 4 readable bytes.
    let ty = unsafe { ptr::read_unaligned(node.add(8).cast::<u32>()) };
    let t = ARG_TYPES.get(ty as usize)?;
    if t.size != 0 {
        Some(t)
    } else {
        None
    }
}

/// # Safety
/// `node` must point to at least `t.size` readable bytes.
unsafe fn arg_payload(t: &ArgType, node: *const u8) -> u64 {
    if t.payload == 0 {
        return 0;
    }
    let mut n = 0u64;
    // SAFETY: Caller guarantees `t.count + t.count_width <= t.size`.
    unsafe {
        ptr::copy_nonoverlapping(
            node.add(t.count as usize),
            (&raw mut n).cast::<u8>(),
            t.count_width as usize,
        );
    }
    if n > (u32::MAX as u64) / (t.elem as u64) {
        u64::MAX
    } else {
        n * (t.elem as u64)
    }
}

const fn data_type_size(data_type: u16) -> u32 {
    match data_type {
        // Bool (53), Char (45), UChar (49)
        53 | 45 | 49 => 1,
        // Short (37), UShort (41), Half (16)
        37 | 41 | 16 => 2,
        // Int (29), UInt (33), Float (3)
        29 | 33 | 3 => 4,
        _ => 0,
    }
}

struct Shader {
    real: *mut c_void,
    ncb: u32,
    nargs: u32,
}

/// Releases an SM50 shader wrapper, compiled bitcode, or error object.
///
/// # Safety
/// `obj` must be null or a valid host pointer matching `kind`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_sm50_release(kind: MnHkind, obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    match kind {
        MN_HK_SM50_SHADER => {
            // SAFETY: `obj` was created with `Box::into_raw(Box::new(Shader { ... }))` in slot 74.
            let w = unsafe { Box::from_raw(obj.cast::<Shader>()) };
            let mut d = Sm50DestroyParams { shader: w.real };
            // SAFETY: Slot 75 (`sm50_destroy`) takes `Sm50DestroyParams`.
            unsafe { mn_wm_invoke(75, (&raw mut d).cast::<c_void>()) };
        }
        MN_HK_SM50_BITCODE => {
            let mut d = Sm50DestroyBitcodeParams { bitcode: obj };
            // SAFETY: Slot 78 (`sm50_destroy_bitcode`) takes `Sm50DestroyBitcodeParams`.
            unsafe { mn_wm_invoke(78, (&raw mut d).cast::<c_void>()) };
        }
        _ => {
            let mut d = Sm50FreeErrorParams { error: obj };
            // SAFETY: Slot 80 (`sm50_free_error`) takes `Sm50FreeErrorParams`.
            unsafe { mn_wm_invoke(80, (&raw mut d).cast::<c_void>()) };
        }
    }
}

unsafe fn get_handle(k: *mut MnWmState, h: u64, kind: MnHkind) -> *mut c_void {
    if h == 0 {
        return ptr::null_mut();
    }
    let mut ok: c_int = 0;
    // SAFETY: `k` and `(*k).c` are valid.
    let o = unsafe { mn_ht_get((*(*k).c).ht, h, kind, &raw mut ok) };
    if ok != 0 {
        o
    } else {
        ptr::null_mut()
    }
}

unsafe fn take_args(k: *mut MnWmState, head: *mut *mut c_void) -> NtStatus {
    let mut r: *mut u8 = ptr::null_mut();
    let mut len: u32 = 0;
    // SAFETY: Caller passes valid `k`.
    let s = unsafe { mn_wm_take(k, WMF_IN, u64::MAX, 1, &raw mut r, &raw mut len) };
    // SAFETY: Caller passes writable `head`.
    unsafe { *head = ptr::null_mut() };
    if s != 0 || r.is_null() {
        return s;
    }
    let len64 = len as u64;
    if len64 < 8 {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `len64 >= 8`.
    let count = unsafe { ptr::read_unaligned(r.cast::<u32>()) };
    if count == 0 || count > MAX_ARGS {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let mut at = 8u64;
    let mut prev: *mut u8 = ptr::null_mut();
    for _ in 0..count {
        if len64 - at < 16 {
            return MN_STATUS_INVALID_PARAMETER;
        }
        // SAFETY: `len64 - at >= 16`.
        let Some(t) = (unsafe { arg_type(r.add(at as usize)) }) else {
            return MN_STATUS_INVALID_PARAMETER;
        };
        if (t.size as u64) > len64 - at {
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
            ptr::write_bytes(n, 0, 8);
        }
        if t.payload != 0 {
            // SAFETY: `n` spans `t.size` bytes.
            let plen = unsafe { arg_payload(t, n) };
            // SAFETY: `t.payload + 8 <= t.size`.
            let off = unsafe { ptr::read_unaligned(n.add(t.payload as usize).cast::<u64>()) };
            let mut p: *mut c_void = ptr::null_mut();
            if plen == u64::MAX {
                return MN_STATUS_INVALID_PARAMETER;
            }
            if plen != 0 {
                if off < 8 || off > len64 || plen > len64 - off {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                // SAFETY: `off + plen <= len64`.
                p = unsafe { r.add(off as usize) }.cast::<c_void>();
            }
            // SAFETY: `t.payload + 8 <= t.size`.
            unsafe { ptr::write_unaligned(n.add(t.payload as usize).cast::<*mut c_void>(), p) };
        }
        if !prev.is_null() {
            // SAFETY: `prev` has at least 8 bytes for `next`.
            unsafe { ptr::write_unaligned(prev.cast::<*mut u8>(), n) };
        } else {
            // SAFETY: Caller passes writable `head`.
            unsafe { *head = n.cast::<c_void>() };
        }
        prev = n;
        at += pad8(t.size as u64);
        if at > len64 {
            return MN_STATUS_INVALID_PARAMETER;
        }
    }
    0
}

/// Handles SM50 slots (`74..=88`).
///
/// # Safety
/// `k` must point to a valid `MnWmState` prepared by the marshaller.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_sm50(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    if state.p.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    match state.slot {
        74 => {
            let a = state.p.cast::<Sm50InitializeParams>();
            // SAFETY: `a` points to `Sm50InitializeParams`.
            let (hs, he, expected_bc_size) = unsafe {
                (
                    (*a).shader as usize as MnHandle,
                    (*a).error as usize as MnHandle,
                    (*a).bytecode_size,
                )
            };
            let mut code: *mut u8 = ptr::null_mut();
            let mut refl_out: *mut u8 = ptr::null_mut();
            let mut code_len: u32 = 0;
            let mut refl_len: u32 = 0;
            // SAFETY: Reads code (WMF_IN) and reflection out buffer (WMF_OUT) from record.
            let s = unsafe {
                let s1 = mn_wm_take(k, WMF_IN, u64::MAX, 0, &raw mut code, &raw mut code_len);
                if s1 != 0 {
                    s1
                } else {
                    mn_wm_take(
                        k,
                        WMF_OUT,
                        size_of::<MtlShaderReflection>() as u64,
                        0,
                        &raw mut refl_out,
                        &raw mut refl_len,
                    )
                }
            };
            if s != 0 {
                return s;
            }
            if code_len as usize != expected_bc_size {
                return MN_STATUS_INVALID_PARAMETER;
            }
            let mut refl = MtlShaderReflection::default();
            let mut shader: *mut c_void = ptr::null_mut();
            let mut err: *mut c_void = ptr::null_mut();
            let mut r = Sm50InitializeParams {
                bytecode: code.cast::<c_void>(),
                bytecode_size: code_len as usize,
                shader: &raw mut shader,
                reflection: (&raw mut refl).cast::<c_void>(),
                error: if he != 0 {
                    &raw mut err
                } else {
                    ptr::null_mut()
                },
                ret: -1,
            };
            // SAFETY: Slot 74 (`sm50_initialize`) takes `Sm50InitializeParams`.
            let s = unsafe { mn_wm_invoke(74, (&raw mut r).cast::<c_void>()) };
            if s != 0 {
                return s;
            }
            if !refl_out.is_null() {
                // SAFETY: `refl_out` has `size_of::<MtlShaderReflection>()` writable bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        (&raw const refl).cast::<u8>(),
                        refl_out,
                        size_of::<MtlShaderReflection>(),
                    );
                }
            }
            let w: *mut Shader = if !shader.is_null() {
                Box::into_raw(Box::new(Shader {
                    real: shader,
                    ncb: refl.num_constant_buffers & 0x7fff_ffff,
                    nargs: refl.num_arguments & 0x7fff_ffff,
                }))
            } else {
                ptr::null_mut()
            };
            // SAFETY: Binds `shader` and `error` output handles.
            unsafe {
                let bound_s = if !w.is_null() {
                    mn_wm_bind_out(k, hs, MN_HK_SM50_SHADER, w.cast::<c_void>(), MN_OWN_PLUS1)
                } else {
                    0
                };
                let bound_e = if !err.is_null() {
                    mn_wm_bind_out(k, he, MN_HK_SM50_ERROR, err, MN_OWN_PLUS1)
                } else {
                    0
                };
                (*a).shader = bound_s as usize as *mut *mut c_void;
                (*a).error = bound_e as usize as *mut *mut c_void;
                (*a).ret = r.ret;
                (*a).bytecode = ptr::null();
                (*a).reflection = ptr::null_mut();
                (*a).bytecode_size = if !w.is_null() {
                    (((*w).ncb as usize) << 31) | ((*w).nargs as usize)
                } else {
                    0
                };
            }
            0
        }
        75 | 78 | 80 => {
            let kind = match state.slot {
                75 => MN_HK_SM50_SHADER,
                78 => MN_HK_SM50_BITCODE,
                _ => MN_HK_SM50_ERROR,
            };
            // SAFETY: `state.p` begins with an `MnHandle`.
            let h = unsafe { ptr::read_unaligned(state.p.cast::<MnHandle>()) };
            // SAFETY: Checks handle exists with expected kind before releasing.
            if unsafe { get_handle(k, h, kind) }.is_null() {
                return MN_STATUS_INVALID_HANDLE;
            }
            // SAFETY: `(*state.c).ht` is valid.
            if unsafe { mn_ht_release((*state.c).ht, state.ring, h) } != 0 {
                MN_STATUS_INVALID_HANDLE
            } else {
                0
            }
        }
        77 => {
            let a = state.p.cast::<Sm50GetCompiledBitcodeParams>();
            // SAFETY: `a` points to `Sm50GetCompiledBitcodeParams`.
            let (bc_h, want) = unsafe {
                (
                    (*a).bitcode as usize as MnHandle,
                    (*a).data_out as usize as u64,
                )
            };
            // SAFETY: `k` is valid.
            let bc = unsafe { get_handle(k, bc_h, MN_HK_SM50_BITCODE) };
            if bc.is_null() {
                return MN_STATUS_INVALID_HANDLE;
            }
            let mut out = Sm50CompiledBitcode {
                data: ptr::null_mut(),
                size: 0,
            };
            let mut r = Sm50GetCompiledBitcodeParams {
                bitcode: bc,
                data_out: &raw mut out,
            };
            // SAFETY: Slot 77 (`sm50_get_compiled_bitcode`).
            let s = unsafe { mn_wm_invoke(77, (&raw mut r).cast::<c_void>()) };
            if s != 0 {
                return s;
            }
            if want != 0 {
                let mut dst: *mut u8 = ptr::null_mut();
                let mut n: u32 = 0;
                // SAFETY: Second step takes `WMF_OUT` buffer for bitcode bytes.
                let s = unsafe { mn_wm_take(k, WMF_OUT, u64::MAX, 0, &raw mut dst, &raw mut n) };
                if s != 0 {
                    return s;
                }
                if dst.is_null() || (n as u64) != want || want != out.size {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                // SAFETY: `out.data` has `out.size == n` readable bytes and `dst` has `n` writable bytes.
                unsafe { ptr::copy_nonoverlapping(out.data.cast::<u8>(), dst, n as usize) };
            }
            // SAFETY: `a` is valid.
            unsafe { (*a).data_out = out.size as usize as *mut Sm50CompiledBitcode };
            0
        }
        79 => {
            let a = state.p.cast::<Sm50GetErrorMessageParams>();
            // SAFETY: `a` points to `Sm50GetErrorMessageParams`.
            let (err_h, buf_size) = unsafe { ((*a).error as usize as MnHandle, (*a).buffer_size) };
            if buf_size == 0 {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `k` is valid.
            let err = unsafe { get_handle(k, err_h, MN_HK_SM50_ERROR) };
            if err.is_null() {
                return MN_STATUS_INVALID_HANDLE;
            }
            let mut buf: *mut u8 = ptr::null_mut();
            let mut n: u32 = 0;
            // SAFETY: Takes `buf_size` output region.
            let s = unsafe { mn_wm_take(k, WMF_OUT, buf_size as u64, 0, &raw mut buf, &raw mut n) };
            if s != 0 {
                return s;
            }
            if buf.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            let mut r = Sm50GetErrorMessageParams {
                error: err,
                buffer: buf.cast::<c_char>(),
                buffer_size: n as usize,
                ret_size: 0,
            };
            // SAFETY: Slot 79 (`sm50_get_error_message`).
            let s = unsafe { mn_wm_invoke(79, (&raw mut r).cast::<c_void>()) };
            if s != 0 {
                return s;
            }
            // SAFETY: `a` is valid.
            unsafe {
                (*a).ret_size = r.ret_size;
                (*a).buffer = ptr::null_mut();
            }
            0
        }
        88 => {
            let a = state.p.cast::<Sm50GetArgumentsInfoParams>();
            // SAFETY: `a` points to `Sm50GetArgumentsInfoParams`.
            let shader_h = unsafe { (*a).shader as usize as MnHandle };
            // SAFETY: `k` is valid.
            let w = unsafe { get_handle(k, shader_h, MN_HK_SM50_SHADER) }.cast::<Shader>();
            if w.is_null() {
                return MN_STATUS_INVALID_HANDLE;
            }
            let arg_sz = size_of::<MtlSm50ShaderArgument>() as u64;
            // SAFETY: `w` is a live `Shader`.
            let (real, ncb, nargs) = unsafe { ((*w).real, (*w).ncb, (*w).nargs) };
            let mut cb: *mut u8 = ptr::null_mut();
            let mut args: *mut u8 = ptr::null_mut();
            let mut n1: u32 = 0;
            let mut n2: u32 = 0;
            // SAFETY: Sizes come from reflection stored on host `Shader`, never guest.
            let s = unsafe {
                let s1 = mn_wm_take(
                    k,
                    WMF_OUT,
                    (ncb as u64) * arg_sz,
                    0,
                    &raw mut cb,
                    &raw mut n1,
                );
                if s1 != 0 {
                    s1
                } else {
                    mn_wm_take(
                        k,
                        WMF_OUT,
                        (nargs as u64) * arg_sz,
                        0,
                        &raw mut args,
                        &raw mut n2,
                    )
                }
            };
            if s != 0 {
                return s;
            }
            let mut r = Sm50GetArgumentsInfoParams {
                shader: real,
                constant_buffers: cb.cast::<MtlSm50ShaderArgument>(),
                arguments: args.cast::<MtlSm50ShaderArgument>(),
            };
            // SAFETY: Slot 88 (`sm50_get_arguments_info`).
            unsafe { mn_wm_invoke(88, (&raw mut r).cast::<c_void>()) }
        }
        _ => {
            let Some(l) = compile_layout(state.slot) else {
                return MN_STATUS_NOT_IMPLEMENTED;
            };
            let mut r = [0u8; 64];
            for i in 0..(l.shaders as usize) {
                // SAFETY: `state.p` has `8 * l.shaders` bytes at its start.
                let h = unsafe { ptr::read_unaligned(state.p.add(8 * i).cast::<MnHandle>()) };
                // SAFETY: `k` is valid.
                let w = unsafe { get_handle(k, h, MN_HK_SM50_SHADER) }.cast::<Shader>();
                if h != 0 && w.is_null() {
                    return MN_STATUS_INVALID_HANDLE;
                }
                // SAFETY: `w` is null or a live `Shader`.
                let real = if !w.is_null() {
                    unsafe { (*w).real }
                } else {
                    ptr::null_mut()
                };
                // SAFETY: `8 * i + 8 <= 64`.
                unsafe {
                    ptr::write_unaligned(r.as_mut_ptr().add(8 * i).cast::<*mut c_void>(), real)
                };
            }
            let mut args: *mut c_void = ptr::null_mut();
            let mut name: *mut u8 = ptr::null_mut();
            let mut name_len: u32 = 0;
            // SAFETY: Reads argument list and function name string.
            let s = unsafe {
                let s1 = take_args(k, &raw mut args);
                if s1 != 0 {
                    s1
                } else {
                    mn_wm_take(k, WMF_STR_IN, u64::MAX, 1, &raw mut name, &raw mut name_len)
                }
            };
            if s != 0 {
                return s;
            }
            // SAFETY: `state.p` has layout matching `l`.
            let (hb, he) = unsafe {
                (
                    ptr::read_unaligned(state.p.add(l.bitcode as usize).cast::<MnHandle>()),
                    ptr::read_unaligned(state.p.add(l.error as usize).cast::<MnHandle>()),
                )
            };
            let mut bc: *mut c_void = ptr::null_mut();
            let mut err: *mut c_void = ptr::null_mut();
            let pbc: *mut *mut c_void = &raw mut bc;
            let perr: *mut *mut c_void = if he != 0 {
                &raw mut err
            } else {
                ptr::null_mut()
            };
            let ret_init: i32 = -1;
            // SAFETY: Writing translated compile parameters into `r[0..64]`.
            unsafe {
                ptr::write_unaligned(
                    r.as_mut_ptr().add(l.args as usize).cast::<*mut c_void>(),
                    args,
                );
                ptr::write_unaligned(r.as_mut_ptr().add(l.name as usize).cast::<*mut u8>(), name);
                ptr::write_unaligned(
                    r.as_mut_ptr()
                        .add(l.bitcode as usize)
                        .cast::<*mut *mut c_void>(),
                    pbc,
                );
                ptr::write_unaligned(
                    r.as_mut_ptr()
                        .add(l.error as usize)
                        .cast::<*mut *mut c_void>(),
                    perr,
                );
                ptr::write_unaligned(r.as_mut_ptr().add(l.ret as usize).cast::<i32>(), ret_init);
            }
            // SAFETY: Invokes SM50 compile slot `state.slot`.
            let s = unsafe { mn_wm_invoke(state.slot, r.as_mut_ptr().cast::<c_void>()) };
            if s != 0 {
                return s;
            }
            // SAFETY: Binds returned bitcode and error handles and copies `ret`.
            unsafe {
                let gb = if !bc.is_null() {
                    mn_wm_bind_out(k, hb, MN_HK_SM50_BITCODE, bc, MN_OWN_PLUS1)
                } else {
                    0
                };
                let ge = if !err.is_null() {
                    mn_wm_bind_out(k, he, MN_HK_SM50_ERROR, err, MN_OWN_PLUS1)
                } else {
                    0
                };
                ptr::write_unaligned(state.p.add(l.bitcode as usize).cast::<u64>(), gb);
                ptr::write_unaligned(state.p.add(l.error as usize).cast::<u64>(), ge);
                let ret_val = ptr::read_unaligned(r.as_ptr().add(l.ret as usize).cast::<i32>());
                ptr::write_unaligned(state.p.add(l.ret as usize).cast::<i32>(), ret_val);
            }
            0
        }
    }
}

/// Handles slot 91 (`MTLLogContainer_enumerate`).
///
/// # Safety
/// `k` must point to a valid `MnWmState` prepared by the marshaller.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_enumerate(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallEnumerate>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    let buf_size = unsafe { (*a).buffer_size };
    if buf_size > MAX_LOGS {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let mut hv: *mut u8 = ptr::null_mut();
    let mut n: u32 = 0;
    // SAFETY: Reads guest-chosen log handles (`WMF_IN`).
    let s = unsafe {
        mn_wm_take(
            k,
            WMF_IN,
            buf_size * (size_of::<MnHandle>() as u64),
            1,
            &raw mut hv,
            &raw mut n,
        )
    };
    if s != 0 {
        return s;
    }
    let alloc_count = if buf_size != 0 { buf_size as usize } else { 1 };
    // SAFETY: Allocates temporary `void*` array in call arena.
    let objs =
        unsafe { mn_wm_alloc(k, alloc_count * size_of::<*mut c_void>()) }.cast::<*mut c_void>();
    if objs.is_null() || (buf_size != 0 && hv.is_null()) {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: `a` is valid.
    let mut r = unsafe { *a };
    r.buffer.ptr = objs.cast::<c_void>();
    // SAFETY: Invokes slot 91 (`MTLLogContainer_enumerate`).
    let s = unsafe { mn_wm_invoke(91, (&raw mut r).cast::<c_void>()) };
    if s != 0 {
        return s;
    }
    let read = r.ret_read.min(buf_size);
    for i in 0..(read as usize) {
        // SAFETY: `i < read <= buf_size` within `hv` and `objs`.
        unsafe {
            let h = ptr::read_unaligned(hv.add(i * size_of::<MnHandle>()).cast::<MnHandle>());
            mn_wm_bind_out(k, h, MN_HK_OBJC, *objs.add(i), MN_OWN_AUTORELEASED);
        }
    }
    // SAFETY: `a` is valid.
    unsafe {
        (*a).ret_read = read;
        (*a).buffer.ptr = ptr::null_mut();
    }
    0
}

/// Handles slot 98 (`MTLLibrary_newFunctionWithConstants`).
///
/// # Safety
/// `k` must point to a valid `MnWmState` prepared by the marshaller.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_constants(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    let a = state.p.cast::<UnixcallMtlLibraryNewFunctionWithConstants>();
    if a.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let mut name: *mut u8 = ptr::null_mut();
    let mut w: *mut u8 = ptr::null_mut();
    let mut name_len: u32 = 0;
    let mut len: u32 = 0;
    // SAFETY: Reads function name string and constants blob.
    let s = unsafe {
        let s1 = mn_wm_take(k, WMF_STR_IN, u64::MAX, 1, &raw mut name, &raw mut name_len);
        if s1 != 0 {
            s1
        } else {
            mn_wm_take(k, WMF_IN, u64::MAX, 1, &raw mut w, &raw mut len)
        }
    };
    if s != 0 {
        return s;
    }
    // SAFETY: `a` is valid.
    let n = unsafe { (*a).num_constants };
    let c_sz = size_of::<WmtFunctionConstant>() as u64;
    if name.is_null() || (n != 0 && w.is_null()) || n > 1024 || n * c_sz > len as u64 {
        return MN_STATUS_INVALID_PARAMETER;
    }
    let c = w.cast::<WmtFunctionConstant>();
    let len64 = len as u64;
    for i in 0..(n as usize) {
        // SAFETY: `i < n` and `n * size_of::<WmtFunctionConstant>() <= len`.
        let ci = unsafe { &mut *c.add(i) };
        let off = ci.data.ptr as usize as u64;
        let size = data_type_size(ci.data_type) as u64;
        if size == 0 || off < n * c_sz || off > len64 || size > len64 - off {
            return MN_STATUS_INVALID_PARAMETER;
        }
        // SAFETY: `off + size <= len64` within `w`.
        ci.data.ptr = unsafe { w.add(off as usize) }.cast::<c_void>();
    }
    // SAFETY: `a` is valid.
    unsafe {
        (*a).name.ptr = name.cast::<c_void>();
        (*a).constants.ptr = if n != 0 {
            c.cast::<c_void>()
        } else {
            ptr::null()
        };
        mn_wm_invoke(98, a.cast::<c_void>())
    }
}

fn cache_root() -> &'static str {
    static ROOT: OnceLock<String> = OnceLock::new();
    ROOT.get_or_init(|| {
        let dir = match std::env::var("MN_WM_CACHE_DIR") {
            Ok(v) if !v.is_empty() => v,
            _ => match std::env::var("HOME") {
                Ok(h) if !h.is_empty() => format!("{h}/Library/Caches/MacNeutron/vm/metal"),
                _ => "/tmp/mn-metal".to_owned(),
            },
        };
        if std::fs::create_dir_all(&dir).is_err() {
            let fallback = "/tmp/mn-metal";
            let _ = std::fs::create_dir_all(fallback);
            return fallback.to_owned();
        }
        dir
    })
    .as_str()
}

fn sanitize_guest_path(root: &str, guest: &[u8]) -> String {
    let mut hash: u64 = 14_695_981_039_346_656_037;
    for &b in guest {
        hash = (hash ^ (b as u64)).wrapping_mul(1_099_511_628_211);
    }
    let base = match guest.iter().rposition(|&b| b == b'/') {
        Some(idx) => &guest[idx + 1..],
        None => guest,
    };
    let mut clean = String::with_capacity(64);
    for &b in base.iter().take(64) {
        let ch = if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
            b as char
        } else {
            '_'
        };
        clean.push(ch);
    }
    if clean.is_empty() {
        clean.push('x');
    }
    format!("{root}/{hash:016x}-{clean}")
}

/// # Safety
/// `k` must point to a valid `MnWmState`, and `guest` must be a valid NUL-terminated C string.
unsafe fn map_path(k: *mut MnWmState, guest: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees `guest` is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(guest) }.to_bytes();
    let mapped = sanitize_guest_path(cache_root(), bytes);
    let need = mapped.len() + 1;
    // SAFETY: Allocates `need` bytes in `k`'s call arena.
    let out = unsafe { mn_wm_alloc(k, need) }.cast::<u8>();
    if out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `out` has `need` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(mapped.as_ptr(), out, mapped.len());
        *out.add(mapped.len()) = 0;
    }
    out.cast::<c_char>()
}

/// # Safety
/// `k` must point to a valid `MnWmState`, and `field` must be writable.
unsafe fn map_field(k: *mut MnWmState, field: *mut *const c_void) -> NtStatus {
    // SAFETY: `field` is valid and readable.
    let cur = unsafe { *field };
    if cur.is_null() {
        return 0;
    }
    // SAFETY: `cur` is a NUL-terminated C string unpacked from the call record.
    let m = unsafe { map_path(k, cur.cast::<c_char>()) };
    if m.is_null() {
        return MN_STATUS_UNSUCCESSFUL;
    }
    // SAFETY: `field` is writable.
    unsafe { *field = m.cast::<c_void>() };
    0
}

/// Remaps guest cache/capture paths into the host cache directory (`54`, `112`, `113`, `115`, `117`, `119`).
///
/// # Safety
/// `k` must point to a valid `MnWmState` prepared by the marshaller.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_paths(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` and `(*k).p` are valid.
    let state = unsafe { &mut *k };
    if state.p.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Dispatches per slot parameter layout and remaps path string pointers.
    let s = unsafe {
        match state.slot {
            54 => {
                let a = state.p.cast::<UnixcallMtlCaptureManagerStartCapture>();
                let ci = (*a).info.ptr.cast::<WmtCaptureInfo>();
                if !ci.is_null() {
                    map_field(k, &raw mut (*ci).output_url.ptr)
                } else {
                    0
                }
            }
            112 => {
                let a = state.p.cast::<UnixcallMtlDeviceNewBinaryArchive>();
                map_field(k, &raw mut (*a).url.ptr)
            }
            113 => {
                let a = state.p.cast::<UnixcallMtlBinaryArchiveSerialize>();
                map_field(k, &raw mut (*a).url.ptr)
            }
            115 | 117 => {
                let a = state.p.cast::<UnixcallCacheAllocInit>();
                map_field(k, &raw mut (*a).path.ptr)
            }
            119 => {
                let a = state.p.cast::<UnixcallSetMetalCachePath>();
                map_field(k, &raw mut (*a).path.ptr)
            }
            _ => return MN_STATUS_NOT_IMPLEMENTED,
        }
    };
    if s != 0 {
        s
    } else {
        // SAFETY: Path fields are mapped; forward to winemetal.
        unsafe { mn_wm_invoke(state.slot, state.p.cast::<c_void>()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sm50_arg_parsing_and_paths_hash() {
        assert_eq!(data_type_size(53), 1);
        assert_eq!(data_type_size(16), 2);
        assert_eq!(data_type_size(3), 4);
        assert_eq!(data_type_size(2), 0);

        let a1 = sanitize_guest_path("/cache", b"dxmt/shaders.db");
        let a2 = sanitize_guest_path("/cache", b"dxmt/shaders.db");
        let b = sanitize_guest_path("/cache", b"dxmt/other.db");
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
        assert!(a1.starts_with("/cache/"));
        assert!(a1.ends_with("-shaders.db"));
        assert!(!a1.contains("dxmt/"));

        let empty_base = sanitize_guest_path("/cache", b"dir/");
        assert!(empty_base.ends_with("-x"));

        let sanitized = sanitize_guest_path("/cache", b"/a/b/foo bar:baz?.db");
        assert!(sanitized.ends_with("-foo_bar_baz_.db"));

        // Verify compile_layout and ARG_TYPES bounds.
        assert_eq!(compile_layout(76).unwrap().shaders, 1);
        assert_eq!(compile_layout(81).unwrap().shaders, 2);
        assert!(compile_layout(99).is_none());

        let mut node = [0u8; 48];
        // Type 4 = SM50_SHADER_IA_INPUT_LAYOUT, num_elements = 2 at offset 20.
        node[8..12].copy_from_slice(&SM50_SHADER_IA_INPUT_LAYOUT.to_le_bytes());
        node[20..24].copy_from_slice(&2u32.to_le_bytes());
        // SAFETY: `node` has 48 bytes.
        unsafe {
            let at = arg_type(node.as_ptr()).expect("arg type 4");
            assert_eq!(
                arg_payload(at, node.as_ptr()),
                2 * size_of::<Sm50IaInputElement>() as u64
            );
            node[8..12].copy_from_slice(&SM50_SHADER_PSO_VERTEX_SHADER.to_le_bytes());
            let vt = arg_type(node.as_ptr()).expect("arg type 11");
            assert_eq!(vt.size as usize, size_of::<MnSm50Vertex>());
            assert_eq!(arg_payload(vt, node.as_ptr()), 0);
        }
    }
}
