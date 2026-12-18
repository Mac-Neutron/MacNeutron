use std::{
    collections::HashSet,
    env, fs,
    io::{self, Write},
    process, ptr, slice,
};

use dxmt_tools::{
    CC_SHA256_DIGEST_LENGTH, LLVM_ARRAY_TYPE_KIND, LLVM_FUNCTION_TYPE_KIND,
    LLVM_POINTER_TYPE_KIND, LLVM_RETURN_STATUS_ACTION, LLVM_SCALABLE_VECTOR_TYPE_KIND,
    LLVM_STRUCT_TYPE_KIND, LLVM_VECTOR_TYPE_KIND, LLVMAIRGetIdentifiedStructTypes,
    LLVMCountParamTypes, LLVMCountStructElementTypes, LLVMGetElementType, LLVMGetFirstBasicBlock,
    LLVMGetFirstFunction, LLVMGetFirstGlobal, LLVMGetFirstInstruction, LLVMGetIntrinsicID,
    LLVMGetNextBasicBlock, LLVMGetNextFunction, LLVMGetNextGlobal, LLVMGetNextInstruction,
    LLVMGetParamTypes, LLVMGetReturnType, LLVMGetStructElementTypes, LLVMGetTypeKind,
    LLVMGetValueName2, LLVMGlobalGetValueType, LLVMIsDeclaration, LLVMIsLiteralStruct, LLVMIsOpaqueStruct,
    LLVMModuleRef, LLVMPrintTypeToString, LLVMSetModuleIdentifier, LLVMTypeOf, LLVMTypeRef,
    LLVMValueRef, LLVMVerifyModule, LlvmContext, LlvmModule, LlvmString, parse_bitcode,
    print_module_to_string, sha256_bytes, value_name,
};

const HEADER_SIZE: usize = 88;
const OFF_FILE_SIZE: usize = 16;
const OFF_LIST_OFFSET: usize = 24;
const OFF_PUBLIC_OFFSET: usize = 40;
const OFF_BITCODE_OFFSET: usize = 72;
const OFF_BITCODE_SIZE: usize = 80;

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|_| format!("can't read {path}"))
}

fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    if path == "-" {
        let mut out = io::stdout().lock();
        out.write_all(data)
            .and_then(|()| out.flush())
            .map_err(|_| "can't write to stdout".to_owned())?;
        return Ok(());
    }
    fs::write(path, data).map_err(|_| format!("can't write {path}"))
}

fn rd(b: &[u8], at: usize, n: usize) -> Result<u64, String> {
    if at > b.len() || n > b.len() - at || n > 8 {
        return Err("container: read past the end of the file".to_owned());
    }
    let mut buf = [0u8; 8];
    buf[..n].copy_from_slice(&b[at..at + n]);
    Ok(u64::from_le_bytes(buf))
}

fn wr(b: &mut [u8], at: usize, v: u64, n: usize) -> Result<(), String> {
    if at > b.len() || n > b.len() - at || n > 8 {
        return Err("container: write past the end of the file".to_owned());
    }
    let bytes = v.to_le_bytes();
    b[at..at + n].copy_from_slice(&bytes[..n]);
    Ok(())
}

fn is_metallib(b: &[u8]) -> bool {
    b.len() >= 4 && &b[..4] == b"MTLB"
}

fn bitcode_slice(b: &[u8]) -> Result<(usize, usize), String> {
    if b.len() < HEADER_SIZE {
        return Err("container: shorter than the 88-byte header".to_owned());
    }
    let off = rd(b, OFF_BITCODE_OFFSET, 8)?;
    let size = rd(b, OFF_BITCODE_SIZE, 8)?;
    let len = b.len() as u64;
    if off > len || size > len - off {
        return Err("container: the bitcode lies outside the file".to_owned());
    }
    Ok((off as usize, size as usize))
}

fn bitcode_of(path: &str) -> Result<Vec<u8>, String> {
    let b = read_file(path)?;
    if !is_metallib(&b) {
        return Ok(b);
    }
    let (off, size) = bitcode_slice(&b)?;
    Ok(b[off..off + size].to_vec())
}

fn load_module(ctx: &LlvmContext, bc: &[u8]) -> Result<LlvmModule, String> {
    let m = parse_bitcode(ctx, bc, "", false).map_err(|e| format!("llvm: {e}"))?;
    unsafe { LLVMSetModuleIdentifier(m.0, ptr::null(), 0) };
    Ok(m)
}

fn print_type_raw(t: LLVMTypeRef) -> String {
    let raw = unsafe { LLVMPrintTypeToString(t) };
    unsafe { LlvmString::from_raw(raw) }
        .map(|s| s.to_string_lossy())
        .unwrap_or_default()
}

fn type_text(t: LLVMTypeRef) -> String {
    let s = print_type_raw(t);
    let kind = unsafe { LLVMGetTypeKind(t) };
    if kind == LLVM_STRUCT_TYPE_KIND && unsafe { LLVMIsLiteralStruct(t) } == 0 {
        if let Some((head, _)) = s.split_once(" = type ") {
            return head.to_owned();
        }
    }
    s
}

fn format_global_name(v: LLVMValueRef) -> String {
    let mut len = 0usize;
    let ptr = unsafe { LLVMGetValueName2(v, &raw mut len) };
    if ptr.is_null() || len == 0 {
        return "@\"\"".to_owned();
    }
    let bytes = unsafe { slice::from_raw_parts(ptr.cast::<u8>(), len) };
    let plain = !bytes.is_empty()
        && !bytes[0].is_ascii_digit()
        && bytes
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'$' | b'.' | b'_' | b'-'));
    if plain {
        format!("@{}", String::from_utf8_lossy(bytes))
    } else {
        let mut out = String::from("@\"");
        for &b in bytes {
            if b.is_ascii_graphic() && b != b'"' && b != b'\\' {
                out.push(b as char);
            } else {
                use std::fmt::Write;
                let _ = write!(out, "\\{b:02X}");
            }
        }
        out.push('"');
        out
    }
}

fn has_pointer(t: LLVMTypeRef, seen: &mut HashSet<usize>) -> bool {
    let kind = unsafe { LLVMGetTypeKind(t) };
    if kind == LLVM_POINTER_TYPE_KIND {
        return true;
    }
    if !seen.insert(t as usize) {
        return false;
    }
    match kind {
        LLVM_STRUCT_TYPE_KIND => {
            let n = unsafe { LLVMCountStructElementTypes(t) } as usize;
            if n == 0 {
                return false;
            }
            let mut elems = vec![ptr::null_mut(); n];
            unsafe { LLVMGetStructElementTypes(t, elems.as_mut_ptr()) };
            elems.into_iter().any(|e| has_pointer(e, seen))
        }
        LLVM_FUNCTION_TYPE_KIND => {
            let ret = unsafe { LLVMGetReturnType(t) };
            if has_pointer(ret, seen) {
                return true;
            }
            let n = unsafe { LLVMCountParamTypes(t) } as usize;
            if n == 0 {
                return false;
            }
            let mut params = vec![ptr::null_mut(); n];
            unsafe { LLVMGetParamTypes(t, params.as_mut_ptr()) };
            params.into_iter().any(|p| has_pointer(p, seen))
        }
        LLVM_ARRAY_TYPE_KIND | LLVM_VECTOR_TYPE_KIND | LLVM_SCALABLE_VECTOR_TYPE_KIND => {
            let elem = unsafe { LLVMGetElementType(t) };
            has_pointer(elem, seen)
        }
        _ => false,
    }
}

fn type_has_pointer(t: LLVMTypeRef) -> bool {
    let mut seen = HashSet::new();
    has_pointer(t, &mut seen)
}

fn types_file(m: LLVMModuleRef) -> Result<String, String> {
    let mut out = String::new();

    let count = unsafe { LLVMAIRGetIdentifiedStructTypes(m, ptr::null_mut(), 0) };
    let mut structs = vec![ptr::null_mut(); count];
    if count > 0 {
        unsafe { LLVMAIRGetIdentifiedStructTypes(m, structs.as_mut_ptr(), count) };
    }
    for s in structs {
        if unsafe { LLVMIsOpaqueStruct(s) } != 0 || !type_has_pointer(s) {
            continue;
        }
        let full = print_type_raw(s);
        let (head, body) = full
            .split_once(" = type ")
            .ok_or_else(|| format!("types: unexpected struct print for {full}"))?;
        out.push_str(&format!("s {head} {body}\n"));
    }

    let mut g = unsafe { LLVMGetFirstGlobal(m) };
    while !g.is_null() {
        let vt = unsafe { LLVMGlobalGetValueType(g) };
        if type_has_pointer(vt) {
            out.push_str(&format!("g {} {}\n", format_global_name(g), type_text(vt)));
        }
        g = unsafe { LLVMGetNextGlobal(g) };
    }

    let mut f = unsafe { LLVMGetFirstFunction(m) };
    while !f.is_null() {
        let ft = unsafe { LLVMGlobalGetValueType(f) };
        if type_has_pointer(ft) {
            out.push_str(&format!("f {} {}\n", format_global_name(f), type_text(ft)));
        }
        f = unsafe { LLVMGetNextFunction(f) };
    }

    let mut f = unsafe { LLVMGetFirstFunction(m) };
    while !f.is_null() {
        if unsafe { LLVMIsDeclaration(f) } == 0 {
            let name = format_global_name(f);
            let mut inst_count = 0usize;
            let mut bb = unsafe { LLVMGetFirstBasicBlock(f) };
            while !bb.is_null() {
                let mut inst = unsafe { LLVMGetFirstInstruction(bb) };
                while !inst.is_null() {
                    inst_count += 1;
                    inst = unsafe { LLVMGetNextInstruction(inst) };
                }
                bb = unsafe { LLVMGetNextBasicBlock(bb) };
            }
            out.push_str(&format!("c {name} {inst_count}\n"));

            let mut k = 0usize;
            let mut bb = unsafe { LLVMGetFirstBasicBlock(f) };
            while !bb.is_null() {
                let mut inst = unsafe { LLVMGetFirstInstruction(bb) };
                while !inst.is_null() {
                    let ty = unsafe { LLVMTypeOf(inst) };
                    if type_has_pointer(ty) {
                        out.push_str(&format!("i {name} {k} {}\n", type_text(ty)));
                    }
                    k += 1;
                    inst = unsafe { LLVMGetNextInstruction(inst) };
                }
                bb = unsafe { LLVMGetNextBasicBlock(bb) };
            }
        }
        f = unsafe { LLVMGetNextFunction(f) };
    }

    Ok(out)
}

fn one_line(s: &str) -> String {
    let mut r = String::new();
    for ch in s.chars() {
        let space = ch == '\n' || ch == '\t' || ch == ' ';
        if space && (r.is_empty() || r.ends_with(' ')) {
            continue;
        }
        r.push(if space { ' ' } else { ch });
    }
    while r.ends_with(' ') {
        r.pop();
    }
    r
}

fn verify_text(m: LLVMModuleRef) -> String {
    let mut msg = ptr::null_mut();
    let failed = unsafe { LLVMVerifyModule(m, LLVM_RETURN_STATUS_ACTION, &raw mut msg) } != 0;
    let err = unsafe { LlvmString::from_raw(msg) }
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    if failed {
        return one_line(&err);
    }
    let mut f = unsafe { LLVMGetFirstFunction(m) };
    while !f.is_null() {
        let name = unsafe { value_name(f) };
        if name.starts_with("llvm.") && unsafe { LLVMGetIntrinsicID(f) } == 0 {
            return format!(
                "unknown intrinsic {} (LLVM 15 reads it as a plain function)",
                format_global_name(f)
            );
        }
        f = unsafe { LLVMGetNextFunction(f) };
    }
    String::new()
}

fn patch_functions(
    b: &mut [u8],
    hash: &[u8; CC_SHA256_DIGEST_LENGTH],
    bitcode_size: u64,
) -> Result<(), String> {
    let mut at = rd(b, OFF_LIST_OFFSET, 8)? as usize;
    let limit = rd(b, OFF_PUBLIC_OFFSET, 8)? as usize;
    if limit > b.len() || at + 8 > limit {
        return Err("container: bad function list".to_owned());
    }
    let count = rd(b, at, 4)? as u32;
    at += 8;
    for _ in 0..count {
        loop {
            if at + 4 > limit {
                return Err("container: a function's tags run past the function list".to_owned());
            }
            if &b[at..at + 4] == b"ENDT" {
                at += 4;
                break;
            }
            if at + 6 > limit {
                return Err("container: a tag runs past the function list".to_owned());
            }
            let size = rd(b, at + 4, 2)? as usize;
            if at + 6 + size > limit {
                return Err("container: a tag's payload runs past the function list".to_owned());
            }
            if &b[at..at + 4] == b"HASH" {
                if size != CC_SHA256_DIGEST_LENGTH {
                    return Err("container: HASH is not 32 bytes".to_owned());
                }
                b[at + 6..at + 6 + size].copy_from_slice(hash);
            } else if &b[at..at + 4] == b"MDSZ" {
                if size != 8 {
                    return Err("container: MDSZ is not 8 bytes".to_owned());
                }
                wr(b, at + 6, bitcode_size, 8)?;
            }
            at += 6 + size;
        }
    }
    Ok(())
}

fn pack(orig: &[u8], bc: &[u8]) -> Result<Vec<u8>, String> {
    if !is_metallib(orig) {
        return Err("pack: the first argument is not a metallib".to_owned());
    }
    let (off, size) = bitcode_slice(orig)?;
    let mut out = Vec::with_capacity(orig.len() - size + bc.len());
    out.extend_from_slice(&orig[..off]);
    out.extend_from_slice(bc);
    out.extend_from_slice(&orig[off + size..]);
    let hash = sha256_bytes(bc);
    patch_functions(&mut out, &hash, bc.len() as u64)?;
    wr(&mut out, OFF_BITCODE_SIZE, bc.len() as u64, 8)?;
    let total = out.len() as u64;
    wr(&mut out, OFF_FILE_SIZE, total, 8)?;
    Ok(out)
}

fn run(args: &[String]) -> Result<i32, String> {
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    match (cmd, args.len()) {
        ("extract", 4) => {
            write_file(&args[3], &bitcode_of(&args[2])?)?;
        }
        ("dis" | "types", 4) => {
            let bc = bitcode_of(&args[2])?;
            let ctx = LlvmContext::new();
            let m = load_module(&ctx, &bc)?;
            let text = if cmd == "types" {
                types_file(m.0)?
            } else {
                print_module_to_string(m.0)
            };
            write_file(&args[3], text.as_bytes())?;
        }
        ("verify", 3) => {
            let why = (|| -> Result<String, String> {
                let bc = bitcode_of(&args[2])?;
                let ctx = LlvmContext::new();
                let m = load_module(&ctx, &bc)?;
                Ok(verify_text(m.0))
            })()
            .unwrap_or_else(|e| e);
            if why.is_empty() {
                println!("ok");
                return Ok(0);
            }
            println!("fail {why}");
            return Ok(1);
        }
        ("pack", 5) => {
            let orig = read_file(&args[2])?;
            let bc = read_file(&args[3])?;
            let out = pack(&orig, &bc)?;
            write_file(&args[4], &out)?;
        }
        _ => {
            return Err(
                "usage: air15 extract <in.metallib> <out.bc> | dis|types <in> <out|-> | verify <in> | pack <orig.metallib> <new.bc> <out.metallib>".to_owned(),
            );
        }
    }
    Ok(0)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    match run(&args) {
        Ok(code) => process::exit(code),
        Err(why) => {
            eprintln!("air15: {why}");
            process::exit(1);
        }
    }
}
