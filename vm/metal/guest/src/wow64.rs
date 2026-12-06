//! Guest `winemetal.so` WoW64 (32-bit caller) Unix-call table (`vm/metal/wm/guest/wow64.c`).

use core::ffi::c_void;
use core::sync::atomic::Ordering;

use crate::galloc::mn_wm_wow64;
use crate::sm50_args32::{mn_wm_sm50_args32, mn_wm_sm50_args_free};
use crate::types::{
    AlignU64, MnSm50Arg, MnSm50Compile, MnSm50Compile2, MnSm50GetArgumentsInfo,
    MnSm50GetCompiledBitcode, MnSm50GetErrorMessage, MnSm50Initialize, NtStatus,
    Sm50CompileGeometryPipelineGeometryParams32, Sm50CompileGeometryPipelineVertexParams32,
    Sm50CompileParams32, Sm50CompileTessellationPipelineDomainParams32,
    Sm50CompileTessellationPipelineHullParams32, Sm50CompileTessellationPipelineVertexParams32,
    Sm50GetArgumentsInfoParams32, Sm50GetCompiledBitcodeParams32, Sm50GetErrorMessageParams32,
    Sm50InitializeParams32, WmUnixFn, MN_STATUS_NO_MEMORY, MN_WM_SLOTS, UNIX_SM50_COMPILE,
    UNIX_SM50_COMPILE_GEOMETRY_PIPELINE_GEOMETRY, UNIX_SM50_COMPILE_GEOMETRY_PIPELINE_VERTEX,
    UNIX_SM50_COMPILE_TESSELLATION_DOMAIN, UNIX_SM50_COMPILE_TESSELLATION_HULL,
    UNIX_SM50_COMPILE_TESSELLATION_VERTEX, UNIX_SM50_GET_ARGUMENTS_INFO,
    UNIX_SM50_GET_COMPILED_BITCODE, UNIX_SM50_GET_ERROR_MESSAGE, UNIX_SM50_INITIALIZE,
};
#[cfg(not(target_arch = "x86"))]
use crate::winemetal::__wine_unix_call_funcs as MN_WM_TABLE64;
#[cfg(target_arch = "x86")]
use crate::winemetal::mn_wm_table64 as MN_WM_TABLE64;

#[inline]
unsafe fn call64(slot: usize, p: *mut c_void) -> NtStatus {
    if mn_wm_wow64.load(Ordering::Relaxed) == 0 {
        mn_wm_wow64.store(1, Ordering::Relaxed);
    }
    // SAFETY: `slot < MN_WM_SLOTS` and `p` matches `slot`'s 64-bit layout.
    unsafe { MN_WM_TABLE64[slot](p) }
}

unsafe extern "C" fn sm50_initialize(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50InitializeParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50InitializeParams32>();
        let mut p = MnSm50Initialize {
            bytecode: AlignU64(a.bytecode as u64),
            bytecode_size: AlignU64(a.bytecode_size as u64),
            shader: AlignU64(a.shader as u64),
            reflection: AlignU64(a.reflection as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        let s = call64(UNIX_SM50_INITIALIZE, (&raw mut p).cast());
        a.ret = p.ret;
        s
    }
}

unsafe fn compile_common(
    slot: usize,
    p: *mut c_void,
    args_off: usize,
    ret_off: usize,
    args32: u32,
    ret32: &mut i32,
) -> NtStatus {
    let mut chain: *mut MnSm50Arg = core::ptr::null_mut();
    // SAFETY: Converts 32-bit argument list, forwards 64-bit call, and frees chain.
    unsafe {
        if mn_wm_sm50_args32(args32, &raw mut chain) != 0 {
            return MN_STATUS_NO_MEMORY;
        }
        *p.cast::<u8>().add(args_off).cast::<AlignU64>() = AlignU64(chain as usize as u64);
        let s = call64(slot, p);
        *ret32 = *p.cast::<u8>().add(ret_off).cast::<i32>();
        mn_wm_sm50_args_free(chain);
        s
    }
}

unsafe extern "C" fn sm50_compile(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50CompileParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50CompileParams32>();
        let mut p = MnSm50Compile {
            shader: a.shader,
            args: AlignU64(0),
            func_name: AlignU64(a.func_name as u64),
            bitcode: AlignU64(a.bitcode as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        compile_common(
            UNIX_SM50_COMPILE,
            (&raw mut p).cast(),
            core::mem::offset_of!(MnSm50Compile, args),
            core::mem::offset_of!(MnSm50Compile, ret),
            a.args,
            &mut a.ret,
        )
    }
}

unsafe extern "C" fn sm50_compile_geometry_pipeline_vertex(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50CompileGeometryPipelineVertexParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50CompileGeometryPipelineVertexParams32>();
        let mut p = MnSm50Compile2 {
            shaders: [a.vertex, a.geometry],
            args: AlignU64(0),
            func_name: AlignU64(a.func_name as u64),
            bitcode: AlignU64(a.bitcode as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        compile_common(
            UNIX_SM50_COMPILE_GEOMETRY_PIPELINE_VERTEX,
            (&raw mut p).cast(),
            core::mem::offset_of!(MnSm50Compile2, args),
            core::mem::offset_of!(MnSm50Compile2, ret),
            a.vertex_args,
            &mut a.ret,
        )
    }
}

unsafe extern "C" fn sm50_compile_geometry_pipeline_geometry(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50CompileGeometryPipelineGeometryParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50CompileGeometryPipelineGeometryParams32>();
        let mut p = MnSm50Compile2 {
            shaders: [a.vertex, a.geometry],
            args: AlignU64(0),
            func_name: AlignU64(a.func_name as u64),
            bitcode: AlignU64(a.bitcode as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        compile_common(
            UNIX_SM50_COMPILE_GEOMETRY_PIPELINE_GEOMETRY,
            (&raw mut p).cast(),
            core::mem::offset_of!(MnSm50Compile2, args),
            core::mem::offset_of!(MnSm50Compile2, ret),
            a.geometry_args,
            &mut a.ret,
        )
    }
}

unsafe extern "C" fn sm50_compile_tessellation_pipeline_vertex(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50CompileTessellationPipelineVertexParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50CompileTessellationPipelineVertexParams32>();
        let mut p = MnSm50Compile2 {
            shaders: [a.vertex, a.hull],
            args: AlignU64(0),
            func_name: AlignU64(a.func_name as u64),
            bitcode: AlignU64(a.bitcode as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        compile_common(
            UNIX_SM50_COMPILE_TESSELLATION_VERTEX,
            (&raw mut p).cast(),
            core::mem::offset_of!(MnSm50Compile2, args),
            core::mem::offset_of!(MnSm50Compile2, ret),
            a.vertex_args,
            &mut a.ret,
        )
    }
}

unsafe extern "C" fn sm50_compile_tessellation_pipeline_hull(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50CompileTessellationPipelineHullParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50CompileTessellationPipelineHullParams32>();
        let mut p = MnSm50Compile2 {
            shaders: [a.vertex, a.hull],
            args: AlignU64(0),
            func_name: AlignU64(a.func_name as u64),
            bitcode: AlignU64(a.bitcode as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        compile_common(
            UNIX_SM50_COMPILE_TESSELLATION_HULL,
            (&raw mut p).cast(),
            core::mem::offset_of!(MnSm50Compile2, args),
            core::mem::offset_of!(MnSm50Compile2, ret),
            a.hull_args,
            &mut a.ret,
        )
    }
}

unsafe extern "C" fn sm50_compile_tessellation_pipeline_domain(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50CompileTessellationPipelineDomainParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50CompileTessellationPipelineDomainParams32>();
        let mut p = MnSm50Compile2 {
            shaders: [a.hull, a.domain],
            args: AlignU64(0),
            func_name: AlignU64(a.func_name as u64),
            bitcode: AlignU64(a.bitcode as u64),
            error: AlignU64(a.error as u64),
            ret: 0,
        };
        compile_common(
            UNIX_SM50_COMPILE_TESSELLATION_DOMAIN,
            (&raw mut p).cast(),
            core::mem::offset_of!(MnSm50Compile2, args),
            core::mem::offset_of!(MnSm50Compile2, ret),
            a.domain_args,
            &mut a.ret,
        )
    }
}

unsafe extern "C" fn sm50_get_compiled_bitcode(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50GetCompiledBitcodeParams32`.
    unsafe {
        let a = &*args.cast::<Sm50GetCompiledBitcodeParams32>();
        let mut p = MnSm50GetCompiledBitcode {
            bitcode: a.bitcode,
            data_out: AlignU64(a.data_out as u64),
        };
        call64(UNIX_SM50_GET_COMPILED_BITCODE, (&raw mut p).cast())
    }
}

unsafe extern "C" fn sm50_get_error_message(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50GetErrorMessageParams32`.
    unsafe {
        let a = &mut *args.cast::<Sm50GetErrorMessageParams32>();
        let mut p = MnSm50GetErrorMessage {
            error: a.error,
            buffer: AlignU64(a.buffer as u64),
            buffer_size: AlignU64(a.buffer_size as u64),
            ret_size: AlignU64(0),
        };
        let s = call64(UNIX_SM50_GET_ERROR_MESSAGE, (&raw mut p).cast());
        a.ret_size = p.ret_size.0 as u32;
        s
    }
}

unsafe extern "C" fn sm50_get_arguments_info(args: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `Sm50GetArgumentsInfoParams32`.
    unsafe {
        let a = &*args.cast::<Sm50GetArgumentsInfoParams32>();
        let mut p = MnSm50GetArgumentsInfo {
            shader: a.shader,
            constant_buffers: AlignU64(a.constant_buffers as u64),
            arguments: AlignU64(a.arguments as u64),
        };
        call64(UNIX_SM50_GET_ARGUMENTS_INFO, (&raw mut p).cast())
    }
}

unsafe extern "C" fn d3d32(args: *mut c_void) -> NtStatus {
    if mn_wm_wow64.load(Ordering::Relaxed) == 0 {
        mn_wm_wow64.store(1, Ordering::Relaxed);
    }
    #[cfg(feature = "d3d-unix")]
    {
        // SAFETY: Delegates to `d3d_unix::mn_d3d_unix_call32`.
        unsafe { crate::d3d_unix::mn_d3d_unix_call32(args) as NtStatus }
    }
    #[cfg(not(feature = "d3d-unix"))]
    {
        let _ = args;
        crate::types::MN_STATUS_NOT_IMPLEMENTED
    }
}

unsafe extern "C" fn wrap<const SLOT: usize>(p: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `p` for `SLOT`.
    unsafe { call64(SLOT, p) }
}

const fn make_table32() -> [WmUnixFn; MN_WM_SLOTS] {
    [
        wrap::<0>,
        wrap::<1>,
        wrap::<2>,
        wrap::<3>,
        wrap::<4>,
        wrap::<5>,
        wrap::<6>,
        wrap::<7>,
        wrap::<8>,
        wrap::<9>,
        wrap::<10>,
        wrap::<11>,
        wrap::<12>,
        wrap::<13>,
        wrap::<14>,
        wrap::<15>,
        wrap::<16>,
        wrap::<17>,
        wrap::<18>,
        wrap::<19>,
        wrap::<20>,
        wrap::<21>,
        wrap::<22>,
        wrap::<23>,
        wrap::<24>,
        wrap::<25>,
        wrap::<26>,
        wrap::<27>,
        wrap::<28>,
        wrap::<29>,
        wrap::<30>,
        wrap::<31>,
        wrap::<32>,
        wrap::<33>,
        wrap::<34>,
        wrap::<35>,
        wrap::<36>,
        wrap::<37>,
        wrap::<38>,
        wrap::<39>,
        wrap::<40>,
        wrap::<41>,
        wrap::<42>,
        wrap::<43>,
        wrap::<44>,
        wrap::<45>,
        wrap::<46>,
        wrap::<47>,
        wrap::<48>,
        wrap::<49>,
        wrap::<50>,
        wrap::<51>,
        wrap::<52>,
        wrap::<53>,
        wrap::<54>,
        wrap::<55>,
        wrap::<56>,
        wrap::<57>,
        wrap::<58>,
        wrap::<59>,
        wrap::<60>,
        wrap::<61>,
        wrap::<62>,
        wrap::<63>,
        wrap::<64>,
        wrap::<65>,
        wrap::<66>,
        wrap::<67>,
        wrap::<68>,
        wrap::<69>,
        wrap::<70>,
        wrap::<71>,
        wrap::<72>,
        wrap::<73>,
        sm50_initialize,
        wrap::<75>,
        sm50_compile,
        sm50_get_compiled_bitcode,
        wrap::<78>,
        sm50_get_error_message,
        wrap::<80>,
        sm50_compile_geometry_pipeline_vertex,
        sm50_compile_geometry_pipeline_geometry,
        sm50_compile_tessellation_pipeline_vertex,
        sm50_compile_tessellation_pipeline_hull,
        sm50_compile_tessellation_pipeline_domain,
        wrap::<86>,
        wrap::<87>,
        sm50_get_arguments_info,
        wrap::<89>,
        wrap::<90>,
        wrap::<91>,
        wrap::<92>,
        wrap::<93>,
        wrap::<94>,
        wrap::<95>,
        wrap::<96>,
        wrap::<97>,
        wrap::<98>,
        wrap::<99>,
        wrap::<100>,
        wrap::<101>,
        wrap::<102>,
        wrap::<103>,
        wrap::<104>,
        wrap::<105>,
        wrap::<106>,
        wrap::<107>,
        wrap::<108>,
        wrap::<109>,
        wrap::<110>,
        wrap::<111>,
        wrap::<112>,
        wrap::<113>,
        wrap::<114>,
        wrap::<115>,
        wrap::<116>,
        wrap::<117>,
        wrap::<118>,
        wrap::<119>,
        wrap::<120>,
        wrap::<121>,
        wrap::<122>,
        wrap::<123>,
        wrap::<124>,
        wrap::<125>,
        wrap::<126>,
        wrap::<127>,
        wrap::<128>,
        wrap::<129>,
        wrap::<130>,
        wrap::<131>,
        wrap::<132>,
        wrap::<133>,
        wrap::<134>,
        wrap::<135>,
        wrap::<136>,
        wrap::<137>,
        wrap::<138>,
        wrap::<139>,
        wrap::<140>,
        wrap::<141>,
        wrap::<142>,
        wrap::<143>,
        wrap::<144>,
        wrap::<145>,
        wrap::<146>,
        wrap::<147>,
        wrap::<148>,
        wrap::<149>,
        wrap::<150>,
        wrap::<151>,
        wrap::<152>,
        wrap::<153>,
        wrap::<154>,
        d3d32,
        wrap::<156>,
        wrap::<157>,
        wrap::<158>,
        wrap::<159>,
        wrap::<160>,
        wrap::<161>,
        wrap::<162>,
        wrap::<163>,
        wrap::<164>,
        wrap::<165>,
        wrap::<166>,
        wrap::<167>,
    ]
}

#[cfg(target_arch = "x86")]
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static __wine_unix_call_funcs: [WmUnixFn; MN_WM_SLOTS] = make_table32();

#[cfg(not(target_arch = "x86"))]
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static __wine_unix_call_wow64_funcs: [WmUnixFn; MN_WM_SLOTS] = make_table32();
