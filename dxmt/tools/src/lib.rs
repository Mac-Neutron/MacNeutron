#![allow(dead_code)]

use std::{
    ffi::{CStr, c_char, c_int, c_uint, c_ulonglong, c_void},
    marker::{PhantomData, PhantomPinned},
    ptr, slice,
};

macro_rules! opaque {
    ($($name:ident => $ptr:ident;)*) => {$(
        #[repr(C)]
        pub struct $name {
            _data: [u8; 0],
            _marker: PhantomData<(*mut u8, PhantomPinned)>,
        }
        pub type $ptr = *mut $name;
    )*};
}

opaque! {
    LLVMContext => LLVMContextRef;
    LLVMModule => LLVMModuleRef;
    LLVMType => LLVMTypeRef;
    LLVMValue => LLVMValueRef;
    LLVMBasicBlock => LLVMBasicBlockRef;
    LLVMUse => LLVMUseRef;
}

pub type LLVMBool = c_int;
pub type LLVMOpcode = c_uint;
pub type LLVMTypeKind = c_uint;
pub type LLVMVerifierFailureAction = c_uint;

pub type LLVMAIRDataLayoutCallback = unsafe extern "C" fn(
    ctx: *mut c_void,
    triple: *const c_char,
    triple_len: usize,
    layout: *const c_char,
    layout_len: usize,
    out_len: *mut usize,
) -> *const c_char;

pub const LLVM_OPCODE_FMUL: LLVMOpcode = 13;
pub const LLVM_OPCODE_FDIV: LLVMOpcode = 16;

pub const LLVM_FUNCTION_TYPE_KIND: LLVMTypeKind = 9;
pub const LLVM_STRUCT_TYPE_KIND: LLVMTypeKind = 10;
pub const LLVM_ARRAY_TYPE_KIND: LLVMTypeKind = 11;
pub const LLVM_POINTER_TYPE_KIND: LLVMTypeKind = 12;
pub const LLVM_VECTOR_TYPE_KIND: LLVMTypeKind = 13;
pub const LLVM_SCALABLE_VECTOR_TYPE_KIND: LLVMTypeKind = 17;

pub const LLVM_RETURN_STATUS_ACTION: LLVMVerifierFailureAction = 2;

pub const LLVM_FAST_MATH_ALLOW_REASSOC: c_uint = 1 << 0;
pub const LLVM_FAST_MATH_NO_NANS: c_uint = 1 << 1;
pub const LLVM_FAST_MATH_NO_INFS: c_uint = 1 << 2;
pub const LLVM_FAST_MATH_ALLOW_RECIPROCAL: c_uint = 1 << 4;
pub const LLVM_FAST_MATH_ALLOW_CONTRACT: c_uint = 1 << 5;

unsafe extern "C" {
    pub fn LLVMContextCreate() -> LLVMContextRef;
    pub fn LLVMContextDispose(c: LLVMContextRef);
    pub fn LLVMDisposeMessage(message: *mut c_char);

    pub fn LLVMAIRParseBitcode(
        c: LLVMContextRef,
        data: *const c_char,
        size: usize,
        name: *const c_char,
        name_len: usize,
        callback: Option<LLVMAIRDataLayoutCallback>,
        ctx: *mut c_void,
        out_module: *mut LLVMModuleRef,
        out_message: *mut *mut c_char,
        out_message_len: *mut usize,
    ) -> LLVMBool;

    pub fn LLVMDisposeModule(m: LLVMModuleRef);
    pub fn LLVMSetModuleIdentifier(m: LLVMModuleRef, ident: *const c_char, len: usize);
    pub fn LLVMPrintModuleToString(m: LLVMModuleRef) -> *mut c_char;

    pub fn LLVMGetNamedMetadataNumOperands(m: LLVMModuleRef, name: *const c_char) -> c_uint;
    pub fn LLVMGetNamedMetadataOperands(
        m: LLVMModuleRef,
        name: *const c_char,
        dest: *mut LLVMValueRef,
    );

    pub fn LLVMGetFirstFunction(m: LLVMModuleRef) -> LLVMValueRef;
    pub fn LLVMGetNextFunction(fn_: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMGetFirstGlobal(m: LLVMModuleRef) -> LLVMValueRef;
    pub fn LLVMGetNextGlobal(global_var: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMIsDeclaration(global: LLVMValueRef) -> LLVMBool;
    pub fn LLVMGetIntrinsicID(fn_: LLVMValueRef) -> c_uint;

    pub fn LLVMGetFirstBasicBlock(fn_: LLVMValueRef) -> LLVMBasicBlockRef;
    pub fn LLVMGetNextBasicBlock(bb: LLVMBasicBlockRef) -> LLVMBasicBlockRef;
    pub fn LLVMGetFirstInstruction(bb: LLVMBasicBlockRef) -> LLVMValueRef;
    pub fn LLVMGetNextInstruction(inst: LLVMValueRef) -> LLVMValueRef;

    pub fn LLVMGetInstructionOpcode(inst: LLVMValueRef) -> LLVMOpcode;
    pub fn LLVMGetNumArgOperands(instr: LLVMValueRef) -> c_uint;
    pub fn LLVMGetArgOperand(instr: LLVMValueRef, i: c_uint) -> LLVMValueRef;
    pub fn LLVMGetCalledValue(instr: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMCanValueUseFastMathFlags(inst: LLVMValueRef) -> LLVMBool;
    pub fn LLVMGetFastMathFlags(fp_math_inst: LLVMValueRef) -> c_uint;

    pub fn LLVMTypeOf(val: LLVMValueRef) -> LLVMTypeRef;
    pub fn LLVMGlobalGetValueType(global: LLVMValueRef) -> LLVMTypeRef;
    pub fn LLVMGetValueName2(val: LLVMValueRef, length: *mut usize) -> *const c_char;
    pub fn LLVMIsAFunction(val: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMIsACallInst(val: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMIsAFCmpInst(val: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMIsAConstantInt(val: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMIsAInstruction(val: LLVMValueRef) -> LLVMValueRef;
    pub fn LLVMConstIntGetZExtValue(constant_val: LLVMValueRef) -> c_ulonglong;

    pub fn LLVMGetFirstUse(val: LLVMValueRef) -> LLVMUseRef;
    pub fn LLVMGetNextUse(u: LLVMUseRef) -> LLVMUseRef;
    pub fn LLVMGetUser(u: LLVMUseRef) -> LLVMValueRef;

    pub fn LLVMGetMDNodeNumOperands(v: LLVMValueRef) -> c_uint;
    pub fn LLVMGetMDNodeOperands(v: LLVMValueRef, dest: *mut LLVMValueRef);
    pub fn LLVMGetMDString(v: LLVMValueRef, length: *mut c_uint) -> *const c_char;

    pub fn LLVMGetTypeKind(ty: LLVMTypeRef) -> LLVMTypeKind;
    pub fn LLVMPrintTypeToString(val: LLVMTypeRef) -> *mut c_char;
    pub fn LLVMGetReturnType(function_ty: LLVMTypeRef) -> LLVMTypeRef;
    pub fn LLVMCountParamTypes(function_ty: LLVMTypeRef) -> c_uint;
    pub fn LLVMGetParamTypes(function_ty: LLVMTypeRef, dest: *mut LLVMTypeRef);
    pub fn LLVMAIRGetIdentifiedStructTypes(
        m: LLVMModuleRef,
        out: *mut LLVMTypeRef,
        capacity: usize,
    ) -> usize;
    pub fn LLVMIsOpaqueStruct(struct_ty: LLVMTypeRef) -> LLVMBool;
    pub fn LLVMIsLiteralStruct(struct_ty: LLVMTypeRef) -> LLVMBool;
    pub fn LLVMCountStructElementTypes(struct_ty: LLVMTypeRef) -> c_uint;
    pub fn LLVMGetStructElementTypes(struct_ty: LLVMTypeRef, dest: *mut LLVMTypeRef);
    pub fn LLVMGetElementType(ty: LLVMTypeRef) -> LLVMTypeRef;
    pub fn LLVMGetVectorSize(vector_ty: LLVMTypeRef) -> c_uint;

    pub fn LLVMVerifyModule(
        m: LLVMModuleRef,
        action: LLVMVerifierFailureAction,
        out_message: *mut *mut c_char,
    ) -> LLVMBool;
}

/// RAII wrapper for `LLVMContextRef`.
pub struct LlvmContext(pub LLVMContextRef);

impl LlvmContext {
    pub fn new() -> Self {
        Self(unsafe { LLVMContextCreate() })
    }
}

impl Default for LlvmContext {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LlvmContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LLVMContextDispose(self.0) };
        }
    }
}

/// RAII wrapper for `LLVMModuleRef` (must drop before its `LlvmContext`).
pub struct LlvmModule(pub LLVMModuleRef);

impl Drop for LlvmModule {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LLVMDisposeModule(self.0) };
        }
    }
}

/// Owned LLVM-allocated string freed via `LLVMDisposeMessage`.
pub struct LlvmString(*mut c_char);

impl LlvmString {
    pub unsafe fn from_raw(ptr: *mut c_char) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    pub fn as_bytes(&self) -> &[u8] {
        unsafe { CStr::from_ptr(self.0).to_bytes() }
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(self.as_bytes()).into_owned()
    }
}

impl Drop for LlvmString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LLVMDisposeMessage(self.0) };
        }
    }
}

unsafe extern "C" fn empty_datalayout_cb(
    _ctx: *mut c_void,
    _triple: *const c_char,
    _triple_len: usize,
    _layout: *const c_char,
    _layout_len: usize,
    out_len: *mut usize,
) -> *const c_char {
    static EMPTY: [u8; 1] = [0];
    unsafe { *out_len = 0 };
    EMPTY.as_ptr().cast()
}

/// Parse bitcode bytes into a module in `ctx`. If `clear_datalayout` is true, overrides the
/// module's data layout with an empty string (for DXIL's `i8:32` layout).
pub fn parse_bitcode(
    ctx: &LlvmContext,
    data: &[u8],
    name: &str,
    clear_datalayout: bool,
) -> Result<LlvmModule, String> {
    let mut module = ptr::null_mut();
    let mut msg = ptr::null_mut();
    let mut msg_len = 0usize;
    let cb: Option<LLVMAIRDataLayoutCallback> = if clear_datalayout {
        Some(empty_datalayout_cb)
    } else {
        None
    };
    let failed = unsafe {
        LLVMAIRParseBitcode(
            ctx.0,
            data.as_ptr().cast(),
            data.len(),
            name.as_ptr().cast(),
            name.len(),
            cb,
            ptr::null_mut(),
            &raw mut module,
            &raw mut msg,
            &raw mut msg_len,
        )
    } != 0;
    let err_text = if msg.is_null() {
        String::new()
    } else {
        let s = String::from_utf8_lossy(unsafe { slice::from_raw_parts(msg.cast::<u8>(), msg_len) })
            .into_owned();
        unsafe { LLVMDisposeMessage(msg) };
        s
    };
    if !failed && !module.is_null() {
        Ok(LlvmModule(module))
    } else {
        if !module.is_null() {
            unsafe { LLVMDisposeModule(module) };
        }
        Err(err_text)
    }
}

pub unsafe fn value_name(val: LLVMValueRef) -> String {
    let mut len = 0usize;
    let ptr = unsafe { LLVMGetValueName2(val, &raw mut len) };
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    let bytes = unsafe { slice::from_raw_parts(ptr.cast::<u8>(), len) };
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn print_module_to_string(m: LLVMModuleRef) -> String {
    let raw = unsafe { LLVMPrintModuleToString(m) };
    unsafe { LlvmString::from_raw(raw) }
        .map(|s| s.to_string_lossy())
        .unwrap_or_default()
}

// ---- CommonCrypto SHA-256 (from macOS libSystem) ----

pub const CC_SHA256_DIGEST_LENGTH: usize = 32;

#[repr(C)]
pub struct CcSha256Ctx {
    count: [u32; 2],
    hash: [u32; 8],
    wbuf: [u32; 16],
}

unsafe extern "C" {
    pub fn CC_SHA256_Init(c: *mut CcSha256Ctx) -> c_int;
    pub fn CC_SHA256_Update(c: *mut CcSha256Ctx, data: *const c_void, len: u32) -> c_int;
    pub fn CC_SHA256_Final(md: *mut u8, c: *mut CcSha256Ctx) -> c_int;
    pub fn CC_SHA256(data: *const c_void, len: u32, md: *mut u8) -> *mut u8;
}

pub struct Sha256 {
    ctx: CcSha256Ctx,
}

impl Sha256 {
    pub fn new() -> Self {
        let mut ctx = CcSha256Ctx {
            count: [0; 2],
            hash: [0; 8],
            wbuf: [0; 16],
        };
        unsafe { CC_SHA256_Init(&raw mut ctx) };
        Self { ctx }
    }

    pub fn add(&mut self, data: &[u8]) {
        for chunk in data.chunks(u32::MAX as usize) {
            unsafe {
                CC_SHA256_Update(&raw mut self.ctx, chunk.as_ptr().cast(), chunk.len() as u32);
            }
        }
    }

    pub fn hex(mut self) -> String {
        let mut digest = [0u8; CC_SHA256_DIGEST_LENGTH];
        unsafe { CC_SHA256_Final(digest.as_mut_ptr(), &raw mut self.ctx) };
        hex_lower(&digest)
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; CC_SHA256_DIGEST_LENGTH] {
    let mut digest = [0u8; CC_SHA256_DIGEST_LENGTH];
    if data.len() <= u32::MAX as usize {
        unsafe { CC_SHA256(data.as_ptr().cast(), data.len() as u32, digest.as_mut_ptr()) };
    } else {
        let mut ctx = Sha256::new();
        ctx.add(data);
        unsafe { CC_SHA256_Final(digest.as_mut_ptr(), &raw mut ctx.ctx) };
    }
    digest
}

pub fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn read_u32_le(blob: &[u8], at: usize) -> u32 {
    if at.checked_add(4).is_some_and(|end| end <= blob.len()) {
        u32::from_le_bytes([blob[at], blob[at + 1], blob[at + 2], blob[at + 3]])
    } else {
        0
    }
}
