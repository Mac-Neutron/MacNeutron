//! Guest-side special slot marshalling: SM50 (74-88), log enumerate (91), constants (98) (`vm/metal/wm/slots.c`).

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use crate::ghandles::{mn_gh_alloc, mn_gh_attach, mn_gh_attached, mn_gh_drop, mn_gh_release};
use crate::marshal::{
    mn_wm_copy_back, mn_wm_emit, mn_wm_emit_data, mn_wm_emit_none, mn_wm_scratch_done, wm_call_desc,
};
use crate::types::{
    mn_gh_tag, mn_gh_value, AlignU64, MnHandle, MnSm50Common, MnSm50Compile, MnSm50Compile2,
    MnSm50D3d9, MnSm50Geometry, MnSm50GetArgumentsInfo, MnSm50GetCompiledBitcode,
    MnSm50GetErrorMessage, MnSm50GsPassThrough, MnSm50Initialize, MnSm50InputLayout, MnSm50Pixel,
    MnSm50RootSignature, MnSm50StreamOutput, MnSm50Tessellator, MnSm50Vertex, MnWmOut, MtlShaderReflection,
    MtlSm50ShaderArgument, NtStatus, ObjHandle, Sm50CompiledBitcode, Sm50IaInputElement,
    Sm50StreamOutputElement, UnixcallEnumerate, UnixcallMtlLibraryNewFunctionWithConstants,
    WmtFunctionConstant, MN_GH_FORMAT, MN_GH_PTR, MN_OP_WM, MN_OWN_AUTORELEASED, MN_OWN_PLUS1,
    MN_REPLY_BYTES, MN_STATUS_INVALID_HANDLE, MN_STATUS_INVALID_PARAMETER,
    MN_STATUS_NOT_IMPLEMENTED, MN_STATUS_UNSUCCESSFUL, MN_WM_MAX_OUTS, SM50_SHADER_COMMON,
    SM50_SHADER_D3D9, SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT, SM50_SHADER_GS_PASS_THROUGH,
    SM50_SHADER_IA_INPUT_LAYOUT, SM50_SHADER_PSO_GEOMETRY_SHADER, SM50_SHADER_PSO_PIXEL_SHADER,
    SM50_SHADER_PSO_TESSELLATOR, SM50_SHADER_PSO_VERTEX_SHADER, SM50_SHADER_ROOT_SIGNATURE,
    SM50_SHADER_ROOT_SIGNATURE2, WMF_IN,
    WMF_OUT, WMT_DATA_TYPE_BOOL, WMT_DATA_TYPE_CHAR, WMT_DATA_TYPE_FLOAT, WMT_DATA_TYPE_HALF,
    WMT_DATA_TYPE_INT, WMT_DATA_TYPE_SHORT, WMT_DATA_TYPE_UCHAR, WMT_DATA_TYPE_UINT,
    WMT_DATA_TYPE_USHORT,
};

const MAX_ARGS: u64 = 64;
const MAX_LOGS: usize = 64;
const MAX_MESSAGE: u64 = 1u64 << 20;

#[cfg(all(target_os = "linux", feature = "transport"))]
mod tr_api {
    pub(super) use crate::transport::mn_call;
}

#[cfg(all(not(test), not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use core::ffi::{c_int, c_void};
    extern "C" {
        pub(super) fn mn_call(
            op: u32,
            p: *const c_void,
            len: u32,
            reply: *mut c_void,
            cap: u32,
            reply_len: *mut u32,
        ) -> c_int;
    }
}

#[cfg(all(test, not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use core::ffi::{c_int, c_void};
    pub(super) unsafe fn mn_call(
        _op: u32,
        _p: *const c_void,
        _len: u32,
        _reply: *mut c_void,
        _cap: u32,
        _reply_len: *mut u32,
    ) -> c_int {
        -libc::ENOSYS
    }
}

#[inline]
const fn pad8(n: u64) -> u64 {
    (n.wrapping_add(7)) & !7u64
}

#[derive(Clone, Copy)]
struct CompileLayout {
    args: usize,
    name: usize,
    bitcode: usize,
    error: usize,
    ret: usize,
}

fn compile_layout(slot: u32) -> Option<CompileLayout> {
    const ONE: CompileLayout = CompileLayout {
        args: offset_of!(MnSm50Compile, args),
        name: offset_of!(MnSm50Compile, func_name),
        bitcode: offset_of!(MnSm50Compile, bitcode),
        error: offset_of!(MnSm50Compile, error),
        ret: offset_of!(MnSm50Compile, ret),
    };
    const TWO: CompileLayout = CompileLayout {
        args: offset_of!(MnSm50Compile2, args),
        name: offset_of!(MnSm50Compile2, func_name),
        bitcode: offset_of!(MnSm50Compile2, bitcode),
        error: offset_of!(MnSm50Compile2, error),
        ret: offset_of!(MnSm50Compile2, ret),
    };
    match slot {
        76 => Some(ONE),
        81 | 82 | 84 | 85 => Some(TWO),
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

impl ArgType {
    const EMPTY: Self = Self {
        size: 0,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    };
}

const ARG_TYPES: [ArgType; 12] = [
    ArgType::EMPTY,
    // 1: SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT
    ArgType {
        size: size_of::<MnSm50StreamOutput>() as u8,
        payload: offset_of!(MnSm50StreamOutput, elements) as u8,
        count: offset_of!(MnSm50StreamOutput, num_elements) as u8,
        count_width: 4,
        elem: size_of::<Sm50StreamOutputElement>() as u8,
    },
    // 2: SM50_SHADER_COMMON
    ArgType {
        size: size_of::<MnSm50Common>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
    // 3: SM50_SHADER_PSO_PIXEL_SHADER
    ArgType {
        size: size_of::<MnSm50Pixel>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
    // 4: SM50_SHADER_IA_INPUT_LAYOUT
    ArgType {
        size: size_of::<MnSm50InputLayout>() as u8,
        payload: offset_of!(MnSm50InputLayout, elements) as u8,
        count: offset_of!(MnSm50InputLayout, num_elements) as u8,
        count_width: 4,
        elem: size_of::<Sm50IaInputElement>() as u8,
    },
    // 5: SM50_SHADER_GS_PASS_THROUGH
    ArgType {
        size: size_of::<MnSm50GsPassThrough>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
    // 6: SM50_SHADER_PSO_GEOMETRY_SHADER
    ArgType {
        size: size_of::<MnSm50Geometry>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
    // 7: SM50_SHADER_PSO_TESSELLATOR
    ArgType {
        size: size_of::<MnSm50Tessellator>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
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
    ArgType {
        size: size_of::<MnSm50D3d9>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
    // 11: SM50_SHADER_PSO_VERTEX_SHADER
    ArgType {
        size: size_of::<MnSm50Vertex>() as u8,
        payload: 0,
        count: 0,
        count_width: 0,
        elem: 0,
    },
];

// Compile-time guard that arg_type indices match constants.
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

#[inline]
fn ptr_of<T>(v: u64) -> *mut T {
    (v as usize) as *mut T
}

#[inline]
unsafe fn u64_at(p: *const u8) -> u64 {
    let mut v = 0u64;
    // SAFETY: Caller guarantees `p` has 8 readable bytes.
    unsafe {
        ptr::copy_nonoverlapping(p, (&raw mut v).cast::<u8>(), 8);
    }
    v
}

#[inline]
unsafe fn next_arg(node: *const u8) -> *const u8 {
    // SAFETY: `node` starts with 8-byte `next` wire pointer.
    ptr_of::<u8>(unsafe { u64_at(node) }).cast_const()
}

unsafe fn arg_type(node: *const u8) -> Option<&'static ArgType> {
    let mut ty = 0u32;
    // SAFETY: `node` has `arg_type` at offset 8.
    unsafe {
        ptr::copy_nonoverlapping(node.add(8), (&raw mut ty).cast::<u8>(), 4);
    }
    let idx = ty as usize;
    if idx < ARG_TYPES.len() && ARG_TYPES[idx].size != 0 {
        Some(&ARG_TYPES[idx])
    } else {
        None
    }
}

unsafe fn arg_payload(t: &ArgType, node: *const u8) -> u64 {
    if t.payload == 0 {
        return 0;
    }
    let mut n = 0u64;
    // SAFETY: `node` is valid for `t.count + t.count_width`.
    unsafe {
        ptr::copy_nonoverlapping(
            node.add(t.count as usize),
            (&raw mut n).cast::<u8>(),
            t.count_width as usize,
        );
    }
    if n > (u32::MAX / (t.elem as u32)) as u64 {
        u64::MAX
    } else {
        n * (t.elem as u64)
    }
}

fn data_type_size(data_type: u16) -> u32 {
    match data_type {
        WMT_DATA_TYPE_BOOL | WMT_DATA_TYPE_CHAR | WMT_DATA_TYPE_UCHAR => 1,
        WMT_DATA_TYPE_SHORT | WMT_DATA_TYPE_USHORT | WMT_DATA_TYPE_HALF => 2,
        WMT_DATA_TYPE_INT | WMT_DATA_TYPE_UINT | WMT_DATA_TYPE_FLOAT => 4,
        _ => 0,
    }
}

unsafe fn pick(o: &mut MnWmOut, at: *mut c_void) -> MnHandle {
    if at.is_null() || (o.nouts as usize) == MN_WM_MAX_OUTS {
        return 0;
    }
    let h = mn_gh_alloc(MN_OWN_PLUS1);
    if h != 0 {
        let idx = o.nouts as usize;
        o.nouts += 1;
        o.out_at[idx].write(at);
        o.outs[idx].write(AlignU64(h));
    }
    h
}

unsafe fn emit_args(o: *mut MnWmOut, head: *const u8) -> NtStatus {
    let mut count = 0u64;
    let mut total = 8u64;
    // SAFETY: Caller guarantees `head` is null or a valid SM50 argument list.
    unsafe {
        let mut n = head;
        while !n.is_null() {
            count += 1;
            let t = arg_type(n);
            let pay = t.map_or(u64::MAX, |t| arg_payload(t, n));
            if count > MAX_ARGS || t.is_none() || pay == u64::MAX {
                return MN_STATUS_INVALID_PARAMETER;
            }
            let t = t.unwrap();
            total += pad8(t.size as u64) + pad8(pay);
            n = next_arg(n);
        }
        if count == 0 {
            return mn_wm_emit_none(o);
        }
        let mut w = vec![0u8; total as usize];
        let c32 = count as u32;
        w[0..4].copy_from_slice(&c32.to_ne_bytes());

        let mut nodes = 0u64;
        let mut n = head;
        while !n.is_null() {
            nodes += pad8(arg_type(n).unwrap().size as u64);
            n = next_arg(n);
        }
        let mut at = 8u64;
        let mut pat = 8 + nodes;
        let mut n = head;
        while !n.is_null() {
            let t = arg_type(n).unwrap();
            ptr::copy_nonoverlapping(n, w.as_mut_ptr().add(at as usize), t.size as usize);
            w[at as usize..at as usize + 8].fill(0);
            if t.payload != 0 {
                let len = arg_payload(t, n);
                let mut off = u64::MAX;
                let src = ptr_of::<u8>(u64_at(n.add(t.payload as usize))).cast_const();
                if len != 0 {
                    if src.is_null() || pat + len > total {
                        return MN_STATUS_INVALID_PARAMETER;
                    }
                    ptr::copy_nonoverlapping(src, w.as_mut_ptr().add(pat as usize), len as usize);
                    off = pat;
                    pat += pad8(len);
                }
                let p_off = at as usize + t.payload as usize;
                w[p_off..p_off + 8].copy_from_slice(&off.to_ne_bytes());
            }
            at += pad8(t.size as u64);
            n = next_arg(n);
        }
        mn_wm_emit_data(o, w.as_ptr().cast(), total, WMF_IN)
    }
}

unsafe fn emit_string(o: *mut MnWmOut, str_ptr: *const c_char) -> NtStatus {
    if str_ptr.is_null() {
        // SAFETY: `o` is valid.
        unsafe { mn_wm_emit_none(o) }
    } else {
        // SAFETY: `str_ptr` is NUL-terminated per caller contract.
        let len = unsafe { libc::strlen(str_ptr) } as u64 + 1;
        // SAFETY: `o` and `str_ptr` are valid.
        unsafe { mn_wm_emit_data(o, str_ptr.cast(), len, WMF_IN) }
    }
}

#[inline]
unsafe fn field_ptr(params: *const c_void, off: usize) -> *mut c_void {
    // SAFETY: Caller guarantees `params` is readable at `off`.
    ptr_of::<c_void>(unsafe { u64_at(params.cast::<u8>().add(off)) })
}

#[inline]
unsafe fn set_field(params: *mut c_void, off: usize, v: u64) {
    // SAFETY: Caller guarantees `params` is writable at `off`.
    unsafe {
        ptr::copy_nonoverlapping((&raw const v).cast::<u8>(), params.cast::<u8>().add(off), 8);
    }
}

unsafe fn release_pack(params: *mut c_void, o: *mut MnWmOut, bitcode: bool) -> NtStatus {
    let mut h = 0u64;
    // SAFETY: `params` starts with an 8-byte `MnHandle`.
    unsafe {
        ptr::copy_nonoverlapping(params.cast::<u8>(), (&raw mut h).cast::<u8>(), 8);
        let att = mn_gh_attached(h);
        if bitcode && mn_gh_tag(att) == MN_GH_PTR {
            libc::free(ptr_of::<c_void>(mn_gh_value(att)));
        }
        if mn_gh_release(h) < 0 {
            return MN_STATUS_INVALID_HANDLE;
        }
        mn_wm_emit(o, (&raw const h).cast(), size_of::<MnHandle>() as u64)
    }
}

/// Packs an SM50 Unix call (`74..=88`).
///
/// # Safety
/// `params` and `o` must be valid for `slot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_sm50_pack(
    slot: u32,
    params: *mut c_void,
    o: *mut MnWmOut,
) -> NtStatus {
    let c = wm_call_desc(slot as usize);
    let mut rec = [0u8; 64];
    // SAFETY: `params` has `c.params_size` bytes and `o` is valid.
    unsafe {
        ptr::copy_nonoverlapping(
            params.cast::<u8>(),
            rec.as_mut_ptr(),
            c.params_size as usize,
        );
        match slot {
            74 => {
                let a = &*params.cast::<MnSm50Initialize>();
                let r = &mut *rec.as_mut_ptr().cast::<MnSm50Initialize>();
                let o_ref = &mut *o;
                let hs = pick(o_ref, ptr_of(a.shader.0));
                let he = pick(o_ref, ptr_of(a.error.0));
                if hs == 0 {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                r.shader = AlignU64(hs);
                r.error = AlignU64(he);
                r.bytecode = AlignU64(0);
                r.reflection = AlignU64(u64::from(a.reflection.0 != 0));
                let s = mn_wm_emit(o, rec.as_ptr().cast(), c.params_size as u64);
                if s != 0 {
                    return s;
                }
                let s = mn_wm_emit_data(o, ptr_of(a.bytecode.0), a.bytecode_size.0, WMF_IN);
                if s != 0 {
                    return s;
                }
                mn_wm_emit_data(
                    o,
                    ptr_of(a.reflection.0),
                    size_of::<MtlShaderReflection>() as u64,
                    WMF_OUT,
                )
            }
            75 | 80 => release_pack(params, o, false),
            78 => release_pack(params, o, true),
            77 => {
                let a = &*params.cast::<MnSm50GetCompiledBitcode>();
                if a.data_out.0 != 0 {
                    ptr::write_bytes(
                        ptr_of::<u8>(a.data_out.0),
                        0,
                        size_of::<Sm50CompiledBitcode>(),
                    );
                }
                set_field(
                    rec.as_mut_ptr().cast(),
                    offset_of!(MnSm50GetCompiledBitcode, data_out),
                    0,
                );
                mn_wm_emit(o, rec.as_ptr().cast(), c.params_size as u64)
            }
            79 => {
                let a = &*params.cast::<MnSm50GetErrorMessage>();
                if a.buffer_size.0 == 0 || a.buffer_size.0 > MAX_MESSAGE || a.buffer.0 == 0 {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                let s = mn_wm_emit(o, rec.as_ptr().cast(), c.params_size as u64);
                if s != 0 {
                    return s;
                }
                mn_wm_emit_data(o, ptr_of(a.buffer.0), a.buffer_size.0, WMF_OUT)
            }
            88 => {
                let a = &*params.cast::<MnSm50GetArgumentsInfo>();
                let att = mn_gh_attached(a.shader.0);
                if mn_gh_tag(att) != MN_GH_FORMAT {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                let val = mn_gh_value(att);
                let ncb = (val >> 31) & 0x7fff_ffff;
                let nargs = val & 0x7fff_ffff;
                let s = mn_wm_emit(o, rec.as_ptr().cast(), c.params_size as u64);
                if s != 0 {
                    return s;
                }
                let s = mn_wm_emit_data(
                    o,
                    ptr_of(a.constant_buffers.0),
                    ncb * size_of::<MtlSm50ShaderArgument>() as u64,
                    WMF_OUT,
                );
                if s != 0 {
                    return s;
                }
                mn_wm_emit_data(
                    o,
                    ptr_of(a.arguments.0),
                    nargs * size_of::<MtlSm50ShaderArgument>() as u64,
                    WMF_OUT,
                )
            }
            _ => {
                let Some(l) = compile_layout(slot) else {
                    return MN_STATUS_NOT_IMPLEMENTED;
                };
                let o_ref = &mut *o;
                let hb = pick(o_ref, field_ptr(params, l.bitcode));
                let he = pick(o_ref, field_ptr(params, l.error));
                if hb == 0 {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                set_field(rec.as_mut_ptr().cast(), l.bitcode, hb);
                set_field(rec.as_mut_ptr().cast(), l.error, he);
                set_field(rec.as_mut_ptr().cast(), l.args, 0);
                set_field(rec.as_mut_ptr().cast(), l.name, 0);
                let s = mn_wm_emit(o, rec.as_ptr().cast(), c.params_size as u64);
                if s != 0 {
                    return s;
                }
                let s = emit_args(o, field_ptr(params, l.args).cast());
                if s != 0 {
                    return s;
                }
                emit_string(o, field_ptr(params, l.name).cast())
            }
        }
    }
}

unsafe fn give_outs(o: &MnWmOut, reply: *const u8, offs: &[usize]) {
    // SAFETY: Caller guarantees `reply` and `o.out_at` are valid.
    unsafe {
        let n = offs.len().min(o.nouts as usize).min(MN_WM_MAX_OUTS);
        for (i, &off) in offs.iter().take(n).enumerate() {
            let mut h = 0u64;
            ptr::copy_nonoverlapping(reply.add(off), (&raw mut h).cast::<u8>(), 8);
            if h == 0 {
                mn_gh_drop(o.outs[i].assume_init().0);
            }
            ptr::copy_nonoverlapping(
                (&raw const h).cast::<u8>(),
                o.out_at[i].assume_init().cast::<u8>(),
                8,
            );
        }
    }
}

thread_local! {
    static BITCODE_SCRATCH: RefCell<(Vec<u8>, Vec<u8>)> = RefCell::new((vec![0u8; 64], vec![0u8; MN_REPLY_BYTES]));
}

/// Unpacks an SM50 Unix call reply (`74..=88`).
///
/// # Safety
/// `params`, `o`, and `reply` (`len` bytes) must be valid for `slot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_sm50_unpack(
    slot: u32,
    params: *mut c_void,
    o: *const MnWmOut,
    reply: *const c_void,
    len: u32,
) -> NtStatus {
    let c = wm_call_desc(slot as usize);
    let r = reply.cast::<u8>();
    let pos = pad8(c.params_size as u64);
    // SAFETY: Caller guarantees pointers and `len` are valid.
    unsafe {
        if (len as u64) < pos {
            crate::marshal::mn_wm_unwind(o, 1);
            return MN_STATUS_UNSUCCESSFUL;
        }
        let o_ref = &*o;
        let mut s: NtStatus = 0;
        match slot {
            74 => {
                let rp = &*reply.cast::<MnSm50Initialize>();
                let a = &mut *params.cast::<MnSm50Initialize>();
                let offs = [
                    offset_of!(MnSm50Initialize, shader),
                    offset_of!(MnSm50Initialize, error),
                ];
                let hs = rp.shader.0;
                give_outs(o_ref, r, &offs);
                if hs != 0 {
                    mn_gh_attach(hs, MN_GH_FORMAT | rp.bytecode_size.0);
                }
                a.ret = rp.ret;
                s = mn_wm_copy_back(o, r, len, pos);
            }
            77 => {
                let a = &*params.cast::<MnSm50GetCompiledBitcode>();
                let size = u64_at(r.add(offset_of!(MnSm50GetCompiledBitcode, data_out)));
                let buf = if size <= (64u64 << 20) {
                    libc::malloc(if size != 0 { size as usize } else { 1 }).cast::<u8>()
                } else {
                    ptr::null_mut()
                };
                if buf.is_null() {
                    mn_wm_scratch_done();
                    return MN_STATUS_UNSUCCESSFUL;
                }
                mn_wm_scratch_done();
                s = BITCODE_SCRATCH.with(|cell| {
                    let mut scratch = cell.borrow_mut();
                    let (ref mut rec2, ref mut reply2) = *scratch;
                    let mut o2 = MnWmOut::new(rec2.as_mut_ptr(), rec2.len() as u32);
                    let q = MnSm50GetCompiledBitcode {
                        bitcode: a.bitcode,
                        data_out: AlignU64(size),
                    };
                    let mut n = 0u32;
                    let mut st = mn_wm_emit(
                        &raw mut o2,
                        (&raw const q).cast(),
                        size_of::<MnSm50GetCompiledBitcode>() as u64,
                    );
                    if st == 0 {
                        st = mn_wm_emit_data(&raw mut o2, buf.cast(), size, WMF_OUT);
                    }
                    if st == 0 {
                        st = tr_api::mn_call(
                            MN_OP_WM + 77,
                            o2.buf.cast(),
                            o2.len,
                            reply2.as_mut_ptr().cast(),
                            reply2.len() as u32,
                            &raw mut n,
                        ) as NtStatus;
                    }
                    if st == 0 {
                        st = mn_wm_copy_back(
                            &raw const o2,
                            reply2.as_ptr(),
                            n,
                            pad8(size_of::<MnSm50GetCompiledBitcode>() as u64),
                        );
                    }
                    st
                });
                if s != 0 {
                    libc::free(buf.cast());
                } else {
                    let h = a.bitcode.0;
                    let old = mn_gh_attached(h);
                    if mn_gh_tag(old) == MN_GH_PTR {
                        libc::free(ptr_of::<c_void>(mn_gh_value(old)));
                    }
                    let data = buf as usize as u64;
                    mn_gh_attach(h, MN_GH_PTR | data);
                    let out = &mut *ptr_of::<Sm50CompiledBitcode>(a.data_out.0);
                    out.data = AlignU64(data);
                    out.size = AlignU64(size);
                }
            }
            79 => {
                let a = &mut *params.cast::<MnSm50GetErrorMessage>();
                a.ret_size = (*reply.cast::<MnSm50GetErrorMessage>()).ret_size;
                s = mn_wm_copy_back(o, r, len, pos);
                if a.buffer_size.0 != 0 {
                    *ptr_of::<u8>(a.buffer.0).add((a.buffer_size.0 - 1) as usize) = 0;
                }
            }
            88 => {
                s = mn_wm_copy_back(o, r, len, pos);
            }
            _ => {
                let l = compile_layout(slot).unwrap();
                let offs = [l.bitcode, l.error];
                give_outs(o_ref, r, &offs);
                ptr::copy_nonoverlapping(
                    r.add(l.ret),
                    params.cast::<u8>().add(l.ret),
                    size_of::<c_int>(),
                );
            }
        }
        mn_wm_scratch_done();
        s
    }
}

thread_local! {
    static LOGS: Cell<[MnHandle; MAX_LOGS]> = const { Cell::new([0; MAX_LOGS]) };
    static NLOGS: Cell<usize> = const { Cell::new(0) };
}

/// Packs slot `91` (`MTLLogContainer_enumerate`).
///
/// # Safety
/// `params` and `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_enumerate_pack(params: *mut c_void, o: *mut MnWmOut) -> NtStatus {
    // SAFETY: Caller guarantees `params` and `o` are valid.
    unsafe {
        let a = &*params.cast::<UnixcallEnumerate>();
        let mut rec = *a;
        let count = a.buffer_size.0.min(MAX_LOGS as u64) as usize;
        if count != 0 && a.buffer.as_ptr().is_null() {
            return MN_STATUS_INVALID_PARAMETER;
        }
        let mut logs = [0u64; MAX_LOGS];
        for i in 0..count {
            let h = mn_gh_alloc(MN_OWN_AUTORELEASED);
            if h == 0 {
                for &prev in &logs[..i] {
                    mn_gh_drop(prev);
                }
                return MN_STATUS_UNSUCCESSFUL;
            }
            logs[i] = h;
        }
        LOGS.with(|c| c.set(logs));
        NLOGS.with(|c| c.set(count));
        rec.buffer_size = AlignU64(count as u64);
        let mut s = mn_wm_emit(
            o,
            (&raw const rec).cast(),
            size_of::<UnixcallEnumerate>() as u64,
        );
        if s == 0 {
            s = mn_wm_emit_data(
                o,
                logs.as_ptr().cast(),
                (count * size_of::<MnHandle>()) as u64,
                WMF_IN,
            );
        }
        if s != 0 {
            mn_wm_enumerate_unwind();
        }
        s
    }
}

/// Drops any pending slot `91` handles if the call failed or aborted.
#[unsafe(no_mangle)]
pub extern "C" fn mn_wm_enumerate_unwind() {
    let n = NLOGS.with(Cell::get);
    let logs = LOGS.with(Cell::get);
    for &h in &logs[..n] {
        mn_gh_drop(h);
    }
    NLOGS.with(|c| c.set(0));
}

/// Unpacks slot `91` reply into the caller's handle array.
///
/// # Safety
/// `params` and `reply` (`len` bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_enumerate_unpack(
    params: *mut c_void,
    _o: *const MnWmOut,
    reply: *const c_void,
    len: u32,
) -> NtStatus {
    // SAFETY: Caller guarantees `params` and `reply` are valid.
    unsafe {
        let a = &mut *params.cast::<UnixcallEnumerate>();
        let n = NLOGS.with(Cell::get);
        let logs = LOGS.with(Cell::get);
        let mut read = if (len as usize) >= size_of::<UnixcallEnumerate>() {
            (*reply.cast::<UnixcallEnumerate>()).ret_read.0
        } else {
            0
        };
        if read > n as u64 {
            read = n as u64;
        }
        let out = a.buffer.as_ptr().cast::<ObjHandle>();
        for (i, &h) in logs[..n].iter().enumerate() {
            if (i as u64) < read {
                *out.add(i) = AlignU64(h);
            } else {
                mn_gh_drop(h);
            }
        }
        NLOGS.with(|c| c.set(0));
        a.ret_read = AlignU64(read);
        mn_wm_scratch_done();
        0
    }
}

/// Emits slot `98` (`MTLLibrary_newFunctionWithConstants`) name and scalar constant values.
///
/// # Safety
/// `params` and `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_constants_emit(params: *mut c_void, o: *mut MnWmOut) -> NtStatus {
    // SAFETY: Caller guarantees `params` and `o` are valid.
    unsafe {
        let a = &*params.cast::<UnixcallMtlLibraryNewFunctionWithConstants>();
        let c = a.constants.as_const_ptr().cast::<WmtFunctionConstant>();
        if a.num_constants.0 > 1024 || (a.num_constants.0 != 0 && c.is_null()) {
            return MN_STATUS_INVALID_PARAMETER;
        }
        let s = emit_string(o, a.name.as_const_ptr().cast());
        if s != 0 {
            return s;
        }
        if a.num_constants.0 == 0 {
            return mn_wm_emit_none(o);
        }
        let count = a.num_constants.0 as usize;
        let stride = size_of::<WmtFunctionConstant>();
        let mut total = count * stride;
        for i in 0..count {
            let cf = &*c.add(i);
            let n = data_type_size(cf.data_type);
            if n == 0 || cf.data.as_const_ptr().is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            total += 8;
        }
        let mut w = vec![0u8; total];
        let mut at = count * stride;
        for i in 0..count {
            let mut k = *c.add(i);
            let n = data_type_size(k.data_type) as usize;
            ptr::copy_nonoverlapping(
                k.data.as_const_ptr().cast::<u8>(),
                w.as_mut_ptr().add(at),
                n,
            );
            k.data.set_const_ptr((at as usize) as *const c_void);
            ptr::copy_nonoverlapping(
                (&raw const k).cast::<u8>(),
                w.as_mut_ptr().add(i * stride),
                stride,
            );
            at += 8;
        }
        mn_wm_emit_data(o, w.as_ptr().cast(), total as u64, WMF_IN)
    }
}
