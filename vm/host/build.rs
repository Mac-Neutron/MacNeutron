use std::env;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_libtpms)");
    println!("cargo:rerun-if-env-changed=BUILD_DIR");
    println!("cargo:rerun-if-env-changed=OPENSSL");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let build_root = env::var_os("BUILD_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("build"));

    let libtpms_dir = build_root.join("vm-work/libtpms");
    let libtpms_archive = libtpms_dir.join("libtpms.a");

    let ssl_dir = env::var_os("OPENSSL")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let homebrew = PathBuf::from("/opt/homebrew/opt/openssl@3");
            if homebrew.join("lib/libcrypto.a").exists() {
                homebrew
            } else {
                PathBuf::from("/usr/local/opt/openssl@3")
            }
        });
    let ssl_lib = ssl_dir.join("lib");
    let libcrypto_archive = ssl_lib.join("libcrypto.a");

    if libtpms_archive.exists() && libcrypto_archive.exists() {
        println!("cargo:rustc-cfg=has_libtpms");
        println!("cargo:rustc-link-search=native={}", libtpms_dir.display());
        println!("cargo:rustc-link-lib=static=tpms");
        println!("cargo:rustc-link-search=native={}", ssl_lib.display());
        println!("cargo:rustc-link-lib=static=crypto");
    }
}
