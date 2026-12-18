use std::{
    collections::BTreeMap,
    env,
    ffi::CStr,
    fs,
    io::{self, Write},
    process, ptr, slice,
};

use dxmt_tools::{
    LLVMGetFirstFunction, LLVMGetFirstUse, LLVMGetMDNodeNumOperands, LLVMGetMDNodeOperands,
    LLVMGetMDString, LLVMGetNamedMetadataNumOperands, LLVMGetNamedMetadataOperands,
    LLVMGetNextFunction, LLVMGetNextUse, LLVMGetUser, LLVMIsACallInst, LLVMValueRef, LlvmContext,
    parse_bitcode, print_module_to_string, read_u32_le, value_name,
};

const STAGES: [&str; 16] = [
    "ps",
    "vs",
    "gs",
    "hs",
    "ds",
    "cs",
    "lib",
    "raygen",
    "intersection",
    "anyhit",
    "closesthit",
    "miss",
    "callable",
    "ms",
    "as",
    "node",
];

fn probe(blob: &[u8], print_ir: bool) -> Result<String, String> {
    if blob.len() < 32 || &blob[..4] != b"DXBC" {
        return Err("not a DXBC container".to_owned());
    }
    // The part table ends where the file does, whatever count the header claims.
    let mut part = 0usize;
    let mut end = 0usize;
    let parts = u64::from(read_u32_le(blob, 28));
    let mut i = 0u64;
    while i < parts && 36 + 4 * i <= blob.len() as u64 {
        let at = read_u32_le(blob, (32 + 4 * i) as usize) as usize;
        if at + 8 <= blob.len() && &blob[at..at + 4] == b"DXIL" {
            part = at + 8;
            end = (blob.len() as u64).min(part as u64 + u64::from(read_u32_le(blob, at + 4)))
                as usize;
            break;
        }
        i += 1;
    }
    if part == 0 {
        return Err("no DXIL part (a DXBC shader)".to_owned());
    }
    // DxilProgramHeader: ProgramVersion, SizeInUint32, then DxilBitcodeHeader: "DXIL", DxilVersion, BitcodeOffset, BitcodeSize.
    if part + 24 > end || &blob[part + 8..part + 12] != b"DXIL" {
        return Err("bad DXIL program header".to_owned());
    }
    let program = read_u32_le(blob, part);
    let version = read_u32_le(blob, part + 12);
    let start = part as u64 + 8 + u64::from(read_u32_le(blob, part + 16));
    let size = u64::from(read_u32_le(blob, part + 20));
    if size < 4 || start + size > end as u64 {
        return Err("bitcode lies outside the DXIL part".to_owned());
    }

    let ctx = LlvmContext::new();
    let bitcode = &blob[start as usize..(start + size) as usize];
    let module = parse_bitcode(&ctx, bitcode, "dxil", true).map_err(|e| format!("llvm: {e}"))?;

    if print_ir {
        let ir = print_module_to_string(module.0);
        let mut out = io::stdout().lock();
        let _ = out.write_all(ir.as_bytes());
    }

    let mut entries = String::new();
    let entry_key: &CStr = c"dx.entryPoints";
    let n_entries = unsafe { LLVMGetNamedMetadataNumOperands(module.0, entry_key.as_ptr()) };
    if n_entries > 0 {
        let mut nodes: Vec<LLVMValueRef> = vec![ptr::null_mut(); n_entries as usize];
        unsafe { LLVMGetNamedMetadataOperands(module.0, entry_key.as_ptr(), nodes.as_mut_ptr()) };
        for node in nodes {
            let n_ops = unsafe { LLVMGetMDNodeNumOperands(node) };
            if n_ops > 1 {
                let mut ops: Vec<LLVMValueRef> = vec![ptr::null_mut(); n_ops as usize];
                unsafe { LLVMGetMDNodeOperands(node, ops.as_mut_ptr()) };
                let mut len = 0u32;
                let s_ptr = unsafe { LLVMGetMDString(ops[1], &raw mut len) };
                if !s_ptr.is_null() {
                    let s = unsafe { slice::from_raw_parts(s_ptr.cast::<u8>(), len as usize) };
                    if !entries.is_empty() {
                        entries.push(',');
                    }
                    entries.push_str(&String::from_utf8_lossy(s));
                }
            }
        }
    }

    let mut calls: BTreeMap<String, usize> = BTreeMap::new();
    let mut func = unsafe { LLVMGetFirstFunction(module.0) };
    while !func.is_null() {
        let name = unsafe { value_name(func) };
        if let Some(op_name) = name.strip_prefix("dx.op.") {
            let mut count = 0usize;
            let mut u = unsafe { LLVMGetFirstUse(func) };
            while !u.is_null() {
                let user = unsafe { LLVMGetUser(u) };
                if !unsafe { LLVMIsACallInst(user) }.is_null() {
                    count += 1;
                }
                u = unsafe { LLVMGetNextUse(u) };
            }
            if count > 0 {
                *calls.entry(op_name.to_owned()).or_insert(0) += count;
            }
        }
        func = unsafe { LLVMGetNextFunction(func) };
    }

    let mut top: Vec<(String, usize)> = calls.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1));
    top.truncate(10);
    let mut ops = String::new();
    for (name, count) in &top {
        if !ops.is_empty() {
            ops.push(',');
        }
        ops.push_str(&format!("{name}:{count}"));
    }

    let kind = (program >> 16) as usize;
    let stage = STAGES.get(kind).copied().unwrap_or("unknown");
    Ok(format!(
        "dxil={}.{} {}_{}_{} entry={} ops={}",
        version >> 8,
        version & 0xff,
        stage,
        (program >> 4) & 0xf,
        program & 0xf,
        entries,
        ops
    ))
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: dxil-probe [-S] <file.dxil>...");
        process::exit(1);
    }
    let mut print_ir = false;
    let mut first = 1usize;
    if args.get(1).is_some_and(|a| a == "-S") {
        print_ir = true;
        first = 2;
    }
    let mut failures = 0usize;
    for path in &args[first..] {
        match fs::read(path) {
            Err(_) => {
                println!("fail {path} can't read the file");
                failures += 1;
            }
            Ok(blob) => match probe(&blob, print_ir) {
                Ok(line) => println!("ok {path} {line}"),
                Err(reason) => {
                    println!("fail {path} {reason}");
                    failures += 1;
                }
            },
        }
    }
    if failures > 0 {
        process::exit(1);
    }
}
