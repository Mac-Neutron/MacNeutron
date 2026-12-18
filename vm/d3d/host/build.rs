fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_stubs)");
    println!("cargo:rerun-if-env-changed=MN_D3D_GEN_DIR");
    if let Ok(dir) = std::env::var("MN_D3D_GEN_DIR") {
        if !dir.is_empty() {
            let stubs = std::path::PathBuf::from(dir).join("stubs.rs");
            if stubs.is_file() {
                let abs = std::fs::canonicalize(&stubs).unwrap_or(stubs);
                println!("cargo:rustc-cfg=has_stubs");
                println!("cargo:rustc-env=MN_D3D_STUBS_RS={}", abs.display());
                println!("cargo:rerun-if-changed={}", abs.display());
            }
        }
    }
}
