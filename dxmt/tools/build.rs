use std::{env, fs, path::PathBuf};

/// Fallback LLVM 23 library list (matching `dxmt/src/airconv/meson.build` `llvm_deps`) used when
/// `DXMT_SRC` is not provided (e.g. `build_probe`, which only receives the LLVM prefix).
const FALLBACK_LLVM_LIBS: &[&str] = &[
    "LLVMAIRExtras",
    "LLVMPasses",
    "LLVMIRPrinter",
    "LLVMHipStdPar",
    "LLVMCoroutines",
    "LLVMipo",
    "LLVMInstrumentation",
    "LLVMVectorize",
    "LLVMSandboxIR",
    "LLVMLinker",
    "LLVMFrontendOpenMP",
    "LLVMFrontendDirective",
    "LLVMFrontendAtomic",
    "LLVMFrontendOffloading",
    "LLVMObjectYAML",
    "LLVMGlobalISel",
    "LLVMSelectionDAG",
    "LLVMCodeGen",
    "LLVMTarget",
    "LLVMScalarOpts",
    "LLVMInstCombine",
    "LLVMObjCARCOpts",
    "LLVMCodeGenTypes",
    "LLVMCGData",
    "LLVMBitWriter",
    "LLVMCFGuard",
    "LLVMAggressiveInstCombine",
    "LLVMTransformUtils",
    "LLVMAnalysis",
    "LLVMProfileData",
    "LLVMSymbolize",
    "LLVMDebugInfoBTF",
    "LLVMDebugInfoPDB",
    "LLVMDebugInfoMSF",
    "LLVMDebugInfoCodeView",
    "LLVMDebugInfoGSYM",
    "LLVMDebugInfoDWARF",
    "LLVMObject",
    "LLVMTextAPI",
    "LLVMMCParser",
    "LLVMIRReader",
    "LLVMAsmParser",
    "LLVMMC",
    "LLVMDebugInfoDWARFLowLevel",
    "LLVMBitReader",
    "LLVMFrontendHLSL",
    "LLVMAIRBitWriter",
    "LLVMCore",
    "LLVMRemarks",
    "LLVMBinaryFormat",
    "LLVMTargetParser",
    "LLVMBitstreamReader",
    "LLVMSupport",
    "LLVMDemangle",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for var in [
        "DXMT_LLVM",
        "AIRCONV_LLVM",
        "DXMT_SRC",
        "DXMT_AIRCONV_DIR",
        "CARGO_FEATURE_TRANSLATE",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let llvm = env::var("DXMT_LLVM")
        .or_else(|_| env::var("AIRCONV_LLVM"))
        .expect("DXMT_LLVM (or AIRCONV_LLVM) must point to the LLVM 23 prefix");
    let llvm_lib = PathBuf::from(&llvm).join("lib");
    println!("cargo:rustc-link-search=native={}", llvm_lib.display());

    let translate = env::var_os("CARGO_FEATURE_TRANSLATE").is_some();
    if translate {
        let airconv_dir =
            env::var("DXMT_AIRCONV_DIR").expect("DXMT_AIRCONV_DIR must point to libairconv.a");
        println!("cargo:rustc-link-search=native={airconv_dir}");
        println!("cargo:rustc-link-lib=static=airconv");
    }

    let llvm_libs = match env::var("DXMT_SRC") {
        Ok(src) if !src.is_empty() => read_meson_llvm_deps(&PathBuf::from(src)),
        _ => FALLBACK_LLVM_LIBS
            .iter()
            .filter(|lib| llvm_lib.join(format!("lib{lib}.a")).exists())
            .map(|s| (*s).to_owned())
            .collect(),
    };

    for lib in llvm_libs {
        println!("cargo:rustc-link-lib=static={lib}");
    }

    println!("cargo:rustc-link-lib=m");
    println!("cargo:rustc-link-lib=z");
    println!("cargo:rustc-link-lib=c++");

    if translate {
        println!("cargo:rustc-link-lib=xml2");
        println!("cargo:rustc-link-lib=objc");
        println!("cargo:rustc-link-lib=framework=Metal");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }
}

fn read_meson_llvm_deps(dxmt_src: &PathBuf) -> Vec<String> {
    let meson_path = dxmt_src.join("src/airconv/meson.build");
    println!("cargo:rerun-if-changed={}", meson_path.display());
    let meson = fs::read_to_string(&meson_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", meson_path.display()));
    let list = meson
        .split_once("llvm_deps = [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .expect("meson.build defines llvm_deps");
    let libs: Vec<String> = list
        .split(|c: char| c == '\'' || c == ',' || c.is_whitespace())
        .filter_map(|token| token.strip_prefix("-l"))
        .map(str::to_owned)
        .collect();
    assert!(!libs.is_empty(), "meson.build's llvm_deps names no library");
    libs
}
