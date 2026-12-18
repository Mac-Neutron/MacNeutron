use std::{
    collections::BTreeSet,
    env,
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs,
    io::{self, Write},
    mem::{offset_of, size_of},
    path::{Path, PathBuf},
    process, ptr, slice,
    time::Instant,
};

use dxmt_tools::{
    LLVM_FAST_MATH_ALLOW_CONTRACT, LLVM_FAST_MATH_ALLOW_RECIPROCAL,
    LLVM_FAST_MATH_ALLOW_REASSOC, LLVM_FAST_MATH_NO_INFS, LLVM_FAST_MATH_NO_NANS,
    LLVM_OPCODE_FDIV, LLVM_OPCODE_FMUL, LLVM_STRUCT_TYPE_KIND, LLVM_VECTOR_TYPE_KIND,
    LLVMCanValueUseFastMathFlags, LLVMConstIntGetZExtValue, LLVMCountStructElementTypes,
    LLVMGetArgOperand, LLVMGetCalledValue, LLVMGetFastMathFlags, LLVMGetFirstBasicBlock,
    LLVMGetFirstFunction, LLVMGetFirstInstruction, LLVMGetInstructionOpcode,
    LLVMGetMDNodeNumOperands, LLVMGetMDNodeOperands, LLVMGetNamedMetadataNumOperands,
    LLVMGetNamedMetadataOperands, LLVMGetNextBasicBlock, LLVMGetNextFunction,
    LLVMGetNextInstruction, LLVMGetNumArgOperands, LLVMGetReturnType, LLVMGetStructElementTypes,
    LLVMGetTypeKind, LLVMGetVectorSize, LLVMGlobalGetValueType, LLVMIsACallInst,
    LLVMIsAConstantInt, LLVMIsAFCmpInst, LLVMIsAFunction, LLVMIsAInstruction, LLVMValueRef,
    LlvmContext, Sha256, parse_bitcode, print_module_to_string, read_u32_le, value_name,
};

// ---- airconv & dxil FFI ----

type Sm50ShaderT = *mut c_void;
type Sm50BitcodeT = *mut c_void;
type Sm50ErrorT = *mut c_void;

const SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT: u32 = 1;
const SM50_SHADER_COMMON: u32 = 2;
const SM50_SHADER_PSO_PIXEL_SHADER: u32 = 3;
const SM50_SHADER_IA_INPUT_LAYOUT: u32 = 4;
const SM50_SHADER_GS_PASS_THROUGH: u32 = 5;
const SM50_SHADER_PSO_GEOMETRY_SHADER: u32 = 6;
const SM50_SHADER_PSO_TESSELLATOR: u32 = 7;
const SM50_SHADER_ROOT_SIGNATURE: u32 = 8;
const SM50_SHADER_ROOT_SIGNATURE2: u32 = 9;

const SM50_SHADER_METAL_310: u32 = 310;
const SM50_SHADER_METAL_320: u32 = 320;

const SM50_INDEX_BUFFER_FORMAT_NONE: u32 = 0;

const DXIL_SHADER_KIND_PIXEL: u32 = 0;
const DXIL_SHADER_KIND_VERTEX: u32 = 1;
const DXIL_SHADER_KIND_GEOMETRY: u32 = 2;
const DXIL_SHADER_KIND_HULL: u32 = 3;
const DXIL_SHADER_KIND_DOMAIN: u32 = 4;
const DXIL_SHADER_KIND_COMPUTE: u32 = 5;

const DXIL_SEMANTIC_ARBITRARY: u32 = 0;
const DXIL_SEMANTIC_POSITION: u32 = 3;
const DXIL_SEMANTIC_DEPTH: u32 = 17;
const DXIL_SEMANTIC_DEPTH_LESS_EQUAL: u32 = 18;
const DXIL_SEMANTIC_DEPTH_GREATER_EQUAL: u32 = 19;
const DXIL_SEMANTIC_STENCIL_REF: u32 = 20;

const DXIL_RESOURCE_CLASS_SRV: u32 = 0;
const DXIL_RESOURCE_CLASS_UAV: u32 = 1;
const DXIL_RESOURCE_CLASS_CBUFFER: u32 = 2;
const DXIL_RESOURCE_CLASS_SAMPLER: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct MtlSm50ShaderArgument {
    ty: u32,
    sm50_binding_slot: u32,
    flags: u32,
    structure_ptr_offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MtlShaderReflection {
    constant_buffer_table_bind_index: u32,
    argument_buffer_bind_index: u32,
    num_constant_buffers: u32,
    num_arguments: u32,
    stage_union: [u32; 3],
    constant_buffer_slot_mask: u16,
    sampler_slot_mask: u16,
    uav_slot_mask: u64,
    srv_slot_mask_hi: u64,
    srv_slot_mask_lo: u64,
    num_output_element: u32,
    threads_per_patch: u32,
    argument_table_qwords: u32,
    writes_uav: u32,
}

impl MtlShaderReflection {
    fn filled_a5() -> Self {
        let mut r = std::mem::MaybeUninit::<Self>::uninit();
        unsafe { ptr::write_bytes(r.as_mut_ptr(), 0xA5, 1) };
        unsafe { r.assume_init() }
    }

    fn valid_render_targets(&self) -> u32 {
        self.stage_union[0]
    }

    fn max_potential_tess_factor(&self) -> u32 {
        self.stage_union[0]
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sm50CompiledBitcode {
    data: *const c_void,
    size: u64,
}

#[repr(C)]
struct Sm50StreamOutputElement {
    reg_id: u32,
    component: u32,
    output_slot: u32,
    offset: u32,
}

#[repr(C)]
struct Sm50ShaderEmulateVertexStreamOutputData {
    next: *const c_void,
    ty: u32,
    num_output_slots: u32,
    num_elements: u32,
    strides: [u32; 4],
    elements: *const Sm50StreamOutputElement,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sm50ShaderCommonData {
    next: *const c_void,
    ty: u32,
    metal_version: u32,
    flags: u32,
}

#[repr(C)]
struct Sm50ShaderPsoPixelShaderData {
    next: *const c_void,
    ty: u32,
    sample_mask: u32,
    dual_source_blending: bool,
    disable_depth_output: bool,
    unorm_output_reg_mask: u32,
    pixel_formats: [u32; 8],
}

#[repr(C)]
struct Sm50IaInputElement {
    reg: u32,
    slot: u32,
    aligned_byte_offset: u32,
    format: u32,
    step_function_and_rate: u32,
}

#[repr(C)]
struct Sm50ShaderIaInputLayoutData {
    next: *const c_void,
    ty: u32,
    index_buffer_format: u32,
    slot_mask: u32,
    num_elements: u32,
    elements: *const Sm50IaInputElement,
}

#[repr(C)]
struct Sm50ShaderGsPassThroughData {
    next: *const c_void,
    ty: u32,
    data_encoded: u32,
    rasterization_disabled: bool,
}

#[repr(C)]
struct Sm50ShaderPsoGeometryShaderData {
    next: *const c_void,
    ty: u32,
    strip_topology: bool,
}

#[repr(C)]
struct Sm50ShaderPsoTessellatorData {
    next: *const c_void,
    ty: u32,
    max_potential_tess_factor: u32,
}

#[repr(C)]
struct Sm50ShaderRootSignatureData {
    next: *const c_void,
    ty: u32,
    bytecode: *const c_void,
    bytecode_length: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DxilEntryElement {
    kind: u32,
    rows: u32,
    start_row: i32,
    name: *const c_char,
    num_semantic_indices: u32,
    semantic_indices: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DxilEntryResource {
    cls: u32,
    space: u32,
    lower_bound: u32,
    size: u32,
    heap: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DxilEntryInfo {
    is_dxil: u32,
    stage: u32,
    num_inputs: u32,
    num_outputs: u32,
    num_resources: u32,
    inputs: *const DxilEntryElement,
    outputs: *const DxilEntryElement,
    resources: *const DxilEntryResource,
}

impl Default for DxilEntryInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

const _: () = {
    assert!(size_of::<MtlShaderReflection>() == 72);
    assert!(offset_of!(MtlShaderReflection, constant_buffer_slot_mask) == 28);
    assert!(offset_of!(MtlShaderReflection, sampler_slot_mask) == 30);
    assert!(offset_of!(MtlShaderReflection, uav_slot_mask) == 32);
    assert!(offset_of!(MtlShaderReflection, srv_slot_mask_hi) == 40);
    assert!(offset_of!(MtlShaderReflection, srv_slot_mask_lo) == 48);
    assert!(offset_of!(MtlShaderReflection, writes_uav) == 68);
    assert!(size_of::<MtlSm50ShaderArgument>() == 16);
    assert!(size_of::<Sm50CompiledBitcode>() == 16);
    assert!(size_of::<Sm50IaInputElement>() == 20);
    assert!(size_of::<DxilEntryElement>() == 40);
    assert!(size_of::<DxilEntryResource>() == 20);
    assert!(size_of::<DxilEntryInfo>() == 48);
};

unsafe extern "C" {
    fn SM50Initialize(
        bytecode: *const c_void,
        bytecode_size: usize,
        pp_shader: *mut Sm50ShaderT,
        p_refl: *mut MtlShaderReflection,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn SM50Destroy(shader: Sm50ShaderT);
    fn SM50Compile(
        shader: Sm50ShaderT,
        args: *const c_void,
        function_name: *const c_char,
        pp_bitcode: *mut Sm50BitcodeT,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn SM50GetCompiledBitcode(bitcode: Sm50BitcodeT, data: *mut Sm50CompiledBitcode);
    fn SM50DestroyBitcode(bitcode: Sm50BitcodeT);
    fn SM50GetErrorMessage(error: Sm50ErrorT, buffer: *mut c_char, buffer_size: usize) -> usize;
    fn SM50FreeError(error: Sm50ErrorT);
    fn SM50CompileTessellationPipelineHull(
        vs: Sm50ShaderT,
        hs: Sm50ShaderT,
        args: *const c_void,
        function_name: *const c_char,
        pp_bitcode: *mut Sm50BitcodeT,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn SM50CompileTessellationPipelineDomain(
        hs: Sm50ShaderT,
        ds: Sm50ShaderT,
        args: *const c_void,
        function_name: *const c_char,
        pp_bitcode: *mut Sm50BitcodeT,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn SM50CompileGeometryPipelineVertex(
        vs: Sm50ShaderT,
        gs: Sm50ShaderT,
        args: *const c_void,
        function_name: *const c_char,
        pp_bitcode: *mut Sm50BitcodeT,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn SM50CompileGeometryPipelineGeometry(
        vs: Sm50ShaderT,
        gs: Sm50ShaderT,
        args: *const c_void,
        function_name: *const c_char,
        pp_bitcode: *mut Sm50BitcodeT,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn SM50GetArgumentsInfo(
        shader: Sm50ShaderT,
        cbs: *mut MtlSm50ShaderArgument,
        args: *mut MtlSm50ShaderArgument,
    );
    fn DXILCompilePassThroughVertex(
        pixel_shader: Sm50ShaderT,
        pp_bitcode: *mut Sm50BitcodeT,
        pp_error: *mut Sm50ErrorT,
    ) -> c_int;
    fn DXILGetEntry(shader: Sm50ShaderT, out: *mut DxilEntryInfo);
}

// ---- Objective-C / Metal / Dispatch FFI ----

type ObjcId = *mut c_void;
type ObjcSel = *mut c_void;
type ObjcClass = *mut c_void;

const MTL_PIXEL_FORMAT_INVALID: u32 = 0;
const MTL_PIXEL_FORMAT_RGBA8_UNORM: u32 = 70;
const MTL_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8: u32 = 260;
const MTL_PRIMITIVE_TOPOLOGY_CLASS_TRIANGLE: usize = 3;

unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> ObjcId;
    fn MTLSetShaderCachePath(path: ObjcId);

    fn objc_getClass(name: *const c_char) -> ObjcClass;
    fn sel_registerName(name: *const c_char) -> ObjcSel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn objc_release(obj: ObjcId);

    fn dispatch_data_create(
        buffer: *const c_void,
        size: usize,
        queue: *mut c_void,
        destructor: *const c_void,
    ) -> *mut c_void;
    fn dispatch_release(obj: *mut c_void);
}

unsafe fn sel(name: &CStr) -> ObjcSel {
    unsafe { sel_registerName(name.as_ptr()) }
}

unsafe fn nsstring(s: &str) -> ObjcId {
    let cls = unsafe { objc_getClass(c"NSString".as_ptr()) };
    let alloc_fn: unsafe extern "C" fn(ObjcClass, ObjcSel) -> ObjcId =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    let init_fn: unsafe extern "C" fn(ObjcId, ObjcSel, *const u8, usize, usize) -> ObjcId =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    let obj = unsafe { alloc_fn(cls, sel(c"alloc")) };
    // NSUTF8StringEncoding = 4
    unsafe { init_fn(obj, sel(c"initWithBytes:length:encoding:"), s.as_ptr(), s.len(), 4) }
}

unsafe fn nserror_first_line(err: ObjcId, fallback: &str) -> String {
    if err.is_null() {
        return fallback.to_owned();
    }
    let id_fn: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    let cstr_fn: unsafe extern "C" fn(ObjcId, ObjcSel) -> *const c_char =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    let desc = unsafe { id_fn(err, sel(c"localizedDescription")) };
    if desc.is_null() {
        return fallback.to_owned();
    }
    let ptr = unsafe { cstr_fn(desc, sel(c"UTF8String")) };
    if ptr.is_null() {
        return fallback.to_owned();
    }
    first_line(&unsafe { CStr::from_ptr(ptr) }.to_string_lossy())
}

struct ObjcPool(*mut c_void);

impl ObjcPool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for ObjcPool {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }
}

struct ObjcOwned(ObjcId);

impl Drop for ObjcOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { objc_release(self.0) };
        }
    }
}

// ---- Helpers & Types ----

fn error_text(error: Sm50ErrorT) -> String {
    let mut buffer = [0u8; 4096];
    unsafe {
        SM50GetErrorMessage(error, buffer.as_mut_ptr().cast(), buffer.len());
        SM50FreeError(error);
    }
    let nul = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..nul]).into_owned()
}

fn first_line(s: &str) -> String {
    s.split('\n').next().unwrap_or(s).to_owned()
}

fn stage_name(stage: u32) -> &'static str {
    const NAMES: [&str; 6] = ["ps", "vs", "gs", "hs", "ds", "cs"];
    NAMES.get(stage as usize).copied().unwrap_or("?")
}

fn root_signature(all: &[DxilEntryResource]) -> Vec<u32> {
    let header: u32 = 6;
    let param: u32 = 3;
    let table: u32 = 2;
    let range: u32 = 5;
    let resources: Vec<&DxilEntryResource> = all.iter().filter(|r| r.heap == 0).collect();
    let n = resources.len() as u32;
    let mut rts0 = vec![1, n, header * 4, 0, 0, 0xC00];
    for i in 0..n {
        let payload = (header + param * n + (table + range) * i) * 4;
        rts0.extend_from_slice(&[0, 0, payload]);
    }
    for (i, r) in resources.iter().enumerate() {
        let ranges = (header + param * n + (table + range) * (i as u32) + table) * 4;
        rts0.extend_from_slice(&[1, ranges, r.cls, r.size, r.lower_bound, r.space, 0]);
    }
    let part = (rts0.len() * 4) as u32;
    let total = 36 + 8 + part;
    let mut container = vec![
        0x4342_5844, // DXBC
        0,
        0,
        0,
        0,
        1,
        total,
        1,
        36,
        0x3053_5452, // RTS0
        part,
    ];
    container.extend_from_slice(&rts0);
    container
}

#[derive(Default)]
struct Flags {
    nnan: u32,
    ninf: u32,
    cmp: u32,
    reassoc: u32,
    contract: u32,
    arcp: u32,
    barriers: u32,
    grads: u32,
    scaled_grads: u32,
    vout: u32,
    fdivs: u32,
    fast_fdivs: u32,
    fences: String,
}

struct TranslateResult {
    ok: bool,
    deferred: bool,
    stage: &'static str,
    reason: String,
    refl: String,
    flags: Flags,
    air: u64,
    dis: Sha256,
    tags: Sha256,
    suffix: String,
    ms: f64,
    variants: Vec<TranslateResult>,
}

impl TranslateResult {
    fn new() -> Self {
        Self {
            ok: false,
            deferred: false,
            stage: "-",
            reason: String::new(),
            refl: "-".to_owned(),
            flags: Flags::default(),
            air: 0xcbf2_9ce4_8422_2325,
            dis: Sha256::new(),
            tags: Sha256::new(),
            suffix: String::new(),
            ms: 0.0,
            variants: Vec::new(),
        }
    }
}

struct Config {
    count_flags: bool,
    no_metal: bool,
    init_only: bool,
    out_dir: Option<PathBuf>,
    use_dir: Option<PathBuf>,
    dis_dir: Option<PathBuf>,
    metal_cache_dir: Option<PathBuf>,
    folder: PathBuf,
    pipelines_file: Option<PathBuf>,
    only_line: u32,
    metal_version: u32,
    shader_flags: u32,
}

struct State {
    cfg: Config,
    device: ObjcId,
    empty_fragment: ObjcId,
    metallib_name: String,
    metallib_count: u32,
    tool_ms: f64,
}

impl State {
    fn common(&self) -> Sm50ShaderCommonData {
        Sm50ShaderCommonData {
            next: ptr::null(),
            ty: SM50_SHADER_COMMON,
            metal_version: self.cfg.metal_version,
            flags: self.cfg.shader_flags,
        }
    }

    fn empty_fragment(&mut self) -> ObjcId {
        if self.empty_fragment.is_null() && !self.device.is_null() {
            unsafe {
                let src = ObjcOwned(nsstring("fragment void ps_empty() {}"));
                let new_lib_fn: unsafe extern "C" fn(
                    ObjcId,
                    ObjcSel,
                    ObjcId,
                    ObjcId,
                    *mut ObjcId,
                ) -> ObjcId = std::mem::transmute(objc_msgSend as *const c_void);
                let lib = ObjcOwned(new_lib_fn(
                    self.device,
                    sel(c"newLibraryWithSource:options:error:"),
                    src.0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ));
                if !lib.0.is_null() {
                    let fn_name = ObjcOwned(nsstring("ps_empty"));
                    let new_fn: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) -> ObjcId =
                        std::mem::transmute(objc_msgSend as *const c_void);
                    self.empty_fragment =
                        new_fn(lib.0, sel(c"newFunctionWithName:"), fn_name.0);
                }
            }
        }
        self.empty_fragment
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.empty_fragment.is_null() {
            unsafe { objc_release(self.empty_fragment) };
        }
        if !self.device.is_null() {
            unsafe { objc_release(self.device) };
        }
    }
}

fn parse_air(ctx: &LlvmContext, data: &[u8]) -> Result<dxmt_tools::LlvmModule, String> {
    let magic = b"\xde\xc0\x17\x0b";
    let Some(at) = data.windows(4).position(|w| w == magic) else {
        return Err("no bitcode in the metallib".to_owned());
    };
    parse_bitcode(ctx, &data[at..], "", false)
}

fn count_flags(data: &[u8], flags: &mut Flags) {
    let ctx = LlvmContext::new();
    let Ok(module) = parse_air(&ctx, data) else {
        return;
    };
    let mut f = unsafe { LLVMGetFirstFunction(module.0) };
    while !f.is_null() {
        let mut bb = unsafe { LLVMGetFirstBasicBlock(f) };
        while !bb.is_null() {
            let mut inst = unsafe { LLVMGetFirstInstruction(bb) };
            while !inst.is_null() {
                if !unsafe { LLVMIsACallInst(inst) }.is_null() {
                    let called = unsafe { LLVMGetCalledValue(inst) };
                    let fn_val = if called.is_null() {
                        ptr::null_mut()
                    } else {
                        unsafe { LLVMIsAFunction(called) }
                    };
                    if !fn_val.is_null() {
                        let name = unsafe { value_name(fn_val) };
                        let arg = |i: u32| -> String {
                            let op = unsafe { LLVMGetArgOperand(inst, i) };
                            if op.is_null() || unsafe { LLVMIsAConstantInt(op) }.is_null() {
                                "?".to_owned()
                            } else {
                                unsafe { LLVMConstIntGetZExtValue(op) }.to_string()
                            }
                        };
                        if name == "air.atomic.fence" {
                            if !flags.fences.is_empty() {
                                flags.fences.push(',');
                            }
                            flags.fences.push_str(&arg(0));
                            flags.fences.push(':');
                            flags.fences.push_str(&arg(2));
                        }
                        if name == "air.wg.barrier" {
                            flags.barriers += 1;
                        }
                        if name.starts_with("air.sample_texture") && name.contains("_grad") {
                            flags.grads += 1;
                            let n_args = unsafe { LLVMGetNumArgOperands(inst) };
                            for i in 0..n_args {
                                let a = unsafe { LLVMGetArgOperand(inst, i) };
                                if !a.is_null()
                                    && !unsafe { LLVMIsAInstruction(a) }.is_null()
                                    && unsafe { LLVMGetInstructionOpcode(a) } == LLVM_OPCODE_FMUL
                                {
                                    flags.scaled_grads += 1;
                                    break;
                                }
                            }
                        }
                    }
                }
                if unsafe { LLVMCanValueUseFastMathFlags(inst) } != 0 {
                    let fmf = unsafe { LLVMGetFastMathFlags(inst) };
                    if (fmf & LLVM_FAST_MATH_NO_NANS) != 0 {
                        flags.nnan += 1;
                    }
                    if (fmf & LLVM_FAST_MATH_NO_INFS) != 0 {
                        flags.ninf += 1;
                    }
                    if !unsafe { LLVMIsAFCmpInst(inst) }.is_null() && fmf != 0 {
                        flags.cmp += 1;
                    }
                    if (fmf & LLVM_FAST_MATH_ALLOW_REASSOC) != 0 {
                        flags.reassoc += 1;
                    }
                    if (fmf & LLVM_FAST_MATH_ALLOW_CONTRACT) != 0 {
                        flags.contract += 1;
                    }
                    if (fmf & LLVM_FAST_MATH_ALLOW_RECIPROCAL) != 0 {
                        flags.arcp += 1;
                    }
                    if unsafe { LLVMGetInstructionOpcode(inst) } == LLVM_OPCODE_FDIV {
                        flags.fdivs += 1;
                        if fmf != 0 {
                            flags.fast_fdivs += 1;
                        }
                    }
                }
                inst = unsafe { LLVMGetNextInstruction(inst) };
            }
            bb = unsafe { LLVMGetNextBasicBlock(bb) };
        }
        f = unsafe { LLVMGetNextFunction(f) };
    }

    let key = c"air.vertex";
    let n_nodes = unsafe { LLVMGetNamedMetadataNumOperands(module.0, key.as_ptr()) };
    if n_nodes > 0 {
        let mut nodes: Vec<LLVMValueRef> = vec![ptr::null_mut(); n_nodes as usize];
        unsafe { LLVMGetNamedMetadataOperands(module.0, key.as_ptr(), nodes.as_mut_ptr()) };
        for node in nodes {
            let n_ops = unsafe { LLVMGetMDNodeNumOperands(node) };
            if n_ops > 0 {
                let mut ops: Vec<LLVMValueRef> = vec![ptr::null_mut(); n_ops as usize];
                unsafe { LLVMGetMDNodeOperands(node, ops.as_mut_ptr()) };
                let fn_val = unsafe { LLVMIsAFunction(ops[0]) };
                if !fn_val.is_null() {
                    let ft = unsafe { LLVMGlobalGetValueType(fn_val) };
                    let ret = unsafe { LLVMGetReturnType(ft) };
                    if unsafe { LLVMGetTypeKind(ret) } == LLVM_STRUCT_TYPE_KIND {
                        let count = unsafe { LLVMCountStructElementTypes(ret) } as usize;
                        let mut fields = vec![ptr::null_mut(); count];
                        if count > 0 {
                            unsafe { LLVMGetStructElementTypes(ret, fields.as_mut_ptr()) };
                        }
                        for field in fields {
                            if unsafe { LLVMGetTypeKind(field) } == LLVM_VECTOR_TYPE_KIND {
                                flags.vout += unsafe { LLVMGetVectorSize(field) };
                            } else {
                                flags.vout += 1;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn tags_hash(p: &[u8], h: &mut Sha256) {
    let size = p.len();
    let has = |at: usize, n: usize| at <= size && n <= size - at;
    let is_tag = |at: usize, tag: &[u8; 4]| &p[at..at + 4] == tag;
    let u64_at = |at: usize| -> u64 {
        u64::from_le_bytes(p[at..at + 8].try_into().unwrap())
    };
    let walk = |mut at: usize, keep: &[&[u8; 4]], public_offset: &mut u64, h: &mut Sha256| -> usize {
        while has(at, 4) && !is_tag(at, b"ENDT") {
            if !has(at, 6) {
                return 0;
            }
            let n = u16::from_le_bytes([p[at + 4], p[at + 5]]) as usize;
            if !has(at + 6, n) {
                return 0;
            }
            if keep.iter().any(|tag| is_tag(at, tag)) {
                h.add(&p[at..at + 4]);
                h.add(&p[at + 6..at + 6 + n]);
            }
            if is_tag(at, b"OFFT") && n >= 8 {
                *public_offset = u64_at(at + 6);
            }
            at += 6 + n;
        }
        if has(at, 4) { at + 4 } else { 0 }
    };

    let mut count = 0u32;
    let mut at = if has(0, 88) && is_tag(0, b"MTLB") {
        let list_off = u64_at(24);
        if usize::try_from(list_off).is_ok_and(|o| has(o, 8)) {
            list_off as usize
        } else {
            0
        }
    } else {
        0
    };
    if at != 0 {
        count = u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
        at += 8;
    }
    for _ in 0..count {
        if at == 0 {
            break;
        }
        let mut offset = u64::MAX;
        let mut unused = 0u64;
        at = walk(at, &[b"NAME", b"TYPE", b"VERS", b"TESS"], &mut offset, h);
        let pub_off = u64_at(40);
        let metadata = pub_off.wrapping_add(offset);
        if offset == u64::MAX
            || metadata < offset
            || usize::try_from(metadata).is_err_and(|_| true)
            || !has(metadata as usize, 4)
            || walk(metadata as usize + 4, &[b"VATT", b"VATY"], &mut unused, h) == 0
        {
            at = 0;
        }
    }
    if at == 0 {
        h.add(b"malformed");
    }
}

fn describe(data: &[u8], file: &str, result: &mut TranslateResult, state: &mut State) {
    let start = Instant::now();
    let ctx = LlvmContext::new();
    let text = match parse_air(&ctx, data) {
        Ok(m) => print_module_to_string(m.0),
        Err(err) => format!("; dxil-translate: {err}\n"),
    };
    result.dis.add(text.as_bytes());
    if let Some(dir) = &state.cfg.dis_dir {
        let _ = fs::write(dir.join(format!("{file}.ll")), text.as_bytes());
    }
    tags_hash(data, &mut result.tags);
    state.tool_ms += start.elapsed().as_secs_f64() * 1000.0;
}

fn reflection_hash(shader: Sm50ShaderT, refl: &MtlShaderReflection) -> String {
    let mut h = Sha256::new();
    let refl_bytes = unsafe {
        slice::from_raw_parts((refl as *const MtlShaderReflection).cast::<u8>(), size_of::<MtlShaderReflection>())
    };
    h.add(refl_bytes);
    if refl.num_constant_buffers > 4096 || refl.num_arguments > 4096 {
        h.add(b"counts out of range");
        return h.hex();
    }
    let mut cbs = vec![
        MtlSm50ShaderArgument {
            ty: 0xA5A5_A5A5,
            sm50_binding_slot: 0xA5A5_A5A5,
            flags: 0xA5A5_A5A5,
            structure_ptr_offset: 0xA5A5_A5A5,
        };
        refl.num_constant_buffers as usize
    ];
    let mut args = vec![
        MtlSm50ShaderArgument {
            ty: 0xA5A5_A5A5,
            sm50_binding_slot: 0xA5A5_A5A5,
            flags: 0xA5A5_A5A5,
            structure_ptr_offset: 0xA5A5_A5A5,
        };
        refl.num_arguments as usize
    ];
    unsafe { SM50GetArgumentsInfo(shader, cbs.as_mut_ptr(), args.as_mut_ptr()) };
    let cb_bytes = unsafe {
        slice::from_raw_parts(cbs.as_ptr().cast::<u8>(), cbs.len() * size_of::<MtlSm50ShaderArgument>())
    };
    let arg_bytes = unsafe {
        slice::from_raw_parts(args.as_ptr().cast::<u8>(), args.len() * size_of::<MtlSm50ShaderArgument>())
    };
    h.add(cb_bytes);
    h.add(arg_bytes);
    h.hex()
}

struct VertexShader {
    bytes: Vec<u8>,
    outputs: BTreeSet<String>,
}

fn semantic(e: &DxilEntryElement, row: u32) -> String {
    if e.kind == DXIL_SEMANTIC_POSITION {
        return "SV_POSITION".to_owned();
    }
    let raw = if e.name.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(e.name) }.to_string_lossy().to_ascii_uppercase()
    };
    let idx = if row < e.num_semantic_indices && !e.semantic_indices.is_null() {
        unsafe { *e.semantic_indices.add(row as usize) }
    } else {
        row
    };
    format!("{raw}{idx}")
}

const K_IA_FORMATS: [u32; 43] = [
    1, 3, 4, 6, 7, 9, 10, 12, 13, 15, 16, 18, 19, 21, 22, 24, 25, 27, 28, 29, 30, 31, 32, 33, 34,
    35, 36, 37, 38, 39, 41, 42, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55,
];

fn input_layout(vs: &DxilEntryInfo, formats: Option<usize>) -> Vec<Sm50IaInputElement> {
    let mut elements = Vec::new();
    let inputs = if vs.num_inputs == 0 || vs.inputs.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(vs.inputs, vs.num_inputs as usize) }
    };
    for e in inputs {
        if e.kind == DXIL_SEMANTIC_ARBITRARY {
            for r in 0..e.rows {
                let reg = (e.start_row as u32).wrapping_add(r);
                elements.push(Sm50IaInputElement {
                    reg,
                    slot: 0,
                    aligned_byte_offset: 16 * reg,
                    format: 31, // MTLAttributeFormatFloat4
                    step_function_and_rate: 0,
                });
            }
        }
    }
    if let Some(k) = formats {
        let n = elements.len();
        for (i, elem) in elements.iter_mut().enumerate() {
            elem.format = K_IA_FORMATS[(i + k * n) % K_IA_FORMATS.len()];
        }
    }
    elements
}

fn entry_resources(entry: &DxilEntryInfo) -> Vec<DxilEntryResource> {
    if entry.num_resources == 0 || entry.resources.is_null() {
        Vec::new()
    } else {
        unsafe { slice::from_raw_parts(entry.resources, entry.num_resources as usize) }.to_vec()
    }
}

fn library(bitcode: Sm50BitcodeT, result: &mut TranslateResult, state: &mut State) -> ObjcId {
    let mut data = Sm50CompiledBitcode {
        data: ptr::null(),
        size: 0,
    };
    unsafe { SM50GetCompiledBitcode(bitcode, &raw mut data) };
    let file = if state.metallib_count != 0 {
        format!("{}.{}", state.metallib_name, state.metallib_count)
    } else {
        state.metallib_name.clone()
    };
    state.metallib_count += 1;

    let orig_slice = if data.data.is_null() || data.size == 0 {
        &[][..]
    } else {
        unsafe { slice::from_raw_parts(data.data.cast::<u8>(), data.size as usize) }
    };

    if let Some(out_dir) = &state.cfg.out_dir {
        let _ = fs::write(out_dir.join(format!("{file}.metallib")), orig_slice);
    }

    let used_owned: Option<Vec<u8>> = state.cfg.use_dir.as_ref().and_then(|use_dir| {
        let p = use_dir.join(format!("{file}.metallib"));
        if p.exists() { fs::read(p).ok() } else { None }
    });
    let bytes = used_owned.as_deref().unwrap_or(orig_slice);

    if state.cfg.count_flags {
        count_flags(bytes, &mut result.flags);
    }
    for &b in bytes {
        result.air = (result.air ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    if state.cfg.no_metal || state.cfg.dis_dir.is_some() {
        describe(bytes, &file, result, state);
    }

    if state.device.is_null() {
        unsafe { SM50DestroyBitcode(bitcode) };
        return ptr::null_mut();
    }

    let dispatch = unsafe {
        dispatch_data_create(
            bytes.as_ptr().cast(),
            bytes.len(),
            ptr::null_mut(),
            ptr::null(),
        )
    };
    unsafe { SM50DestroyBitcode(bitcode) };
    let mut err: ObjcId = ptr::null_mut();
    let new_lib_fn: unsafe extern "C" fn(ObjcId, ObjcSel, *mut c_void, *mut ObjcId) -> ObjcId =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    let lib = unsafe {
        new_lib_fn(
            state.device,
            sel(c"newLibraryWithData:error:"),
            dispatch,
            &raw mut err,
        )
    };
    unsafe { dispatch_release(dispatch) };
    if lib.is_null() {
        result.reason = unsafe { nserror_first_line(err, "no library") };
    }
    lib
}

fn new_function(lib: ObjcId, name: &str) -> ObjcId {
    if lib.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let ns_name = ObjcOwned(nsstring(name));
        let f: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) -> ObjcId =
            std::mem::transmute(objc_msgSend as *const c_void);
        f(lib, sel(c"newFunctionWithName:"), ns_name.0)
    }
}

fn mesh_pipeline(
    state: &State,
    object_lib: ObjcId,
    mesh_lib: ObjcId,
    object_name: &str,
    mesh_name: &str,
    result: &mut TranslateResult,
) {
    if state.device.is_null() {
        result.ok = true;
        return;
    }
    let obj_fn = ObjcOwned(new_function(object_lib, object_name));
    let mesh_fn = ObjcOwned(new_function(mesh_lib, mesh_name));
    if obj_fn.0.is_null() || mesh_fn.0.is_null() {
        if result.reason.is_empty() {
            result.reason = "no object or mesh function in the library".to_owned();
        }
        return;
    }
    unsafe {
        let cls = objc_getClass(c"MTLMeshRenderPipelineDescriptor".as_ptr());
        let new_fn: unsafe extern "C" fn(ObjcClass, ObjcSel) -> ObjcId =
            std::mem::transmute(objc_msgSend as *const c_void);
        let desc = ObjcOwned(new_fn(cls, sel(c"new")));
        let set_id: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) =
            std::mem::transmute(objc_msgSend as *const c_void);
        let set_usize: unsafe extern "C" fn(ObjcId, ObjcSel, usize) =
            std::mem::transmute(objc_msgSend as *const c_void);
        let set_bool: unsafe extern "C" fn(ObjcId, ObjcSel, bool) =
            std::mem::transmute(objc_msgSend as *const c_void);
        set_id(desc.0, sel(c"setObjectFunction:"), obj_fn.0);
        set_id(desc.0, sel(c"setMeshFunction:"), mesh_fn.0);
        set_usize(desc.0, sel(c"setPayloadMemoryLength:"), 16256);
        set_bool(desc.0, sel(c"setRasterizationEnabled:"), false);
        let mut err: ObjcId = ptr::null_mut();
        let make_pso: unsafe extern "C" fn(
            ObjcId,
            ObjcSel,
            ObjcId,
            usize,
            *mut ObjcId,
            *mut ObjcId,
        ) -> ObjcId = std::mem::transmute(objc_msgSend as *const c_void);
        let pso = ObjcOwned(make_pso(
            state.device,
            sel(c"newRenderPipelineStateWithMeshDescriptor:options:reflection:error:"),
            desc.0,
            0,
            ptr::null_mut(),
            &raw mut err,
        ));
        if pso.0.is_null() {
            result.reason = nserror_first_line(err, "no pipeline");
            return;
        }
    }
    result.ok = true;
}

struct Shader {
    handle: Sm50ShaderT,
    entry: DxilEntryInfo,
    refl: MtlShaderReflection,
    hash: String,
    error: String,
}

impl Shader {
    fn new() -> Self {
        Self {
            handle: ptr::null_mut(),
            entry: DxilEntryInfo::default(),
            refl: MtlShaderReflection::filled_a5(),
            hash: "-".to_owned(),
            error: String::new(),
        }
    }

    fn init(&mut self, bytes: &[u8]) -> bool {
        self.refl = MtlShaderReflection::filled_a5();
        let mut err: Sm50ErrorT = ptr::null_mut();
        if unsafe {
            SM50Initialize(
                bytes.as_ptr().cast(),
                bytes.len(),
                &raw mut self.handle,
                &raw mut self.refl,
                &raw mut err,
            )
        } != 0
        {
            self.handle = ptr::null_mut();
            self.error = first_line(&error_text(err));
            return false;
        }
        unsafe { DXILGetEntry(self.handle, &raw mut self.entry) };
        self.hash = reflection_hash(self.handle, &self.refl);
        true
    }
}

impl Drop for Shader {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { SM50Destroy(self.handle) };
        }
    }
}

fn translate_geometry(
    gs: Sm50ShaderT,
    entry: &DxilEntryInfo,
    vertex_shaders: &[VertexShader],
    last_chance: bool,
    result: &mut TranslateResult,
    state: &mut State,
) {
    let mut needs = BTreeSet::new();
    let inputs = if entry.num_inputs == 0 || entry.inputs.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(entry.inputs, entry.num_inputs as usize) }
    };
    for e in inputs {
        if e.kind == DXIL_SEMANTIC_ARBITRARY || e.kind == DXIL_SEMANTIC_POSITION {
            for r in 0..e.rows {
                needs.insert(semantic(e, r));
            }
        }
    }
    let partner = vertex_shaders.iter().find(|v| needs.is_subset(&v.outputs));
    let Some(partner) = partner else {
        result.deferred = !last_chance;
        result.reason = "no vertex shader in the folder writes its inputs".to_owned();
        return;
    };

    let mut vs = Shader::new();
    if !vs.init(&partner.bytes) {
        result.reason = vs.error.clone();
        return;
    }
    let mut resources = entry_resources(&vs.entry);
    resources.extend_from_slice(&entry_resources(entry));
    let rootsig_blob = root_signature(&resources);
    let common = state.common();
    let list = Sm50ShaderPsoGeometryShaderData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_PSO_GEOMETRY_SHADER,
        strip_topology: false,
    };
    let elements = input_layout(&vs.entry, None);
    let ia = Sm50ShaderIaInputLayoutData {
        next: (&raw const list).cast(),
        ty: SM50_SHADER_IA_INPUT_LAYOUT,
        index_buffer_format: SM50_INDEX_BUFFER_FORMAT_NONE,
        slot_mask: if elements.is_empty() { 0 } else { 1 },
        num_elements: elements.len() as u32,
        elements: elements.as_ptr(),
    };
    let object_args = Sm50ShaderRootSignatureData {
        next: (&raw const ia).cast(),
        ty: SM50_SHADER_ROOT_SIGNATURE,
        bytecode: rootsig_blob.as_ptr().cast(),
        bytecode_length: rootsig_blob.len() * 4,
    };
    let mesh_args = Sm50ShaderRootSignatureData {
        next: (&raw const list).cast(),
        ty: SM50_SHADER_ROOT_SIGNATURE,
        bytecode: rootsig_blob.as_ptr().cast(),
        bytecode_length: rootsig_blob.len() * 4,
    };
    let mut object_bitcode: Sm50BitcodeT = ptr::null_mut();
    let mut mesh_bitcode: Sm50BitcodeT = ptr::null_mut();
    let mut error: Sm50ErrorT = ptr::null_mut();
    if unsafe {
        SM50CompileGeometryPipelineVertex(
            vs.handle,
            gs,
            (&raw const object_args).cast(),
            c"vs_object".as_ptr(),
            &raw mut object_bitcode,
            &raw mut error,
        )
    } != 0
        || unsafe {
            SM50CompileGeometryPipelineGeometry(
                vs.handle,
                gs,
                (&raw const mesh_args).cast(),
                c"gs_mesh".as_ptr(),
                &raw mut mesh_bitcode,
                &raw mut error,
            )
        } != 0
    {
        result.reason = first_line(&error_text(error));
        if !object_bitcode.is_null() {
            unsafe { SM50DestroyBitcode(object_bitcode) };
        }
        return;
    }
    let object_lib = ObjcOwned(library(object_bitcode, result, state));
    let mesh_lib = ObjcOwned(library(mesh_bitcode, result, state));
    mesh_pipeline(state, object_lib.0, mesh_lib.0, "vs_object", "gs_mesh", result);
}

struct Chain<'a> {
    layout: bool,
    formats: Option<usize>,
    so: bool,
    gspt: bool,
    sample_mask: u32,
    unorm_mask: u32,
    dual: bool,
    no_depth: bool,
    index_format: u32,
    tess_factor: u32,
    strip: bool,
    rootsig: Option<&'a [u32]>,
}

impl Default for Chain<'_> {
    fn default() -> Self {
        Self {
            layout: true,
            formats: None,
            so: false,
            gspt: false,
            sample_mask: 0xffff_ffff,
            unorm_mask: 0,
            dual: false,
            no_depth: false,
            index_format: SM50_INDEX_BUFFER_FORMAT_NONE,
            tess_factor: 0,
            strip: false,
            rootsig: None,
        }
    }
}

fn root_node(c: &Chain<'_>, ty: u32, next: *const c_void) -> Sm50ShaderRootSignatureData {
    match c.rootsig {
        Some(rs) => Sm50ShaderRootSignatureData {
            next,
            ty,
            bytecode: rs.as_ptr().cast(),
            bytecode_length: rs.len() * 4,
        },
        None => Sm50ShaderRootSignatureData {
            next,
            ty,
            bytecode: ptr::null(),
            bytecode_length: 0,
        },
    }
}

fn slots_root_signature(reflections: &[&MtlShaderReflection]) -> Vec<u32> {
    let mut slots: BTreeSet<(u32, u32)> = BTreeSet::new();
    for refl in reflections {
        let mut add = |cls: u32, mask: u64, base: u32| {
            for bit in 0..64u32 {
                if ((mask >> bit) & 1) != 0 {
                    slots.insert((cls, base + bit));
                }
            }
        };
        add(DXIL_RESOURCE_CLASS_SRV, refl.srv_slot_mask_lo, 0);
        add(DXIL_RESOURCE_CLASS_SRV, refl.srv_slot_mask_hi, 64);
        add(DXIL_RESOURCE_CLASS_UAV, refl.uav_slot_mask, 0);
        add(
            DXIL_RESOURCE_CLASS_CBUFFER,
            u64::from(refl.constant_buffer_slot_mask),
            0,
        );
        add(
            DXIL_RESOURCE_CLASS_SAMPLER,
            u64::from(refl.sampler_slot_mask),
            0,
        );
    }
    let resources: Vec<DxilEntryResource> = slots
        .into_iter()
        .map(|(cls, slot)| DxilEntryResource {
            cls,
            space: 0,
            lower_bound: slot,
            size: 1,
            heap: 0,
        })
        .collect();
    root_signature(&resources)
}

fn variant<F: FnOnce(&mut TranslateResult, &mut State)>(
    base: &mut TranslateResult,
    tag: &str,
    state: &mut State,
    body: F,
) {
    let mut r = TranslateResult::new();
    r.stage = base.stage;
    r.refl = base.refl.clone();
    r.suffix = tag.to_owned();
    let file = state.metallib_name.clone();
    state.metallib_name = format!("{file}#{tag}");
    state.metallib_count = 0;
    let outer = state.tool_ms;
    let start = Instant::now();
    body(&mut r, state);
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    r.ms = elapsed - (state.tool_ms - outer);
    state.tool_ms = outer + elapsed;
    state.metallib_name = file;
    base.variants.push(r);
}

fn compile_one(
    s: &Shader,
    c: &Chain<'_>,
    r: &mut TranslateResult,
    state: &State,
) -> Sm50BitcodeT {
    let vertex = s.entry.stage == DXIL_SHADER_KIND_VERTEX;
    let pixel = s.entry.stage == DXIL_SHADER_KIND_PIXEL;
    let common = state.common();
    let elements = if vertex {
        input_layout(&s.entry, c.formats)
    } else {
        Vec::new()
    };
    let ia = Sm50ShaderIaInputLayoutData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_IA_INPUT_LAYOUT,
        index_buffer_format: SM50_INDEX_BUFFER_FORMAT_NONE,
        slot_mask: if elements.is_empty() { 0 } else { 1 },
        num_elements: elements.len() as u32,
        elements: elements.as_ptr(),
    };
    let next: *const c_void = if vertex && c.layout {
        (&raw const ia).cast()
    } else {
        (&raw const common).cast()
    };
    let mut pt = Sm50ShaderGsPassThroughData {
        next,
        ty: SM50_SHADER_GS_PASS_THROUGH,
        data_encoded: u32::MAX,
        rasterization_disabled: false,
    };
    if c.gspt {
        pt.data_encoded = u32::from_le_bytes([0, 0, 255, 255]);
    }
    let mut so_elements = Vec::new();
    let mut so = Sm50ShaderEmulateVertexStreamOutputData {
        next,
        ty: SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT,
        num_output_slots: 0,
        num_elements: 0,
        strides: [0; 4],
        elements: ptr::null(),
    };
    if c.so {
        let mut registers = BTreeSet::new();
        let outputs = if s.entry.num_outputs == 0 || s.entry.outputs.is_null() {
            &[]
        } else {
            unsafe { slice::from_raw_parts(s.entry.outputs, s.entry.num_outputs as usize) }
        };
        for o in outputs {
            if o.start_row >= 0 {
                registers.insert(o.start_row);
            }
        }
        let mut offset = 0u32;
        for reg in registers {
            for component in 0..4u32 {
                so_elements.push(Sm50StreamOutputElement {
                    reg_id: reg as u32,
                    component,
                    output_slot: 0,
                    offset,
                });
                offset += 4;
            }
        }
        so.num_elements = so_elements.len() as u32;
        so.strides[0] = offset;
        so.elements = so_elements.as_ptr();
    }
    let mut pso = Sm50ShaderPsoPixelShaderData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_PSO_PIXEL_SHADER,
        sample_mask: c.sample_mask,
        dual_source_blending: c.dual,
        disable_depth_output: c.no_depth,
        unorm_output_reg_mask: c.unorm_mask,
        pixel_formats: [0; 8],
    };
    if pixel {
        let valid = s.refl.valid_render_targets();
        for i in 0..8usize {
            if (valid & (1 << i)) != 0 {
                pso.pixel_formats[i] = MTL_PIXEL_FORMAT_RGBA8_UNORM;
            }
        }
    }
    let chain: *const c_void = if vertex {
        if c.so {
            (&raw const so).cast()
        } else {
            (&raw const pt).cast()
        }
    } else if pixel {
        (&raw const pso).cast()
    } else {
        (&raw const common).cast()
    };
    let rootsig = root_node(
        c,
        SM50_SHADER_ROOT_SIGNATURE,
        if vertex { next } else { chain },
    );
    let args = if c.rootsig.is_some() {
        (&raw const rootsig).cast()
    } else {
        chain
    };
    let mut bitcode: Sm50BitcodeT = ptr::null_mut();
    let mut error: Sm50ErrorT = ptr::null_mut();
    if unsafe { SM50Compile(s.handle, args, c"main".as_ptr(), &raw mut bitcode, &raw mut error) }
        != 0
    {
        r.reason = first_line(&error_text(error));
        return ptr::null_mut();
    }
    bitcode
}

fn standalone(s: &Shader, c: &Chain<'_>, r: &mut TranslateResult, state: &mut State) {
    let bitcode = compile_one(s, c, r, state);
    if bitcode.is_null() {
        return;
    }
    let lib = ObjcOwned(library(bitcode, r, state));
    if state.device.is_null() {
        r.ok = true;
        return;
    }
    let function = ObjcOwned(new_function(lib.0, "main"));
    if function.0.is_null() {
        if r.reason.is_empty() {
            r.reason = "no function \"main\" in the library".to_owned();
        }
        return;
    }
    if s.entry.stage == DXIL_SHADER_KIND_PIXEL {
        r.ok = true;
        return;
    }
    let mut err: ObjcId = ptr::null_mut();
    let pipeline = if s.entry.stage == DXIL_SHADER_KIND_COMPUTE {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, *mut ObjcId) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            ObjcOwned(f(
                state.device,
                sel(c"newComputePipelineStateWithFunction:error:"),
                function.0,
                &raw mut err,
            ))
        }
    } else {
        unsafe {
            let cls = objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr());
            let new_fn: unsafe extern "C" fn(ObjcClass, ObjcSel) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            let desc = ObjcOwned(new_fn(cls, sel(c"new")));
            let set_usize: unsafe extern "C" fn(ObjcId, ObjcSel, usize) =
                std::mem::transmute(objc_msgSend as *const c_void);
            let set_id: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) =
                std::mem::transmute(objc_msgSend as *const c_void);
            set_usize(
                desc.0,
                sel(c"setInputPrimitiveTopology:"),
                MTL_PRIMITIVE_TOPOLOGY_CLASS_TRIANGLE,
            );
            set_id(desc.0, sel(c"setVertexFunction:"), function.0);
            let empty_frag = state.empty_fragment();
            set_id(desc.0, sel(c"setFragmentFunction:"), empty_frag);
            let make_pso: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, *mut ObjcId) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            ObjcOwned(make_pso(
                state.device,
                sel(c"newRenderPipelineStateWithDescriptor:error:"),
                desc.0,
                &raw mut err,
            ))
        }
    };
    r.ok = !pipeline.0.is_null();
    if !r.ok {
        r.reason = unsafe { nserror_first_line(err, "no pipeline") };
    }
}

fn standalone_variants(s: &Shader, result: &mut TranslateResult, state: &mut State) {
    if s.entry.stage == DXIL_SHADER_KIND_VERTEX {
        variant(result, "nolayout", state, |r, st| {
            standalone(
                s,
                &Chain {
                    layout: false,
                    ..Chain::default()
                },
                r,
                st,
            );
        });
        variant(result, "f4", state, |r, st| {
            standalone(s, &Chain::default(), r, st);
        });
        let n = input_layout(&s.entry, None).len();
        if n > 0 {
            let mut k = 0usize;
            while k * n < K_IA_FORMATS.len() {
                variant(result, &format!("fmt{k}"), state, |r, st| {
                    standalone(
                        s,
                        &Chain {
                            formats: Some(k),
                            ..Chain::default()
                        },
                        r,
                        st,
                    );
                });
                k += 1;
            }
        }
        variant(result, "so", state, |r, st| {
            standalone(
                s,
                &Chain {
                    so: true,
                    ..Chain::default()
                },
                r,
                st,
            );
        });
        variant(result, "gspt", state, |r, st| {
            standalone(
                s,
                &Chain {
                    gspt: true,
                    ..Chain::default()
                },
                r,
                st,
            );
        });
    } else if s.entry.stage == DXIL_SHADER_KIND_PIXEL {
        variant(result, "d", state, |r, st| {
            standalone(s, &Chain::default(), r, st);
        });
        variant(result, "v", state, |r, st| {
            standalone(
                s,
                &Chain {
                    sample_mask: 0x1,
                    dual: true,
                    no_depth: true,
                    unorm_mask: 0xff,
                    ..Chain::default()
                },
                r,
                st,
            );
        });
    }
    let rootsig = slots_root_signature(&[&s.refl]);
    variant(result, "rs", state, |r, st| {
        standalone(
            s,
            &Chain {
                rootsig: Some(&rootsig),
                ..Chain::default()
            },
            r,
            st,
        );
    });
}

fn hull_pipeline(
    vs: &Shader,
    hs: &Shader,
    ds: &Shader,
    c: &Chain<'_>,
    r: &mut TranslateResult,
    state: &mut State,
) {
    let common = state.common();
    let tess = Sm50ShaderPsoTessellatorData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_PSO_TESSELLATOR,
        max_potential_tess_factor: if c.tess_factor != 0 {
            c.tess_factor
        } else {
            ds.refl.max_potential_tess_factor()
        },
    };
    let elements = input_layout(&vs.entry, None);
    let ia = Sm50ShaderIaInputLayoutData {
        next: (&raw const tess).cast(),
        ty: SM50_SHADER_IA_INPUT_LAYOUT,
        index_buffer_format: c.index_format,
        slot_mask: if elements.is_empty() { 0 } else { 1 },
        num_elements: elements.len() as u32,
        elements: elements.as_ptr(),
    };
    let pt = Sm50ShaderGsPassThroughData {
        next: (&raw const tess).cast(),
        ty: SM50_SHADER_GS_PASS_THROUGH,
        data_encoded: u32::MAX,
        rasterization_disabled: false,
    };
    let vertex_part = root_node(c, SM50_SHADER_ROOT_SIGNATURE2, (&raw const ia).cast());
    let hull_rootsig = root_node(
        c,
        SM50_SHADER_ROOT_SIGNATURE,
        (&raw const vertex_part).cast(),
    );
    let domain_rootsig = root_node(c, SM50_SHADER_ROOT_SIGNATURE, (&raw const pt).cast());
    let mut hull: Sm50BitcodeT = ptr::null_mut();
    let mut domain: Sm50BitcodeT = ptr::null_mut();
    let mut error: Sm50ErrorT = ptr::null_mut();
    if unsafe {
        SM50CompileTessellationPipelineHull(
            vs.handle,
            hs.handle,
            if c.rootsig.is_some() {
                (&raw const hull_rootsig).cast()
            } else {
                (&raw const ia).cast()
            },
            c"vshs_main".as_ptr(),
            &raw mut hull,
            &raw mut error,
        )
    } != 0
    {
        r.reason = first_line(&error_text(error));
        return;
    }
    let hull_lib = ObjcOwned(library(hull, r, state));
    if unsafe {
        SM50CompileTessellationPipelineDomain(
            hs.handle,
            ds.handle,
            if c.rootsig.is_some() {
                (&raw const domain_rootsig).cast()
            } else {
                (&raw const pt).cast()
            },
            c"ds_main".as_ptr(),
            &raw mut domain,
            &raw mut error,
        )
    } != 0
    {
        r.reason = first_line(&error_text(error));
        return;
    }
    let domain_lib = ObjcOwned(library(domain, r, state));
    if !state.device.is_null() {
        let hull_fn = ObjcOwned(new_function(hull_lib.0, "vshs_main"));
        let domain_fn = ObjcOwned(new_function(domain_lib.0, "ds_main"));
        if hull_fn.0.is_null() || domain_fn.0.is_null() {
            if r.reason.is_empty() {
                r.reason = "no vertex-hull or domain function in the library".to_owned();
            }
            return;
        }
    }
    r.ok = true;
}

fn geometry_pipeline(
    vs: &Shader,
    gs: &Shader,
    c: &Chain<'_>,
    r: &mut TranslateResult,
    state: &mut State,
) {
    let common = state.common();
    let elements = input_layout(&vs.entry, None);
    let ia = Sm50ShaderIaInputLayoutData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_IA_INPUT_LAYOUT,
        index_buffer_format: SM50_INDEX_BUFFER_FORMAT_NONE,
        slot_mask: if elements.is_empty() { 0 } else { 1 },
        num_elements: elements.len() as u32,
        elements: elements.as_ptr(),
    };
    let object_pso = Sm50ShaderPsoGeometryShaderData {
        next: (&raw const ia).cast(),
        ty: SM50_SHADER_PSO_GEOMETRY_SHADER,
        strip_topology: c.strip,
    };
    let mesh_pso = Sm50ShaderPsoGeometryShaderData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_PSO_GEOMETRY_SHADER,
        strip_topology: c.strip,
    };
    let object_part = root_node(
        c,
        SM50_SHADER_ROOT_SIGNATURE2,
        (&raw const object_pso).cast(),
    );
    let object_rootsig = root_node(
        c,
        SM50_SHADER_ROOT_SIGNATURE,
        (&raw const object_part).cast(),
    );
    let mesh_rootsig = root_node(
        c,
        SM50_SHADER_ROOT_SIGNATURE,
        (&raw const mesh_pso).cast(),
    );
    let mut object: Sm50BitcodeT = ptr::null_mut();
    let mut mesh: Sm50BitcodeT = ptr::null_mut();
    let mut error: Sm50ErrorT = ptr::null_mut();
    if unsafe {
        SM50CompileGeometryPipelineVertex(
            vs.handle,
            gs.handle,
            if c.rootsig.is_some() {
                (&raw const object_rootsig).cast()
            } else {
                (&raw const object_pso).cast()
            },
            c"vsgs_main".as_ptr(),
            &raw mut object,
            &raw mut error,
        )
    } != 0
    {
        r.reason = first_line(&error_text(error));
        return;
    }
    let object_lib = ObjcOwned(library(object, r, state));
    if unsafe {
        SM50CompileGeometryPipelineGeometry(
            vs.handle,
            gs.handle,
            if c.rootsig.is_some() {
                (&raw const mesh_rootsig).cast()
            } else {
                (&raw const mesh_pso).cast()
            },
            c"gs_main".as_ptr(),
            &raw mut mesh,
            &raw mut error,
        )
    } != 0
    {
        r.reason = first_line(&error_text(error));
        return;
    }
    let mesh_lib = ObjcOwned(library(mesh, r, state));
    mesh_pipeline(state, object_lib.0, mesh_lib.0, "vsgs_main", "gs_main", r);
}

fn stem(file: &str) -> &str {
    for suffix in [
        ".vs.dxbc",
        ".hs.dxbc",
        ".ds.dxbc",
        ".gs.dxbc",
        ".ps.dxbc",
        ".cs.dxbc",
        ".dxbc",
    ] {
        if let Some(s) = file.strip_suffix(suffix) {
            return s;
        }
    }
    file
}

fn member(folder: &Path, stem_name: &str, kind: u32) -> Result<Shader, String> {
    let name = format!("{stem_name}.{}.dxbc", stage_name(kind));
    let Ok(bytes) = fs::read(folder.join(&name)) else {
        return Err(format!("no {} for {stem_name}", stage_name(kind)));
    };
    let mut s = Shader::new();
    if !s.init(&bytes) {
        return Err(format!("{name}: {}", s.error));
    }
    if s.entry.stage != kind {
        return Err(format!("{name} is not a {} shader", stage_name(kind)));
    }
    Ok(s)
}

fn translate_pipeline(file: &str, bytes: &[u8], state: &mut State) -> TranslateResult {
    let mut result = TranslateResult::new();
    let geometry = file.ends_with(".gs.dxbc");
    let kind = if geometry {
        DXIL_SHADER_KIND_GEOMETRY
    } else {
        DXIL_SHADER_KIND_HULL
    };
    let mut primary = Shader::new();
    if !primary.init(bytes) {
        result.reason = primary.error.clone();
        return result;
    }
    result.stage = stage_name(primary.entry.stage);
    result.refl = primary.hash.clone();
    if primary.entry.stage != kind {
        result.reason = format!("not a {} shader", stage_name(kind));
        return result;
    }
    let st = stem(file);
    let vs = match member(&state.cfg.folder, st, DXIL_SHADER_KIND_VERTEX) {
        Ok(s) => s,
        Err(e) => {
            result.reason = e;
            return result;
        }
    };
    let ds = if geometry {
        None
    } else {
        match member(&state.cfg.folder, st, DXIL_SHADER_KIND_DOMAIN) {
            Ok(s) => Some(s),
            Err(e) => {
                result.reason = e;
                return result;
            }
        }
    };

    let run = |r: &mut TranslateResult, c: &Chain<'_>, state_ref: &mut State| {
        if geometry {
            geometry_pipeline(&vs, &primary, c, r, state_ref);
        } else {
            hull_pipeline(&vs, &primary, ds.as_ref().unwrap(), c, r, state_ref);
        }
    };
    run(&mut result, &Chain::default(), state);
    if !state.cfg.no_metal {
        return result;
    }
    if geometry {
        variant(&mut result, "s0", state, |r, state_ref| {
            run(r, &Chain::default(), state_ref);
        });
        variant(&mut result, "s1", state, |r, state_ref| {
            run(
                r,
                &Chain {
                    strip: true,
                    ..Chain::default()
                },
                state_ref,
            );
        });
    } else {
        for format in 0..3u32 {
            for factor in [64u32, 8u32] {
                variant(
                    &mut result,
                    &format!("i{format}t{factor}"),
                    state,
                    |r, state_ref| {
                        run(
                            r,
                            &Chain {
                                index_format: format,
                                tess_factor: factor,
                                ..Chain::default()
                            },
                            state_ref,
                        );
                    },
                );
            }
        }
    }
    let rootsig = if geometry {
        slots_root_signature(&[&vs.refl, &primary.refl])
    } else {
        slots_root_signature(&[&vs.refl, &primary.refl, &ds.as_ref().unwrap().refl])
    };
    variant(&mut result, "rs", state, |r, state_ref| {
        run(
            r,
            &Chain {
                rootsig: Some(&rootsig),
                ..Chain::default()
            },
            state_ref,
        );
    });
    result
}

fn dxbc(s: &Shader, result: &mut TranslateResult, state: &mut State) {
    match s.entry.stage {
        DXIL_SHADER_KIND_COMPUTE | DXIL_SHADER_KIND_VERTEX | DXIL_SHADER_KIND_PIXEL => {
            standalone(s, &Chain::default(), result, state);
            if state.cfg.no_metal {
                standalone_variants(s, result, state);
            }
        }
        DXIL_SHADER_KIND_DOMAIN => {
            result.reason = format!("no hs for {}", stem(&state.metallib_name));
        }
        other => {
            result.reason = format!(
                "{} shaders are named <name>.{}.dxbc",
                stage_name(other),
                stage_name(other)
            );
        }
    }
}

fn translate(
    bytes: &[u8],
    vertex_shaders: &mut Vec<VertexShader>,
    last_chance: bool,
    state: &mut State,
) -> TranslateResult {
    let mut result = TranslateResult::new();
    let mut s = Shader::new();
    if !s.init(bytes) {
        result.reason = s.error.clone();
        return result;
    }
    let shader = s.handle;
    let entry = s.entry;
    let refl = s.refl;
    result.stage = stage_name(entry.stage);
    result.refl = s.hash.clone();
    if state.cfg.init_only {
        result.ok = true;
        return result;
    }
    if entry.is_dxil == 0 {
        dxbc(&s, &mut result, state);
        return result;
    }
    if entry.stage == DXIL_SHADER_KIND_GEOMETRY {
        translate_geometry(shader, &entry, vertex_shaders, last_chance, &mut result, state);
        return result;
    }

    let rootsig_blob = root_signature(&entry_resources(&entry));
    let common = state.common();
    let elements = if entry.stage == DXIL_SHADER_KIND_VERTEX {
        input_layout(&entry, None)
    } else {
        Vec::new()
    };
    let ia = Sm50ShaderIaInputLayoutData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_IA_INPUT_LAYOUT,
        index_buffer_format: SM50_INDEX_BUFFER_FORMAT_NONE,
        slot_mask: if elements.is_empty() { 0 } else { 1 },
        num_elements: elements.len() as u32,
        elements: elements.as_ptr(),
    };
    let mut pso = Sm50ShaderPsoPixelShaderData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_PSO_PIXEL_SHADER,
        sample_mask: 0xffff_ffff,
        dual_source_blending: false,
        disable_depth_output: false,
        unorm_output_reg_mask: 0,
        pixel_formats: [0; 8],
    };
    let valid = refl.valid_render_targets();
    for i in 0..8usize {
        if (valid & (1 << i)) != 0 {
            pso.pixel_formats[i] = MTL_PIXEL_FORMAT_RGBA8_UNORM;
        }
    }
    let rootsig = Sm50ShaderRootSignatureData {
        next: if entry.stage == DXIL_SHADER_KIND_VERTEX {
            (&raw const ia).cast()
        } else if entry.stage == DXIL_SHADER_KIND_PIXEL {
            (&raw const pso).cast()
        } else {
            (&raw const common).cast()
        },
        ty: SM50_SHADER_ROOT_SIGNATURE,
        bytecode: rootsig_blob.as_ptr().cast(),
        bytecode_length: rootsig_blob.len() * 4,
    };

    let keep_vertex = |vertex_shaders: &mut Vec<VertexShader>| {
        if entry.stage != DXIL_SHADER_KIND_VERTEX {
            return;
        }
        let mut v = VertexShader {
            bytes: bytes.to_vec(),
            outputs: BTreeSet::new(),
        };
        let outputs = if entry.num_outputs == 0 || entry.outputs.is_null() {
            &[]
        } else {
            unsafe { slice::from_raw_parts(entry.outputs, entry.num_outputs as usize) }
        };
        for e in outputs {
            if e.kind == DXIL_SEMANTIC_ARBITRARY || e.kind == DXIL_SEMANTIC_POSITION {
                for r in 0..e.rows {
                    v.outputs.insert(semantic(e, r));
                }
            }
        }
        vertex_shaders.push(v);
    };

    let mut bitcode: Sm50BitcodeT = ptr::null_mut();
    let mut error: Sm50ErrorT = ptr::null_mut();
    if unsafe {
        SM50Compile(
            shader,
            (&raw const rootsig).cast(),
            c"main".as_ptr(),
            &raw mut bitcode,
            &raw mut error,
        )
    } != 0
    {
        result.reason = first_line(&error_text(error));
        return result;
    }
    let lib = ObjcOwned(library(bitcode, &mut result, state));
    if state.device.is_null() {
        let mut vs_bitcode: Sm50BitcodeT = ptr::null_mut();
        if entry.stage == DXIL_SHADER_KIND_PIXEL
            && unsafe {
                DXILCompilePassThroughVertex(shader, &raw mut vs_bitcode, &raw mut error)
            } != 0
        {
            result.reason = first_line(&error_text(error));
        } else {
            if !vs_bitcode.is_null() {
                let _ = ObjcOwned(library(vs_bitcode, &mut result, state));
            }
            keep_vertex(vertex_shaders);
            result.ok = true;
        }
        return result;
    }

    let function = ObjcOwned(new_function(lib.0, "main"));
    if function.0.is_null() {
        if result.reason.is_empty() {
            result.reason = "no function \"main\" in the library".to_owned();
        }
        return result;
    }

    let mut err: ObjcId = ptr::null_mut();
    let pipeline = if entry.stage == DXIL_SHADER_KIND_COMPUTE {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, *mut ObjcId) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            ObjcOwned(f(
                state.device,
                sel(c"newComputePipelineStateWithFunction:error:"),
                function.0,
                &raw mut err,
            ))
        }
    } else {
        unsafe {
            let cls = objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr());
            let new_fn: unsafe extern "C" fn(ObjcClass, ObjcSel) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            let desc = ObjcOwned(new_fn(cls, sel(c"new")));
            let set_usize: unsafe extern "C" fn(ObjcId, ObjcSel, usize) =
                std::mem::transmute(objc_msgSend as *const c_void);
            let set_id: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) =
                std::mem::transmute(objc_msgSend as *const c_void);
            set_usize(
                desc.0,
                sel(c"setInputPrimitiveTopology:"),
                MTL_PRIMITIVE_TOPOLOGY_CLASS_TRIANGLE,
            );
            let _vs_lib_keep;
            let _vs_fn_keep;
            if entry.stage == DXIL_SHADER_KIND_VERTEX {
                set_id(desc.0, sel(c"setVertexFunction:"), function.0);
                let empty_frag = state.empty_fragment();
                set_id(desc.0, sel(c"setFragmentFunction:"), empty_frag);
            } else {
                let mut vs_bitcode: Sm50BitcodeT = ptr::null_mut();
                if DXILCompilePassThroughVertex(shader, &raw mut vs_bitcode, &raw mut error) != 0 {
                    result.reason = first_line(&error_text(error));
                    return result;
                }
                _vs_lib_keep = ObjcOwned(library(vs_bitcode, &mut result, state));
                _vs_fn_keep = ObjcOwned(new_function(_vs_lib_keep.0, "vs_passthrough"));
                set_id(desc.0, sel(c"setVertexFunction:"), _vs_fn_keep.0);
                set_id(desc.0, sel(c"setFragmentFunction:"), function.0);
                let get_id: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
                    std::mem::transmute(objc_msgSend as *const c_void);
                let get_idx: unsafe extern "C" fn(ObjcId, ObjcSel, usize) -> ObjcId =
                    std::mem::transmute(objc_msgSend as *const c_void);
                let attachments = get_id(desc.0, sel(c"colorAttachments"));
                for i in 0..8usize {
                    if (valid & (1 << i)) != 0 {
                        let att = get_idx(attachments, sel(c"objectAtIndexedSubscript:"), i);
                        set_usize(
                            att,
                            sel(c"setPixelFormat:"),
                            MTL_PIXEL_FORMAT_RGBA8_UNORM as usize,
                        );
                    }
                }
                let outputs = if entry.num_outputs == 0 || entry.outputs.is_null() {
                    &[]
                } else {
                    slice::from_raw_parts(entry.outputs, entry.num_outputs as usize)
                };
                for o in outputs {
                    if matches!(
                        o.kind,
                        DXIL_SEMANTIC_DEPTH
                            | DXIL_SEMANTIC_DEPTH_LESS_EQUAL
                            | DXIL_SEMANTIC_DEPTH_GREATER_EQUAL
                            | DXIL_SEMANTIC_STENCIL_REF
                    ) {
                        set_usize(
                            desc.0,
                            sel(c"setDepthAttachmentPixelFormat:"),
                            MTL_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8 as usize,
                        );
                        set_usize(
                            desc.0,
                            sel(c"setStencilAttachmentPixelFormat:"),
                            MTL_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8 as usize,
                        );
                    }
                }
            }
            let make_pso: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, *mut ObjcId) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const c_void);
            ObjcOwned(make_pso(
                state.device,
                sel(c"newRenderPipelineStateWithDescriptor:error:"),
                desc.0,
                &raw mut err,
            ))
        }
    };
    if !pipeline.0.is_null() {
        keep_vertex(vertex_shaders);
        result.ok = true;
        return result;
    }
    result.reason = unsafe { nserror_first_line(err, "no pipeline") };
    result
}

fn print_result(name: &str, r: TranslateResult, ms: f64, cfg: &Config) {
    if r.ok {
        if cfg.init_only {
            println!("init {name} {} refl={}", r.stage, r.refl);
        } else if cfg.no_metal {
            println!(
                "ok {name} {} {ms:.1} air={:016x} dis={} refl={} tags={}",
                r.stage,
                r.air,
                r.dis.hex(),
                r.refl,
                r.tags.hex()
            );
        } else if cfg.count_flags {
            let fences = if r.flags.fences.is_empty() {
                "-"
            } else {
                &r.flags.fences
            };
            println!(
                "ok {name} {} {ms:.1} fence={fences} barrier={} grad={}/{} nnan={} ninf={} cmp={} reassoc={} contract={} arcp={} vout={} fdiv={}/{}",
                r.stage,
                r.flags.barriers,
                r.flags.scaled_grads,
                r.flags.grads,
                r.flags.nnan,
                r.flags.ninf,
                r.flags.cmp,
                r.flags.reassoc,
                r.flags.contract,
                r.flags.arcp,
                r.flags.vout,
                r.flags.fast_fdivs,
                r.flags.fdivs
            );
        } else {
            println!("ok {name} {} {ms:.1} air={:016x}", r.stage, r.air);
        }
    } else if cfg.no_metal || cfg.init_only {
        println!("fail {name} {} refl={} {}", r.stage, r.refl, r.reason);
    } else {
        println!("fail {name} {}", r.reason);
    }
}

// ---- --pipelines mode ----

const K_DXGI_FORMATS: [(u32, u32); 98] = [
    (1, 123),
    (2, 125),
    (3, 123),
    (4, 124),
    (5, 53),
    (6, 55),
    (7, 53),
    (8, 54),
    (9, 115),
    (10, 115),
    (11, 110),
    (12, 113),
    (13, 112),
    (14, 114),
    (15, 103),
    (16, 105),
    (17, 103),
    (18, 104),
    (19, 260),
    (20, 260),
    (21, 260),
    (22, 261),
    (23, 91),
    (24, 90),
    (25, 91),
    (26, 92),
    (27, 70),
    (28, 70),
    (29, 71),
    (30, 73),
    (31, 72),
    (32, 74),
    (33, 63),
    (34, 65),
    (35, 60),
    (36, 63),
    (37, 62),
    (38, 64),
    (39, 53),
    (40, 252),
    (41, 55),
    (42, 53),
    (43, 54),
    (44, 260),
    (45, 260),
    (46, 260),
    (47, 261),
    (48, 33),
    (49, 30),
    (50, 33),
    (51, 32),
    (52, 34),
    (53, 23),
    (54, 25),
    (55, 250),
    (56, 20),
    (57, 23),
    (58, 22),
    (59, 24),
    (60, 13),
    (61, 10),
    (62, 13),
    (63, 12),
    (64, 14),
    (65, 1),
    (67, 93),
    (68, 241),
    (69, 240),
    (70, 130),
    (71, 130),
    (72, 131),
    (73, 132),
    (74, 132),
    (75, 133),
    (76, 134),
    (77, 134),
    (78, 135),
    (79, 140),
    (80, 140),
    (81, 141),
    (82, 142),
    (83, 142),
    (84, 143),
    (85, 40),
    (86, 43),
    (87, 80),
    (88, 80),
    (90, 80),
    (91, 81),
    (92, 80),
    (93, 81),
    (94, 151),
    (95, 151),
    (96, 150),
    (97, 152),
    (98, 152),
    (99, 153),
    (115, 42),
];

fn metal_format(dxgi: u32) -> u32 {
    K_DXGI_FORMATS
        .iter()
        .find(|&&(d, _)| d == dxgi)
        .map_or(MTL_PIXEL_FORMAT_INVALID, |&(_, m)| m)
}

#[derive(Default)]
struct PipelineLine {
    compute: bool,
    cs: String,
    vs: String,
    ps: String,
    gs: String,
    rs: String,
    rtv: Vec<u32>,
    dsv: u32,
    dual: bool,
}

fn is_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn parse_u32_decimal(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 10 || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_line(line: &str) -> Result<PipelineLine, String> {
    let t: Vec<&str> = line.split(' ').collect();
    let mut i = 1usize;
    let mut p = PipelineLine::default();

    let take = |i: &mut usize, key: &str| -> Option<String> {
        let prefix = format!("{key}=");
        if *i < t.len() && t[*i].starts_with(&prefix) {
            let val = t[*i][prefix.len()..].to_owned();
            *i += 1;
            Some(val)
        } else {
            None
        }
    };
    let need = |i: &mut usize, key: &str| -> Result<String, String> {
        take(i, key).ok_or_else(|| format!("expected {key}="))
    };
    let check_hash = |v: String, embedded: bool| -> Result<String, String> {
        if is_hash(&v) || (embedded && v == "embedded") {
            Ok(v)
        } else {
            Err(format!("not a hash: {v}"))
        }
    };
    let check_num = |v: &str| -> Result<u32, String> {
        parse_u32_decimal(v).ok_or_else(|| format!("not a number: {v}"))
    };

    if t[0] == "cs" {
        p.compute = true;
        p.cs = check_hash(need(&mut i, "cs")?, false)?;
        p.rs = check_hash(need(&mut i, "rs")?, true)?;
    } else if t[0] == "gfx" {
        if let Some(v) = take(&mut i, "vs") {
            p.vs = check_hash(v, false)?;
        }
        if let Some(v) = take(&mut i, "ps") {
            p.ps = check_hash(v, false)?;
        }
        if let Some(v) = take(&mut i, "gs") {
            p.gs = check_hash(v, false)?;
        }
        p.rs = check_hash(need(&mut i, "rs")?, true)?;
        let rtv_s = need(&mut i, "rtv")?;
        if !rtv_s.is_empty() {
            for item in rtv_s.split(',') {
                if p.rtv.len() == 8 {
                    return Err("more than 8 render targets".to_owned());
                }
                p.rtv.push(check_num(item)?);
            }
        }
        p.dsv = check_num(&need(&mut i, "dsv")?)?;
        let _ = check_num(&need(&mut i, "topology")?)?;
        let _ = check_num(&need(&mut i, "samples")?)?;
        let blend0 = need(&mut i, "blend0")?;
        if blend0 != "off" {
            let factors: Vec<&str> = blend0.split(',').collect();
            if factors.len() != 6 {
                return Err("blend0 is not off or six numbers".to_owned());
            }
            for (k, item) in factors.iter().enumerate() {
                let f = check_num(item)?;
                p.dual |= (16..=19).contains(&f) && k != 2 && k != 5;
            }
        }
        let _ = check_num(&need(&mut i, "mask0")?)?;
    } else {
        return Err("neither a cs nor a gfx line".to_owned());
    }
    if i == t.len() {
        Ok(p)
    } else {
        Err(format!("unexpected {}", t[i]))
    }
}

struct Loaded {
    bytes: Vec<u8>,
    shader: Shader,
}

impl Loaded {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            shader: Shader::new(),
        }
    }
}

fn has_part(b: &[u8], fourcc: &[u8; 4]) -> bool {
    if b.len() < 32 || &b[..4] != b"DXBC" {
        return false;
    }
    let count = read_u32_le(b, 28) as usize;
    let mut i = 0usize;
    while i < count && 32 + 4 * (i + 1) <= b.len() {
        let offset = read_u32_le(b, 32 + 4 * i) as usize;
        if offset + 4 <= b.len() && &b[offset..offset + 4] == fourcc {
            return true;
        }
        i += 1;
    }
    false
}

fn pipeline(line: &str, state: &mut State) -> TranslateResult {
    let mut r = TranslateResult::new();
    let p = match parse_line(line) {
        Ok(p) => p,
        Err(err) => {
            r.reason = format!("pipelines.txt: {err}");
            return r;
        }
    };
    let mut cs = Loaded::new();
    let mut vs = Loaded::new();
    let mut ps = Loaded::new();
    let mut gs = Loaded::new();
    let mut refl = Sha256::new();
    {
        let mut parts: [(&str, &str, &mut Loaded); 4] = [
            ("cs", &p.cs, &mut cs),
            ("vs", &p.vs, &mut vs),
            ("ps", &p.ps, &mut ps),
            ("gs", &p.gs, &mut gs),
        ];
        for (role, hash, loaded) in &mut parts {
            if hash.is_empty() {
                continue;
            }
            let file = format!("{role}-{hash}.dxil");
            let Ok(bytes) = fs::read(state.cfg.folder.join(&file)) else {
                r.reason = format!("can't read {file}");
                return r;
            };
            loaded.bytes = bytes;
            if !loaded.shader.init(&loaded.bytes) {
                r.reason = format!("{role}: {}", loaded.shader.error);
                return r;
            }
            refl.add(role.as_bytes());
            refl.add(loaded.shader.hash.as_bytes());
        }
    }
    r.stage = if p.compute { "cs" } else { "gfx" };
    r.refl = if p.compute {
        cs.shader.hash.clone()
    } else {
        refl.hex()
    };
    if !p.compute && p.vs.is_empty() {
        r.reason = "no vertex shader".to_owned();
        return r;
    }
    let blob = if p.rs != "embedded" {
        let rs_file = format!("rs-{}.bin", p.rs);
        let Ok(b) = fs::read(state.cfg.folder.join(&rs_file)) else {
            r.reason = format!("can't read {rs_file}");
            return r;
        };
        b
    } else {
        Vec::new()
    };
    if p.rs == "embedded" {
        for (role, hash, loaded) in [
            ("cs", &p.cs, &cs),
            ("vs", &p.vs, &vs),
            ("ps", &p.ps, &ps),
        ] {
            if !hash.is_empty() && !has_part(&loaded.bytes, b"RTS0") {
                r.reason = format!("rs=embedded: {role} has no RTS0 part");
                return r;
            }
        }
    } else if !has_part(&blob, b"RTS0") {
        r.reason = format!("rs-{}.bin has no RTS0 part", p.rs);
        return r;
    }

    let rootsig = |own: &Loaded, next: *const c_void| -> Sm50ShaderRootSignatureData {
        let bytes = if p.rs == "embedded" {
            &own.bytes
        } else {
            &blob
        };
        Sm50ShaderRootSignatureData {
            next,
            ty: SM50_SHADER_ROOT_SIGNATURE,
            bytecode: bytes.as_ptr().cast(),
            bytecode_length: bytes.len(),
        }
    };
    let done = |failed: c_int,
                bitcode: &mut Sm50BitcodeT,
                error: &mut Sm50ErrorT,
                r: &mut TranslateResult,
                state: &mut State|
     -> bool {
        if failed != 0 {
            r.reason = first_line(&error_text(*error));
        } else {
            let _ = library(*bitcode, r, state);
        }
        *bitcode = ptr::null_mut();
        *error = ptr::null_mut();
        failed == 0
    };

    let mut bitcode: Sm50BitcodeT = ptr::null_mut();
    let mut error: Sm50ErrorT = ptr::null_mut();

    if p.compute {
        let mut common = state.common();
        let rootsig_node = rootsig(&cs, ptr::null());
        common.next = (&raw const rootsig_node).cast();
        let rc = unsafe {
            SM50Compile(
                cs.shader.handle,
                (&raw const common).cast(),
                c"cs_main".as_ptr(),
                &raw mut bitcode,
                &raw mut error,
            )
        };
        r.ok = done(rc, &mut bitcode, &mut error, &mut r, state);
        return r;
    }

    let mut pixel_formats = [0u32; 8];
    for (i, &dxgi) in p.rtv.iter().enumerate() {
        if dxgi == 0 {
            continue;
        }
        if i >= 2 && p.dual {
            break;
        }
        pixel_formats[i] = metal_format(dxgi);
        if pixel_formats[i] == 0 {
            r.reason = format!("no Metal pixel format for DXGI format {dxgi}");
            return r;
        }
    }
    if p.dsv != 0 && metal_format(p.dsv) == 0 {
        r.reason = format!("no Metal pixel format for DXGI format {}", p.dsv);
        return r;
    }

    let compile_pixel = |r: &mut TranslateResult,
                         state: &mut State,
                         bitcode: &mut Sm50BitcodeT,
                         error: &mut Sm50ErrorT|
     -> bool {
        if p.ps.is_empty() {
            return true;
        }
        let common = state.common();
        let pso = Sm50ShaderPsoPixelShaderData {
            next: (&raw const common).cast(),
            ty: SM50_SHADER_PSO_PIXEL_SHADER,
            sample_mask: 0xffff_ffff,
            dual_source_blending: p.dual,
            disable_depth_output: false,
            unorm_output_reg_mask: 0,
            pixel_formats,
        };
        let rootsig_node = rootsig(&ps, (&raw const pso).cast());
        let name = CString::new(format!("ps_main{}", &p.ps[..8])).unwrap();
        let rc = unsafe {
            SM50Compile(
                ps.shader.handle,
                (&raw const rootsig_node).cast(),
                name.as_ptr(),
                bitcode,
                error,
            )
        };
        done(rc, bitcode, error, r, state)
    };

    let elements = input_layout(&vs.shader.entry, None);
    let slot_mask = if elements.is_empty() { 0 } else { 1 };
    let common = state.common();

    if !p.gs.is_empty() {
        let gs_data = Sm50ShaderPsoGeometryShaderData {
            next: (&raw const common).cast(),
            ty: SM50_SHADER_PSO_GEOMETRY_SHADER,
            strip_topology: false,
        };
        let ia = Sm50ShaderIaInputLayoutData {
            next: (&raw const gs_data).cast(),
            ty: SM50_SHADER_IA_INPUT_LAYOUT,
            index_buffer_format: SM50_INDEX_BUFFER_FORMAT_NONE,
            slot_mask,
            num_elements: elements.len() as u32,
            elements: elements.as_ptr(),
        };
        let object_args = rootsig(&vs, (&raw const ia).cast());
        let mesh_args = rootsig(&vs, (&raw const gs_data).cast());
        if !compile_pixel(&mut r, state, &mut bitcode, &mut error) {
            return r;
        }
        let rc_obj = unsafe {
            SM50CompileGeometryPipelineVertex(
                vs.shader.handle,
                gs.shader.handle,
                (&raw const object_args).cast(),
                c"vsgs_main".as_ptr(),
                &raw mut bitcode,
                &raw mut error,
            )
        };
        if !done(rc_obj, &mut bitcode, &mut error, &mut r, state) {
            return r;
        }
        let rc_mesh = unsafe {
            SM50CompileGeometryPipelineGeometry(
                vs.shader.handle,
                gs.shader.handle,
                (&raw const mesh_args).cast(),
                c"gs_main".as_ptr(),
                &raw mut bitcode,
                &raw mut error,
            )
        };
        r.ok = done(rc_mesh, &mut bitcode, &mut error, &mut r, state);
        return r;
    }

    let ia = Sm50ShaderIaInputLayoutData {
        next: (&raw const common).cast(),
        ty: SM50_SHADER_IA_INPUT_LAYOUT,
        index_buffer_format: SM50_INDEX_BUFFER_FORMAT_NONE,
        slot_mask,
        num_elements: elements.len() as u32,
        elements: elements.as_ptr(),
    };
    let vs_args = rootsig(&vs, (&raw const ia).cast());
    let rc_vs = unsafe {
        SM50Compile(
            vs.shader.handle,
            (&raw const vs_args).cast(),
            c"vs_main".as_ptr(),
            &raw mut bitcode,
            &raw mut error,
        )
    };
    if !done(rc_vs, &mut bitcode, &mut error, &mut r, state) {
        return r;
    }
    r.ok = compile_pixel(&mut r, state, &mut bitcode, &mut error);
    r
}

fn run_folder(cfg: Config) -> i32 {
    let entries = match fs::read_dir(&cfg.folder) {
        Ok(rd) => rd,
        Err(e) => {
            eprintln!("dxil-translate: can't read {}: {e}", cfg.folder.display());
            return 2;
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|e| e == "dxil" || e == "dxbc")
        {
            files.push(path);
        }
    }
    files.sort();

    if !cfg.no_metal && !cfg.init_only {
        if let Some(cache_dir) = &cfg.metal_cache_dir {
            if let Ok(abs) = std::path::absolute(cache_dir) {
                let _pool = ObjcPool::new();
                unsafe {
                    let s = ObjcOwned(nsstring(&abs.to_string_lossy()));
                    MTLSetShaderCachePath(s.0);
                }
            }
        }
    }
    let device = if cfg.no_metal || cfg.init_only {
        ptr::null_mut()
    } else {
        unsafe { MTLCreateSystemDefaultDevice() }
    };

    let mut state = State {
        cfg,
        device,
        empty_fragment: ptr::null_mut(),
        metallib_name: String::new(),
        metallib_count: 0,
        tool_ms: 0.0,
    };

    let mut ok = 0u32;
    let mut units = 0u32;
    let mut total_ms = 0.0f64;
    let mut slowest_ms = 0.0f64;
    let mut slowest = "-".to_owned();
    let mut vertex_shaders = Vec::new();
    let mut deferred = Vec::new();
    let mut in_group = BTreeSet::new();

    for path in &files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !state.cfg.init_only && name.ends_with(".hs.dxbc") {
            in_group.insert(format!("{}.ds.dxbc", stem(&name)));
        }
    }

    let mut do_translate = |path: &Path, last_chance: bool, deferred_out: &mut Vec<PathBuf>| {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if in_group.contains(&name) {
            return;
        }
        let bytes = fs::read(path).unwrap_or_default();
        state.metallib_name = name.clone();
        state.metallib_count = 0;
        state.tool_ms = 0.0;
        let start = Instant::now();
        let r = {
            let _pool = ObjcPool::new();
            if !state.cfg.init_only
                && (name.ends_with(".hs.dxbc") || name.ends_with(".gs.dxbc"))
            {
                translate_pipeline(&name, &bytes, &mut state)
            } else {
                translate(&bytes, &mut vertex_shaders, last_chance, &mut state)
            }
        };
        if r.deferred {
            deferred_out.push(path.to_path_buf());
            return;
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 - state.tool_ms;
        units += 1;
        if r.ok {
            ok += 1;
            total_ms += ms;
            if ms > slowest_ms {
                slowest_ms = ms;
                slowest = name.clone();
            }
        }
        let mut r = r;
        let variants = std::mem::take(&mut r.variants);
        print_result(&name, r, ms, &state.cfg);
        for v in variants {
            let vname = format!("{name}#{}", v.suffix);
            let vms = v.ms;
            print_result(&vname, v, vms, &state.cfg);
        }
        let _ = io::stdout().flush();
    };

    for path in &files {
        do_translate(path, false, &mut deferred);
    }
    let mut ignored = Vec::new();
    for path in &deferred {
        do_translate(path, true, &mut ignored);
    }
    let mean = if ok > 0 { total_ms / f64::from(ok) } else { 0.0 };
    println!("summary {ok}/{units} ok, mean {mean:.1} ms, slowest {slowest_ms:.1} ms {slowest}");
    if ok == units && units > 0 { 0 } else { 1 }
}

fn run_pipelines(cfg: Config) -> i32 {
    let pipelines_path = cfg.pipelines_file.clone().unwrap();
    let content = match fs::read_to_string(&pipelines_path) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("dxil-translate: can't read {}", pipelines_path.display());
            return 2;
        }
    };
    let mut state = State {
        cfg,
        device: ptr::null_mut(),
        empty_fragment: ptr::null_mut(),
        metallib_name: String::new(),
        metallib_count: 0,
        tool_ms: 0.0,
    };
    let mut ok = 0u32;
    let mut units = 0u32;
    let mut number = 0u32;
    let mut total_ms = 0.0f64;
    let mut slowest_ms = 0.0f64;
    let mut slowest = "-".to_owned();

    for raw_line in content.lines() {
        number += 1;
        if state.cfg.only_line != 0 && number != state.cfg.only_line {
            continue;
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let name = number.to_string();
        state.metallib_name = name.clone();
        state.metallib_count = 0;
        state.tool_ms = 0.0;
        let start = Instant::now();
        let r = pipeline(line, &mut state);
        let ms = start.elapsed().as_secs_f64() * 1000.0 - state.tool_ms;
        units += 1;
        if r.ok {
            ok += 1;
            total_ms += ms;
            if ms > slowest_ms {
                slowest_ms = ms;
                slowest = name.clone();
            }
        }
        print_result(&name, r, ms, &state.cfg);
        let _ = io::stdout().flush();
    }
    let mean = if ok > 0 { total_ms / f64::from(ok) } else { 0.0 };
    println!("summary {ok}/{units} ok, mean {mean:.1} ms, slowest {slowest_ms:.1} ms {slowest}");
    if ok == units && units > 0 { 0 } else { 1 }
}

fn parse_c_ulong_base0(s: &str) -> Option<u32> {
    let first = s.as_bytes().first().copied()?;
    if !first.is_ascii_digit() {
        return None;
    }
    let val = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if hex.is_empty() {
            return None;
        }
        u64::from_str_radix(hex, 16).ok()?
    } else if s.starts_with('0') && s.len() > 1 {
        u64::from_str_radix(&s[1..], 8).ok()?
    } else {
        s.parse::<u64>().ok()?
    };
    Some(val as u32)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut count_flags = false;
    let mut no_metal = false;
    let mut init_only = false;
    let mut out_dir: Option<PathBuf> = None;
    let mut use_dir: Option<PathBuf> = None;
    let mut dis_dir: Option<PathBuf> = None;
    let mut metal_cache_dir: Option<PathBuf> = None;
    let mut folder: Option<PathBuf> = None;
    let mut pipelines_file: Option<PathBuf> = None;
    let mut only_line = 0u32;
    let mut metal_version = SM50_SHADER_METAL_310;
    let mut shader_flags = 0u32;
    let mut usage = false;

    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--flags" {
            count_flags = true;
        } else if arg == "--no-metal" {
            no_metal = true;
        } else if arg == "--initialize-only" {
            init_only = true;
        } else if matches!(arg.as_str(), "--out" | "--use" | "--dis" | "--metal-cache")
            && i + 1 < args.len()
        {
            i += 1;
            let p = PathBuf::from(&args[i]);
            match arg.as_str() {
                "--out" => out_dir = Some(p),
                "--use" => use_dir = Some(p),
                "--dis" => dis_dir = Some(p),
                _ => metal_cache_dir = Some(p),
            }
        } else if arg == "--metal" && i + 1 < args.len() {
            i += 1;
            let v = &args[i];
            if v != "310" && v != "320" {
                usage = true;
            }
            metal_version = if v == "320" {
                SM50_SHADER_METAL_320
            } else {
                SM50_SHADER_METAL_310
            };
        } else if arg == "--pipelines" && i + 1 < args.len() && pipelines_file.is_none() {
            i += 1;
            pipelines_file = Some(PathBuf::from(&args[i]));
        } else if arg == "--line" && i + 1 < args.len() {
            i += 1;
            match parse_c_ulong_base0(&args[i]) {
                Some(n) if n != 0 => only_line = n,
                _ => usage = true,
            }
        } else if arg == "--shader-flags" && i + 1 < args.len() {
            i += 1;
            match parse_c_ulong_base0(&args[i]) {
                Some(n) => shader_flags = n,
                None => usage = true,
            }
        } else if arg.starts_with('-') || folder.is_some() {
            usage = true;
        } else {
            folder = Some(PathBuf::from(arg));
        }
        i += 1;
    }

    let resolved_folder = if let Some(pf) = &pipelines_file {
        if folder.is_some() || !no_metal || init_only {
            usage = true;
        }
        let parent = pf.parent().unwrap_or_else(|| Path::new(""));
        if parent.as_os_str().is_empty() {
            Some(PathBuf::from("."))
        } else {
            Some(parent.to_path_buf())
        }
    } else {
        folder
    };

    if only_line != 0 && pipelines_file.is_none() {
        usage = true;
    }

    let Some(folder_path) = resolved_folder else {
        usage = true;
        eprintln!(
            "usage: dxil-translate <folder> [--flags] [--out <dir>] [--use <dir>] [--dis <dir>] [--metal-cache <dir>] [--no-metal | --initialize-only] [--metal 310|320] [--shader-flags <n>]\n       dxil-translate --pipelines <pipelines.txt> --no-metal [--line <n>] [--dis <dir>] [--out <dir>] [--metal 310|320] [--shader-flags <n>]"
        );
        let _ = usage;
        process::exit(2);
    };
    if usage {
        eprintln!(
            "usage: dxil-translate <folder> [--flags] [--out <dir>] [--use <dir>] [--dis <dir>] [--metal-cache <dir>] [--no-metal | --initialize-only] [--metal 310|320] [--shader-flags <n>]\n       dxil-translate --pipelines <pipelines.txt> --no-metal [--line <n>] [--dis <dir>] [--out <dir>] [--metal 310|320] [--shader-flags <n>]"
        );
        process::exit(2);
    }

    for dir in [&out_dir, &dis_dir, &metal_cache_dir].into_iter().flatten() {
        if let Err(e) = fs::create_dir_all(dir) {
            eprintln!("dxil-translate: can't create {}: {e}", dir.display());
            process::exit(2);
        }
    }

    let cfg = Config {
        count_flags,
        no_metal,
        init_only,
        out_dir,
        use_dir,
        dis_dir,
        metal_cache_dir,
        folder: folder_path,
        pipelines_file,
        only_line,
        metal_version,
        shader_flags,
    };

    let has_pipelines = cfg.pipelines_file.is_some();
    let handle = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            if has_pipelines {
                run_pipelines(cfg)
            } else {
                run_folder(cfg)
            }
        });
    let rc = match handle {
        Ok(h) => h.join().unwrap_or(2),
        Err(_) => {
            eprintln!("dxil-translate: can't start the translation thread");
            2
        }
    };
    process::exit(rc);
}
