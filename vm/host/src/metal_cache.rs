//! Ensures Metal's compiler cache (`com.apple.metalfe`) lives in a writable tree before Metal
//! initializes its cache path via `dispatch_once`. If the Darwin user cache directory is
//! unwritable (e.g. root-owned files, `UF_IMMUTABLE` flags, symlinks, or restrictive ACLs),
//! redirects Metal via `MTLSetShaderCachePath` to a writable fallback directory.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use objc2::rc::{autoreleasepool, Retained};
use objc2_foundation::{NSBundle, NSString};

const DEFAULT_BUNDLE_ID: &str = "io.github.mac-neutron.MacNeutron.vm";
const METAL_FRAMEWORK_PATH: &CStr = c"/System/Library/Frameworks/Metal.framework/Metal";
const MTL_SET_SHADER_CACHE_PATH: &CStr = c"MTLSetShaderCachePath";

fn trim_trailing_slashes(mut bytes: &[u8]) -> &[u8] {
    while bytes.len() > 1 && bytes[bytes.len() - 1] == b'/' {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn mkdir_p(path: &Path, mode: libc::mode_t) -> bool {
    let raw = path.as_os_str().as_bytes();
    if raw.is_empty() || raw.len() >= libc::PATH_MAX as usize {
        return false;
    }
    let trimmed = trim_trailing_slashes(raw);
    if trimmed.contains(&0) {
        return false;
    }

    let mut buf = Vec::with_capacity(trimmed.len() + 1);
    buf.extend_from_slice(trimmed);
    buf.push(0);

    for i in 1..trimmed.len() {
        if buf[i] == b'/' {
            buf[i] = 0;
            // SAFETY: `buf` is NUL-terminated at index `i` and valid for `i + 1` bytes.
            let rc = unsafe { libc::mkdir(buf.as_ptr().cast::<libc::c_char>(), mode) };
            if rc != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
                return false;
            }
            buf[i] = b'/';
        }
    }

    // SAFETY: `buf` is NUL-terminated at `trimmed.len()`.
    let rc = unsafe { libc::mkdir(buf.as_ptr().cast::<libc::c_char>(), mode) };
    if rc != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
        return false;
    }

    let trimmed_path = Path::new(OsStr::from_bytes(trimmed));
    std::fs::symlink_metadata(trimmed_path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

fn probe_dir(dir: &Path) -> bool {
    let dir_bytes = dir.as_os_str().as_bytes();
    // SAFETY: `getpid` and `arc4random` are thread-safe libc functions taking no pointers.
    let (pid, rand) = unsafe { (libc::getpid(), libc::arc4random()) };
    let suffix = format!("/.mn-write-probe-{pid}-{rand}");
    if dir_bytes.len() + suffix.len() >= libc::PATH_MAX as usize {
        return false;
    }

    let mut probe_bytes = Vec::with_capacity(dir_bytes.len() + suffix.len());
    probe_bytes.extend_from_slice(dir_bytes);
    probe_bytes.extend_from_slice(suffix.as_bytes());
    let Ok(c_probe) = CString::new(probe_bytes) else {
        return false;
    };

    // SAFETY: `c_probe` is a valid NUL-terminated path; `0o600` is a valid `c_uint` mode for `O_CREAT`.
    let fd = unsafe {
        libc::open(
            c_probe.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return false;
    }

    let byte: u8 = 0;
    // SAFETY: `fd` is an open writable file descriptor and `byte` is a 1-byte initialized buffer.
    let written = unsafe { libc::write(fd, (&byte as *const u8).cast::<libc::c_void>(), 1) };
    // SAFETY: `fd` is an open file descriptor owned by this function.
    unsafe { libc::close(fd) };
    // SAFETY: `c_probe` is a valid NUL-terminated path.
    let unlinked = unsafe { libc::unlink(c_probe.as_ptr()) };

    written == 1 && unlinked == 0
}

fn check_tree_entry(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return false;
    }
    if file_type.is_dir() {
        if !probe_dir(path) {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(path) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            if !check_tree_entry(&entry.path()) {
                return false;
            }
        }
        return true;
    }
    if file_type.is_file() {
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `c_path` is a valid NUL-terminated path; `O_RDWR` without `O_CREAT` takes no mode.
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return false;
        }
        // SAFETY: `fd` is an open file descriptor owned by this function.
        unsafe { libc::close(fd) };
        return true;
    }
    true
}

fn check_writable_tree(root: &Path) -> bool {
    if !mkdir_p(root, 0o700) {
        return false;
    }
    let trimmed = trim_trailing_slashes(root.as_os_str().as_bytes());
    check_tree_entry(Path::new(OsStr::from_bytes(trimmed)))
}

fn build_primary_path() -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `buf` is a writable buffer of `buf.len()` bytes for `confstr`.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
        )
    };
    if n <= 1 || n > buf.len() {
        return None;
    }

    let cstr = CStr::from_bytes_until_nul(&buf[..n]).ok()?;
    let cache_dir = trim_trailing_slashes(cstr.to_bytes());

    let bundle_id = NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BUNDLE_ID.to_string());

    let suffix = "/com.apple.metalfe";
    let total_len = cache_dir.len() + 1 + bundle_id.len() + suffix.len();
    if total_len >= libc::PATH_MAX as usize {
        return None;
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(cache_dir);
    out.push(b'/');
    out.extend_from_slice(bundle_id.as_bytes());
    out.extend_from_slice(suffix.as_bytes());
    if out.contains(&0) {
        return None;
    }

    Some(PathBuf::from(OsString::from_vec(out)))
}

fn build_fallback_path() -> Option<PathBuf> {
    if let Some(env_fb) = std::env::var_os("MN_METAL_CACHE_FALLBACK") {
        let bytes = env_fb.as_os_str().as_bytes();
        if bytes.first() == Some(&b'/') {
            if bytes.len() >= libc::PATH_MAX as usize || bytes.contains(&0) {
                return None;
            }
            return Some(PathBuf::from(env_fb));
        }
    }

    let home = std::env::var_os("HOME")?;
    let home_bytes = home.as_os_str().as_bytes();
    if home_bytes.is_empty() {
        return None;
    }

    let suffix = b"/Library/Caches/MacNeutron/vm/metal-compiler";
    let total_len = home_bytes.len() + suffix.len();
    if total_len >= libc::PATH_MAX as usize || home_bytes.contains(&0) {
        return None;
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(home_bytes);
    out.extend_from_slice(suffix);
    Some(PathBuf::from(OsString::from_vec(out)))
}

/// Ensures Metal's shader cache (`com.apple.metalfe`) resolves to a writable directory tree,
/// redirecting via `MTLSetShaderCachePath` to a fallback directory if needed.
pub fn prepare_metal_shader_cache() {
    autoreleasepool(|_| {
        let primary = build_primary_path();
        if let Some(ref primary_path) = primary {
            if check_writable_tree(primary_path) {
                return;
            }
        }

        let fallback = build_fallback_path();
        let fallback_ok = fallback
            .as_ref()
            .is_some_and(|fallback_path| check_writable_tree(fallback_path));
        if !fallback_ok {
            let primary_display = primary
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(unavailable)".to_string());
            let fallback_display = fallback
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(unavailable)".to_string());
            eprintln!(
                "macneutron-vm: metalfe cache {} and fallback {} both unwritable",
                primary_display, fallback_display
            );
            return;
        }

        let Some(ref fallback_path) = fallback else {
            return;
        };

        // SAFETY: `RTLD_DEFAULT` and `MTL_SET_SHADER_CACHE_PATH` are valid inputs to `dlsym`.
        let mut sym =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, MTL_SET_SHADER_CACHE_PATH.as_ptr()) };
        if sym.is_null() {
            // SAFETY: `METAL_FRAMEWORK_PATH` is a static NUL-terminated path and `RTLD_LAZY` is a valid flag.
            let metal = unsafe { libc::dlopen(METAL_FRAMEWORK_PATH.as_ptr(), libc::RTLD_LAZY) };
            if !metal.is_null() {
                // SAFETY: `metal` is a non-null `dlopen` handle and `MTL_SET_SHADER_CACHE_PATH` is valid.
                sym = unsafe { libc::dlsym(metal, MTL_SET_SHADER_CACHE_PATH.as_ptr()) };
            }
        }

        if !sym.is_null() {
            if let Some(fallback_str) = fallback_path.to_str() {
                // SAFETY: `sym` was resolved by name `"MTLSetShaderCachePath"`, whose Apple SPI
                // signature is `void (*)(NSString *)`.
                let set_cache_fn: unsafe extern "C" fn(*const NSString) =
                    unsafe { std::mem::transmute(sym) };
                let ns_fallback = NSString::from_str(fallback_str);
                // SAFETY: `ns_fallback` is a valid `NSString` instance alive across the call.
                unsafe { set_cache_fn(Retained::as_ptr(&ns_fallback)) };
                let primary_display = primary
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "(unavailable)".to_string());
                eprintln!(
                    "macneutron-vm: metalfe cache {} unwritable, redirected to {}",
                    primary_display, fallback_str
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File, Permissions};
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TempDir {
        path: PathBuf,
        restore_perms: Vec<(PathBuf, u32)>,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            // SAFETY: `getpid` and `arc4random` are thread-safe libc calls.
            let (pid, rand) = unsafe { (libc::getpid(), libc::arc4random()) };
            let path =
                std::env::temp_dir().join(format!("mn-metal-cache-test-{label}-{pid}-{rand}"));
            fs::create_dir_all(&path).unwrap();
            Self {
                path,
                restore_perms: Vec::new(),
            }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn restore_mode_on_drop(&mut self, path: PathBuf, mode: u32) {
            self.restore_perms.push((path, mode));
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            for (path, mode) in self.restore_perms.drain(..).rev() {
                let _ = fs::set_permissions(&path, Permissions::from_mode(mode));
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct EnvGuard {
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        fn new(keys: &[&'static str]) -> Self {
            let saved = keys.iter().map(|&k| (k, std::env::var_os(k))).collect();
            Self { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, prev) in &self.saved {
                match prev {
                    Some(val) => std::env::set_var(key, val),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn check_writable_tree_fresh_dir() {
        let tmp = TempDir::new("fresh");
        let target = tmp.path().join("nested/cache/com.apple.metalfe");
        assert!(!target.exists());

        assert!(check_writable_tree(&target));
        assert!(target.is_dir());

        // Probe file must be cleaned up.
        let entries: Vec<_> = fs::read_dir(&target).unwrap().collect();
        assert!(entries.is_empty());
    }

    #[test]
    fn check_writable_tree_existing_writable_files() {
        let tmp = TempDir::new("existing");
        let sub = tmp.path().join("sub/deeper");
        fs::create_dir_all(&sub).unwrap();

        let mut f1 = File::create(tmp.path().join("shader.bin")).unwrap();
        f1.write_all(b"abc").unwrap();
        let mut f2 = File::create(sub.join("pipeline.cache")).unwrap();
        f2.write_all(b"xyz").unwrap();

        assert!(check_writable_tree(tmp.path()));

        // Existing files must remain intact and no probe files left behind.
        assert_eq!(fs::read(tmp.path().join("shader.bin")).unwrap(), b"abc");
        assert_eq!(fs::read(sub.join("pipeline.cache")).unwrap(), b"xyz");
        for entry in fs::read_dir(tmp.path()).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(!name.to_string_lossy().starts_with(".mn-write-probe-"));
        }
    }

    #[test]
    fn check_writable_tree_rejects_read_only_dir() {
        // SAFETY: `geteuid` has no preconditions or pointer arguments.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let mut tmp = TempDir::new("ro-dir");
        let ro_dir = tmp.path().join("readonly");
        fs::create_dir_all(&ro_dir).unwrap();
        fs::set_permissions(&ro_dir, Permissions::from_mode(0o555)).unwrap();
        tmp.restore_mode_on_drop(ro_dir.clone(), 0o755);

        assert!(!check_writable_tree(tmp.path()));
    }

    #[test]
    fn check_writable_tree_rejects_unreadable_dir() {
        // SAFETY: `geteuid` has no preconditions or pointer arguments.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let mut tmp = TempDir::new("unreadable-dir");
        let write_only = tmp.path().join("writeonly");
        fs::create_dir_all(&write_only).unwrap();
        fs::set_permissions(&write_only, Permissions::from_mode(0o300)).unwrap();
        tmp.restore_mode_on_drop(write_only.clone(), 0o755);

        assert!(!check_writable_tree(tmp.path()));
    }

    #[test]
    fn check_writable_tree_rejects_read_only_file() {
        // SAFETY: `geteuid` has no preconditions or pointer arguments.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let mut tmp = TempDir::new("ro-file");
        let ro_file = tmp.path().join("immutable.dat");
        File::create(&ro_file).unwrap();
        fs::set_permissions(&ro_file, Permissions::from_mode(0o444)).unwrap();
        tmp.restore_mode_on_drop(ro_file.clone(), 0o644);

        assert!(!check_writable_tree(tmp.path()));
    }

    #[test]
    fn check_writable_tree_rejects_symlinks_and_files_as_root() {
        let tmp = TempDir::new("symlink");
        let real_dir = tmp.path().join("real_dir");
        let real_file = tmp.path().join("real_file");
        fs::create_dir_all(&real_dir).unwrap();
        File::create(&real_file).unwrap();

        // Symlinked file inside tree
        let tree_with_file_link = tmp.path().join("tree_file_link");
        fs::create_dir_all(&tree_with_file_link).unwrap();
        symlink(&real_file, tree_with_file_link.join("link")).unwrap();
        assert!(!check_writable_tree(&tree_with_file_link));

        // Symlinked dir inside tree
        let tree_with_dir_link = tmp.path().join("tree_dir_link");
        fs::create_dir_all(&tree_with_dir_link).unwrap();
        symlink(&real_dir, tree_with_dir_link.join("dir_link")).unwrap();
        assert!(!check_writable_tree(&tree_with_dir_link));

        // Broken symlink inside tree
        let tree_with_broken_link = tmp.path().join("tree_broken_link");
        fs::create_dir_all(&tree_with_broken_link).unwrap();
        symlink(
            tmp.path().join("does-not-exist"),
            tree_with_broken_link.join("broken"),
        )
        .unwrap();
        assert!(!check_writable_tree(&tree_with_broken_link));

        // Root itself is a symlink (with and without trailing slash)
        let root_link = tmp.path().join("root_link");
        symlink(&real_dir, &root_link).unwrap();
        assert!(!check_writable_tree(&root_link));
        let root_link_slash = PathBuf::from(format!("{}/", root_link.display()));
        assert!(!check_writable_tree(&root_link_slash));

        // Root itself is a regular file
        assert!(!check_writable_tree(&real_file));
    }

    #[test]
    fn build_fallback_path_uses_env_override_when_absolute() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&["MN_METAL_CACHE_FALLBACK", "HOME"]);

        std::env::set_var("MN_METAL_CACHE_FALLBACK", "/tmp/custom-metal-cache");
        std::env::set_var("HOME", "/Users/ignored");
        assert_eq!(
            build_fallback_path(),
            Some(PathBuf::from("/tmp/custom-metal-cache"))
        );
    }

    #[test]
    fn build_fallback_path_falls_back_to_home() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&["MN_METAL_CACHE_FALLBACK", "HOME"]);

        std::env::remove_var("MN_METAL_CACHE_FALLBACK");
        std::env::set_var("HOME", "/Users/tester");
        assert_eq!(
            build_fallback_path(),
            Some(PathBuf::from(
                "/Users/tester/Library/Caches/MacNeutron/vm/metal-compiler"
            ))
        );

        // Non-absolute or empty MN_METAL_CACHE_FALLBACK is ignored in favor of HOME.
        std::env::set_var("MN_METAL_CACHE_FALLBACK", "relative/cache");
        assert_eq!(
            build_fallback_path(),
            Some(PathBuf::from(
                "/Users/tester/Library/Caches/MacNeutron/vm/metal-compiler"
            ))
        );

        std::env::set_var("MN_METAL_CACHE_FALLBACK", "");
        assert_eq!(
            build_fallback_path(),
            Some(PathBuf::from(
                "/Users/tester/Library/Caches/MacNeutron/vm/metal-compiler"
            ))
        );
    }

    #[test]
    fn build_fallback_path_returns_none_when_unavailable_or_too_long() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&["MN_METAL_CACHE_FALLBACK", "HOME"]);

        std::env::remove_var("MN_METAL_CACHE_FALLBACK");
        std::env::remove_var("HOME");
        assert_eq!(build_fallback_path(), None);

        std::env::set_var("HOME", "");
        assert_eq!(build_fallback_path(), None);

        let too_long = format!("/{}", "a".repeat(libc::PATH_MAX as usize));
        std::env::set_var("MN_METAL_CACHE_FALLBACK", &too_long);
        std::env::set_var("HOME", "/Users/tester");
        assert_eq!(build_fallback_path(), None);
    }

    #[test]
    fn build_primary_path_returns_metalfe_under_darwin_user_cache_dir() {
        let primary = build_primary_path();
        assert!(primary.is_some());
        let path = primary.unwrap();
        assert!(path.is_absolute());
        assert!(path.ends_with("com.apple.metalfe"));
    }
}
