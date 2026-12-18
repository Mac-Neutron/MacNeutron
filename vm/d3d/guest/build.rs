fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_proxies)");
    println!("cargo:rerun-if-env-changed=MN_D3D_GEN_DIR");
    if let Ok(dir) = std::env::var("MN_D3D_GEN_DIR") {
        if !dir.is_empty() {
            let proxies = std::path::PathBuf::from(dir).join("proxies.rs");
            if proxies.is_file() {
                let abs = std::fs::canonicalize(&proxies).unwrap_or(proxies);
                println!("cargo:rustc-cfg=has_proxies");
                println!("cargo:rustc-env=MN_D3D_PROXIES_RS={}", abs.display());
                println!("cargo:rerun-if-changed={}", abs.display());
            }
        }
    }
}
