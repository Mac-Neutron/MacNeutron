//! The guest's TPM 2.0 (`macneutron-vm --tpm <dir>`): `libkrun`'s `TpmDevice`, a TIS interface
//! that Linux's built-in `tpm_tis` binds to, run by `libtpms` (`vm/libtpms`) with its
//! `default-v1` profile.
//!
//! Its state is kept the way Parallels Desktop keeps its virtual TPM's: files in its folder,
//! encrypted (AES-256-GCM, each file's name as AAD) under a 32-byte key that lives in the
//! macOS login keychain, never in the folder. The keychain item's account is the folder's
//! random UUID (`<dir>/id`), so the key follows the TPM and a copy on the same Mac keeps
//! working. A folder whose key isn't in this Mac's keychain, or whose files don't decrypt,
//! moves to `<dir>/backup-<id>/` and the TPM starts afresh with a new identity. Anything else
//! (a locked/refusing keychain, or a file that can't be read right now) fails `start` without
//! losing state.

use core::ffi::c_void;

/// Mirrors `struct krun_tpm_backend` from `libkrun_tpm.h`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunTpmBackend {
    pub userdata: *mut c_void,
    pub execute: Option<
        unsafe extern "C" fn(
            userdata: *mut c_void,
            locality: u8,
            cmd: *const u8,
            len: usize,
            resp: *mut u8,
            cap: usize,
        ) -> i32,
    >,
}

#[cfg(has_libtpms)]
mod imp {
    use super::KrunTpmBackend;
    use core::ffi::{c_char, c_int, c_void};
    use std::ffi::{CStr, CString};
    use std::fs::{self, DirBuilder};
    use std::io::{ErrorKind, Read};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::Path;
    use std::ptr;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    const DEFAULT_SERVICE: &str = "MacNeutron vTPM";
    const TPM_COMMAND_MAX: usize = 4096;
    const GCM_IV_LEN: usize = 12;
    const GCM_TAG_LEN: usize = 16;
    const SEAL_OVERHEAD: usize = GCM_IV_LEN + GCM_TAG_LEN;

    // ---- libtpms FFI (tpm_library.h, tpm_types.h, tpm_error.h) ----

    type TpmResult = u32;
    type TpmBool = u8;
    type TpmModifierIndicator = u32;

    const TPM_SUCCESS: TpmResult = 0;
    const TPM_FAIL: TpmResult = 9;
    const TPM_RETRY: TpmResult = 0x800;
    const TPMLIB_TPM_VERSION_2: c_int = 1;

    #[repr(C)]
    struct LibtpmsCallbacks {
        size_of_struct: c_int,
        tpm_nvram_init: Option<unsafe extern "C" fn() -> TpmResult>,
        tpm_nvram_loaddata: Option<
            unsafe extern "C" fn(
                data: *mut *mut u8,
                length: *mut u32,
                tpm_number: u32,
                name: *const c_char,
            ) -> TpmResult,
        >,
        tpm_nvram_storedata: Option<
            unsafe extern "C" fn(
                data: *const u8,
                length: u32,
                tpm_number: u32,
                name: *const c_char,
            ) -> TpmResult,
        >,
        tpm_nvram_deletename: Option<
            unsafe extern "C" fn(
                tpm_number: u32,
                name: *const c_char,
                must_exist: TpmBool,
            ) -> TpmResult,
        >,
        tpm_io_init: Option<unsafe extern "C" fn() -> TpmResult>,
        tpm_io_getlocality: Option<
            unsafe extern "C" fn(
                locality_modifier: *mut TpmModifierIndicator,
                tpm_number: u32,
            ) -> TpmResult,
        >,
        tpm_io_getphysicalpresence: Option<
            unsafe extern "C" fn(physical_presence: *mut TpmBool, tpm_number: u32) -> TpmResult,
        >,
    }

    extern "C" {
        fn TPMLIB_ChooseTPMVersion(ver: c_int) -> TpmResult;
        fn TPMLIB_RegisterCallbacks(cb: *const LibtpmsCallbacks) -> TpmResult;
        fn TPMLIB_SetProfile(profile: *const c_char) -> TpmResult;
        fn TPMLIB_MainInit() -> TpmResult;
        fn TPMLIB_Terminate();
        fn TPMLIB_Process(
            respbuffer: *mut *mut u8,
            resp_size: *mut u32,
            respbufsize: *mut u32,
            command: *mut u8,
            command_size: u32,
        ) -> TpmResult;
        #[cfg(test)]
        fn TPMLIB_GetState(st: c_int, buffer: *mut *mut u8, buflen: *mut u32) -> TpmResult;
    }

    // ---- OpenSSL libcrypto FFI (openssl/evp.h) ----

    #[repr(C)]
    struct EvpCipherCtx {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct EvpCipher {
        _private: [u8; 0],
    }

    const EVP_CTRL_GCM_GET_TAG: c_int = 0x10;
    const EVP_CTRL_GCM_SET_TAG: c_int = 0x11;

    extern "C" {
        fn EVP_CIPHER_CTX_new() -> *mut EvpCipherCtx;
        fn EVP_CIPHER_CTX_free(c: *mut EvpCipherCtx);
        fn EVP_aes_256_gcm() -> *const EvpCipher;
        fn EVP_CipherInit_ex(
            ctx: *mut EvpCipherCtx,
            cipher: *const EvpCipher,
            engine: *mut c_void,
            key: *const u8,
            iv: *const u8,
            enc: c_int,
        ) -> c_int;
        fn EVP_CipherUpdate(
            ctx: *mut EvpCipherCtx,
            out: *mut u8,
            outl: *mut c_int,
            in_: *const u8,
            inl: c_int,
        ) -> c_int;
        fn EVP_CipherFinal_ex(ctx: *mut EvpCipherCtx, outm: *mut u8, outl: *mut c_int) -> c_int;
        fn EVP_CIPHER_CTX_ctrl(
            ctx: *mut EvpCipherCtx,
            type_: c_int,
            arg: c_int,
            ptr: *mut c_void,
        ) -> c_int;
    }

    // ---- Apple Security / CoreFoundation FFI ----

    type OSStatus = i32;
    type CFAllocatorRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFMutableDictionaryRef = *mut c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFIndex = isize;
    type CFStringEncoding = u32;

    #[repr(C)]
    struct CFRange {
        location: CFIndex,
        length: CFIndex,
    }

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFBooleanTrue: CFTypeRef;

        fn CFDictionaryCreateMutable(
            allocator: CFAllocatorRef,
            capacity: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFMutableDictionaryRef;
        fn CFDictionarySetValue(
            the_dict: CFMutableDictionaryRef,
            key: *const c_void,
            value: *const c_void,
        );
        fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            c_str: *const c_char,
            encoding: CFStringEncoding,
        ) -> CFStringRef;
        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFDataGetBytes(the_data: CFDataRef, range: CFRange, buffer: *mut u8);
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecReturnData: CFTypeRef;
        static kSecValueData: CFTypeRef;
        static kSecAttrLabel: CFTypeRef;

        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        #[cfg(test)]
        fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
    }

    // ---- POSIX / Darwin FFI ----

    const F_BARRIERFSYNC: c_int = 85;
    const POSIX_SPAWN_CLOEXEC_DEFAULT: libc::c_short = 0x4000;

    extern "C" {
        static environ: *const *mut c_char;
        fn uuid_generate_random(out: *mut [u8; 16]);
        fn uuid_unparse_lower(uu: *const [u8; 16], out: *mut c_char);
        fn arc4random_buf(buf: *mut c_void, nbytes: usize);
        fn posix_spawn(
            pid: *mut libc::pid_t,
            path: *const c_char,
            file_actions: *const libc::posix_spawn_file_actions_t,
            attrp: *const libc::posix_spawnattr_t,
            argv: *const *mut c_char,
            envp: *const *mut c_char,
        ) -> c_int;
        fn posix_spawn_file_actions_init(
            file_actions: *mut libc::posix_spawn_file_actions_t,
        ) -> c_int;
        fn posix_spawn_file_actions_destroy(
            file_actions: *mut libc::posix_spawn_file_actions_t,
        ) -> c_int;
        fn posix_spawn_file_actions_adddup2(
            file_actions: *mut libc::posix_spawn_file_actions_t,
            filedes: c_int,
            newfiledes: c_int,
        ) -> c_int;
        fn posix_spawnattr_init(attr: *mut libc::posix_spawnattr_t) -> c_int;
        fn posix_spawnattr_destroy(attr: *mut libc::posix_spawnattr_t) -> c_int;
        fn posix_spawnattr_setflags(
            attr: *mut libc::posix_spawnattr_t,
            flags: libc::c_short,
        ) -> c_int;
    }

    // ---- Keychain abstraction (swapped only under #[cfg(test)]) ----

    trait KeychainOps: Send + Sync {
        fn copy_matching(&self, query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn add_item(&self, attrs: CFDictionaryRef) -> OSStatus;
    }

    struct SystemKeychain;

    impl KeychainOps for SystemKeychain {
        fn copy_matching(&self, query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus {
            // SAFETY: `query` and `result` are valid pointers per caller contract.
            unsafe { SecItemCopyMatching(query, result) }
        }

        fn add_item(&self, attrs: CFDictionaryRef) -> OSStatus {
            // SAFETY: `attrs` is a valid CFDictionaryRef per caller contract.
            unsafe { SecItemAdd(attrs, ptr::null_mut()) }
        }
    }

    static SYSTEM_KEYCHAIN: SystemKeychain = SystemKeychain;

    // ---- Global state & lock hierarchy ----
    //
    // Lock order: `TPM_OP` -> `STATE`.
    // `TPM_OP` serializes `start`, `stop`, and `execute` (one TPM operation at a time, and keeps
    // `STATE` unlocked while `libtpms` invokes `nv_*` / `io_*` callbacks on the same thread).

    struct ExecBuf {
        resp_buf: *mut u8,
        resp_cap: u32,
    }

    // SAFETY: `resp_buf` is owned exclusively by `TPM_OP`'s mutex and only passed to `TPMLIB_Process`
    // while `TPM_OP` is held.
    unsafe impl Send for ExecBuf {}

    static TPM_OP: Mutex<ExecBuf> = Mutex::new(ExecBuf {
        resp_buf: ptr::null_mut(),
        resp_cap: 0,
    });

    struct TpmState {
        service: &'static str,
        dir: String,
        id: String,
        key: [u8; 32],
        locality: u8,
        lock_fd: c_int,
        told: u32,
        keychain: &'static dyn KeychainOps,
    }

    static STATE: Mutex<TpmState> = Mutex::new(TpmState {
        service: DEFAULT_SERVICE,
        dir: String::new(),
        id: String::new(),
        key: [0u8; 32],
        locality: 0,
        lock_fd: -1,
        told: 0,
        keychain: &SYSTEM_KEYCHAIN,
    });

    fn lock_op() -> std::sync::MutexGuard<'static, ExecBuf> {
        TPM_OP.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_state() -> std::sync::MutexGuard<'static, TpmState> {
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn errno_now() -> c_int {
        // SAFETY: `__error()` returns a valid thread-local pointer to `errno` on Darwin.
        unsafe { *libc::__error() }
    }

    fn generate_uuid() -> String {
        let mut uuid = [0u8; 16];
        let mut buf = [0u8; 37];
        // SAFETY: `uuid` is 16 bytes and `buf` is 37 bytes as required by `uuid_generate_random`
        // and `uuid_unparse_lower`.
        unsafe {
            uuid_generate_random(&mut uuid);
            uuid_unparse_lower(&uuid, buf.as_mut_ptr().cast());
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(36);
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    fn fill_random(buf: &mut [u8]) {
        // SAFETY: `buf` points to `buf.len()` writable bytes.
        unsafe { arc4random_buf(buf.as_mut_ptr().cast(), buf.len()) };
    }

    struct CfOwned(CFTypeRef);

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a retained CF object owned by this guard.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_string(s: &str) -> Option<CfOwned> {
        let cs = CString::new(s).ok()?;
        // SAFETY: `cs` is NUL-terminated UTF-8.
        let r = unsafe {
            CFStringCreateWithCString(ptr::null(), cs.as_ptr(), K_CF_STRING_ENCODING_UTF8)
        };
        if r.is_null() {
            None
        } else {
            Some(CfOwned(r))
        }
    }

    /// Builds a generic-password query/attribute dictionary for `(service, id)`.
    fn item_dict(service: &str, id: &str) -> Option<CFMutableDictionaryRef> {
        // SAFETY: `kCFTypeDictionaryKeyCallBacks` and `kCFTypeDictionaryValueCallBacks` are valid
        // CoreFoundation callback structs.
        let q = unsafe {
            CFDictionaryCreateMutable(
                ptr::null(),
                0,
                ptr::addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
                ptr::addr_of!(kCFTypeDictionaryValueCallBacks).cast(),
            )
        };
        if q.is_null() {
            return None;
        }
        let Some(svc) = cf_string(service) else {
            // SAFETY: `q` was just created and is non-null.
            unsafe { CFRelease(q.cast()) };
            return None;
        };
        let Some(acct) = cf_string(id) else {
            // SAFETY: `q` was just created and is non-null.
            unsafe { CFRelease(q.cast()) };
            return None;
        };
        // SAFETY: `q`, `kSecClass*`, `kSecAttr*`, `svc`, and `acct` are valid CF objects.
        unsafe {
            CFDictionarySetValue(q, kSecClass, kSecClassGenericPassword);
            CFDictionarySetValue(q, kSecAttrService, svc.0);
            CFDictionarySetValue(q, kSecAttrAccount, acct.0);
        }
        Some(q)
    }

    fn say_why(wait: &(Mutex<bool>, Condvar)) {
        let (m, cvar) = wait;
        let guard = m.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cvar
            .wait_timeout_while(guard, Duration::from_millis(500), |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        let waiting = !*guard;
        drop(guard);

        if !waiting {
            return;
        }
        let Some(toast_os) = std::env::var_os("MN_TOAST") else {
            return;
        };
        if toast_os.is_empty() {
            return;
        }
        let Ok(toast_c) = CString::new(toast_os.as_bytes()) else {
            return;
        };

        let mut pipes: [c_int; 2] = [-1, -1];
        // SAFETY: `pipes` points to 2 `c_int` slots.
        if unsafe { libc::pipe(pipes.as_mut_ptr()) } != 0 {
            return;
        }
        // SAFETY: Setting `FD_CLOEXEC` on valid pipe descriptors prevents inheritance by unrelated threads.
        unsafe {
            libc::fcntl(pipes[0], libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(pipes[1], libc::F_SETFD, libc::FD_CLOEXEC);
        }

        let arg1 = c"toast";
        let arg2 = c"Why macOS asks for your password";
        let arg3 = c"MacNeutron keeps this game's virtual TPM, the security chip Windows and anti-cheat look for, locked with a key in your login keychain. Enter your password and choose Always Allow: it won't ask again.";
        let mut argv: [*mut c_char; 5] = [
            toast_c.as_ptr().cast_mut(),
            arg1.as_ptr().cast_mut(),
            arg2.as_ptr().cast_mut(),
            arg3.as_ptr().cast_mut(),
            ptr::null_mut(),
        ];

        let mut fa: libc::posix_spawn_file_actions_t = ptr::null_mut();
        let mut at: libc::posix_spawnattr_t = ptr::null_mut();
        let mut pid: libc::pid_t = -1;
        // SAFETY: `fa` and `at` are initialized, configured to dup2 `pipes[0]` to stdin and close
        // all other descriptors by default, and destroyed right after `posix_spawn`.
        let spawned = unsafe {
            posix_spawn_file_actions_init(&mut fa);
            posix_spawn_file_actions_adddup2(&mut fa, pipes[0], 0);
            posix_spawnattr_init(&mut at);
            posix_spawnattr_setflags(&mut at, POSIX_SPAWN_CLOEXEC_DEFAULT);
            let rc = posix_spawn(
                &mut pid,
                toast_c.as_ptr(),
                &fa,
                &at,
                argv.as_mut_ptr(),
                environ,
            );
            posix_spawn_file_actions_destroy(&mut fa);
            posix_spawnattr_destroy(&mut at);
            libc::close(pipes[0]);
            rc == 0
        };

        let guard = m.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = cvar
            .wait_while(guard, |done| !*done)
            .unwrap_or_else(|e| e.into_inner());

        // SAFETY: `pipes[1]` is an open pipe write end owned exclusively by this function.
        unsafe { libc::close(pipes[1]) };
        if spawned {
            loop {
                // SAFETY: `pid` was returned by a successful `posix_spawn`.
                if unsafe { libc::waitpid(pid, ptr::null_mut(), 0) } >= 0
                    || errno_now() != libc::EINTR
                {
                    break;
                }
            }
        }
    }

    fn copy_saying_why(
        ops: &dyn KeychainOps,
        query: CFDictionaryRef,
        value: *mut CFTypeRef,
    ) -> OSStatus {
        let wait = Arc::new((Mutex::new(false), Condvar::new()));
        let wait_bg = Arc::clone(&wait);
        let handle = std::thread::Builder::new()
            .spawn(move || say_why(&wait_bg))
            .ok();

        let rc = ops.copy_matching(query, value);

        let (m, cvar) = &*wait;
        let mut done = m.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        cvar.notify_all();
        drop(done);

        if let Some(h) = handle {
            let _ = h.join();
        }
        rc
    }

    /// Reads the 32-byte key from the keychain into `state.key`.
    /// Returns `Ok(true)` if found, `Ok(false)` if not found, `Err(())` if refused or malformed.
    fn key_get(state: &mut TpmState) -> Result<bool, ()> {
        let Some(q) = item_dict(state.service, &state.id) else {
            return Err(());
        };
        let _q_guard = CfOwned(q.cast());
        // SAFETY: `q`, `kSecReturnData`, and `kCFBooleanTrue` are valid CF objects.
        unsafe { CFDictionarySetValue(q, kSecReturnData, kCFBooleanTrue) };

        let mut v: CFTypeRef = ptr::null();
        let rc = copy_saying_why(state.keychain, q.cast(), &mut v);
        let _v_guard = CfOwned(v);

        if rc == ERR_SEC_ITEM_NOT_FOUND {
            return Ok(false);
        }
        if rc != ERR_SEC_SUCCESS {
            eprintln!("mn-tpm: the keychain refused the TPM's key ({})", rc);
            return Err(());
        }
        if v.is_null() {
            eprintln!("mn-tpm: the keychain refused the TPM's key (null)");
            return Err(());
        }
        // SAFETY: `SecItemCopyMatching` succeeded with `kSecReturnData = kCFBooleanTrue`, so `v` is a `CFDataRef`.
        let got = unsafe { CFDataGetLength(v) };
        if got == state.key.len() as CFIndex {
            // SAFETY: `got == 32 == state.key.len()`, so copying 32 bytes into `state.key` is in bounds.
            unsafe {
                CFDataGetBytes(
                    v,
                    CFRange {
                        location: 0,
                        length: state.key.len() as CFIndex,
                    },
                    state.key.as_mut_ptr(),
                );
            }
            Ok(true)
        } else {
            eprintln!(
                "mn-tpm: this TPM's key in the keychain is {} bytes, not 32",
                got
            );
            Err(())
        }
    }

    fn key_add(state: &TpmState) -> bool {
        let Some(q) = item_dict(state.service, &state.id) else {
            return false;
        };
        let _q_guard = CfOwned(q.cast());

        // SAFETY: `state.key` is 32 readable bytes.
        let d =
            unsafe { CFDataCreate(ptr::null(), state.key.as_ptr(), state.key.len() as CFIndex) };
        if d.is_null() {
            return false;
        }
        let _d_guard = CfOwned(d);

        let Some(label) = cf_string("MacNeutron virtual TPM") else {
            return false;
        };
        // SAFETY: `q`, `kSecValueData`, `d`, `kSecAttrLabel`, and `label` are valid CF objects.
        unsafe {
            CFDictionarySetValue(q, kSecValueData, d);
            CFDictionarySetValue(q, kSecAttrLabel, label.0);
        }

        let rc = state.keychain.add_item(q.cast());
        if rc != ERR_SEC_SUCCESS {
            eprintln!("mn-tpm: the keychain refused a new key ({})", rc);
            return false;
        }
        true
    }

    fn write_all_fd(fd: c_int, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            // SAFETY: `fd` is an open writable descriptor and `data` is a valid slice.
            let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
            if n > 0 {
                data = &data[n as usize..];
            } else if n < 0 && errno_now() == libc::EINTR {
                continue;
            } else {
                return false;
            }
        }
        true
    }

    /// Writes `<dir>/<name>` atomically via `<dir>/<name>.tmp` + `F_BARRIERFSYNC` + `rename`.
    fn write_file(dir: &str, name: &str, data: &[u8]) -> bool {
        let target = Path::new(dir).join(name);
        let tmp = Path::new(dir).join(format!("{}.tmp", name));
        let Ok(target_c) = CString::new(target.as_os_str().as_bytes()) else {
            return false;
        };
        let Ok(tmp_c) = CString::new(tmp.as_os_str().as_bytes()) else {
            return false;
        };

        // SAFETY: `tmp_c` is a valid NUL-terminated path.
        let fd = unsafe {
            libc::open(
                tmp_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o600 as c_int,
            )
        };
        if fd < 0 {
            return false;
        }
        // SAFETY: `fd` is a valid open descriptor; `F_BARRIERFSYNC` orders data before the rename on macOS.
        let ok = write_all_fd(fd, data)
            && unsafe { libc::fcntl(fd, F_BARRIERFSYNC) == 0 || libc::fsync(fd) == 0 };
        // SAFETY: `fd` is an open descriptor owned by this function.
        unsafe { libc::close(fd) };

        if ok {
            // SAFETY: `tmp_c` and `target_c` are valid NUL-terminated paths.
            if unsafe { libc::rename(tmp_c.as_ptr(), target_c.as_ptr()) } == 0 {
                return true;
            }
        }
        // SAFETY: Clean up temporary file on failure.
        unsafe { libc::unlink(tmp_c.as_ptr()) };
        false
    }

    /// Generates a new TPM identity (UUID + 32-byte key in keychain + `<dir>/id`).
    fn fresh(state: &mut TpmState) -> i32 {
        state.id = generate_uuid();
        fill_random(&mut state.key);
        if !key_add(state) {
            return -1;
        }
        if write_file(&state.dir, "id", state.id.as_bytes()) {
            0
        } else {
            -1
        }
    }

    /// Moves all non-dot, non-`backup-*` files into `<dir>/backup-<id>/` (`-2`..`-99` if taken).
    fn backup(state: &mut TpmState) -> i32 {
        if state.id.is_empty() {
            state.id = generate_uuid();
        }
        let dir = Path::new(&state.dir);
        let mut to = dir.join(format!("backup-{}", state.id));
        let mut i = 2i32;
        loop {
            match DirBuilder::new().mode(0o700).create(&to) {
                Ok(()) => break,
                Err(e) if e.kind() == ErrorKind::AlreadyExists && i <= 99 => {
                    to = dir.join(format!("backup-{}-{}", state.id, i));
                    i += 1;
                }
                Err(_) => return -1,
            }
        }

        let Ok(entries) = fs::read_dir(dir) else {
            return -1;
        };
        let mut rc = 0i32;
        for entry in entries {
            let Ok(entry) = entry else {
                rc = -1;
                continue;
            };
            let fname = entry.file_name();
            let bytes = fname.as_bytes();
            if bytes.starts_with(b".") || bytes.starts_with(b"backup-") {
                continue;
            }
            if fs::rename(entry.path(), to.join(&fname)).is_err() {
                rc = -1;
            }
        }
        eprintln!(
            "mn-tpm: a new TPM; the old one's files are in {}",
            to.display()
        );
        rc
    }

    /// AES-256-GCM with the file's name as AAD.
    fn gcm(
        encrypt: bool,
        key: &[u8; 32],
        name: &str,
        input: &[u8],
        out: &mut [u8],
        iv: &[u8; GCM_IV_LEN],
        tag: &mut [u8; GCM_TAG_LEN],
    ) -> bool {
        if out.len() != input.len() {
            return false;
        }
        let Ok(name_len) = c_int::try_from(name.len()) else {
            return false;
        };
        let Ok(in_len) = c_int::try_from(input.len()) else {
            return false;
        };
        let enc_flag: c_int = if encrypt { 1 } else { 0 };

        // SAFETY: `EVP_CIPHER_CTX_new` returns an owned context freed by `EVP_CIPHER_CTX_free` below.
        let ctx = unsafe { EVP_CIPHER_CTX_new() };
        if ctx.is_null() {
            return false;
        }

        let mut len: c_int = 0;
        // SAFETY: `key` is 32 bytes, `iv` is 12 bytes, `name` is valid for `name_len` bytes,
        // `input` and `out` have equal length `in_len`, and `tag` is 16 bytes.
        let mut ok = unsafe {
            EVP_CipherInit_ex(
                ctx,
                EVP_aes_256_gcm(),
                ptr::null_mut(),
                key.as_ptr(),
                iv.as_ptr(),
                enc_flag,
            ) == 1
                && EVP_CipherUpdate(ctx, ptr::null_mut(), &mut len, name.as_ptr(), name_len) == 1
                && (encrypt
                    || EVP_CIPHER_CTX_ctrl(
                        ctx,
                        EVP_CTRL_GCM_SET_TAG,
                        GCM_TAG_LEN as c_int,
                        tag.as_mut_ptr().cast(),
                    ) == 1)
                && EVP_CipherUpdate(ctx, out.as_mut_ptr(), &mut len, input.as_ptr(), in_len) == 1
        };
        if ok {
            let off = if len >= 0 { len as usize } else { 0 };
            if off <= out.len() {
                let mut final_len: c_int = 0;
                // SAFETY: `out[off..]` has remaining capacity (0 bytes for GCM).
                ok = unsafe {
                    EVP_CipherFinal_ex(ctx, out[off..].as_mut_ptr(), &mut final_len) == 1
                        && (!encrypt
                            || EVP_CIPHER_CTX_ctrl(
                                ctx,
                                EVP_CTRL_GCM_GET_TAG,
                                GCM_TAG_LEN as c_int,
                                tag.as_mut_ptr().cast(),
                            ) == 1)
                };
            } else {
                ok = false;
            }
        }
        // SAFETY: `ctx` is non-null and owned by this function.
        unsafe { EVP_CIPHER_CTX_free(ctx) };
        ok
    }

    enum UnsealError {
        Missing,
        DecryptOrFormat,
        Io,
    }

    fn unseal(dir: &str, key: &[u8; 32], name: &str) -> Result<Vec<u8>, UnsealError> {
        let path = Path::new(dir).join(name);
        let mut f = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(UnsealError::Missing),
            Err(_) => return Err(UnsealError::Io),
        };
        let mut file = Vec::new();
        if f.read_to_end(&mut file).is_err() {
            return Err(UnsealError::Io);
        }
        if file.len() < SEAL_OVERHEAD {
            return Err(UnsealError::DecryptOrFormat);
        }
        let plain_len = file.len() - SEAL_OVERHEAD;
        let mut iv = [0u8; GCM_IV_LEN];
        iv.copy_from_slice(&file[..GCM_IV_LEN]);
        let mut tag = [0u8; GCM_TAG_LEN];
        tag.copy_from_slice(&file[GCM_IV_LEN + plain_len..]);
        let mut plain = vec![0u8; plain_len];
        if !gcm(
            false,
            key,
            name,
            &file[GCM_IV_LEN..GCM_IV_LEN + plain_len],
            &mut plain,
            &iv,
            &mut tag,
        ) {
            return Err(UnsealError::DecryptOrFormat);
        }
        Ok(plain)
    }

    fn check_files(state: &mut TpmState) -> i32 {
        let entries = match fs::read_dir(&state.dir) {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let mut bad_key = false;
        let mut io_err = false;
        for entry in entries {
            let Ok(entry) = entry else {
                io_err = true;
                break;
            };
            let fname = entry.file_name();
            let bytes = fname.as_bytes();
            if bytes.starts_with(b".")
                || bytes == b"id"
                || bytes.starts_with(b"backup-")
                || bytes.ends_with(b".tmp")
            {
                continue;
            }
            let Some(name) = fname.to_str() else {
                io_err = true;
                break;
            };
            match unseal(&state.dir, &state.key, name) {
                Ok(_) | Err(UnsealError::Missing) => {}
                Err(UnsealError::DecryptOrFormat) => {
                    eprintln!("mn-tpm: {} doesn't open with this TPM's key", name);
                    bad_key = true;
                    break;
                }
                Err(UnsealError::Io) => {
                    eprintln!("mn-tpm: can't read {}/{}", state.dir, name);
                    io_err = true;
                    break;
                }
            }
        }
        if bad_key {
            return if backup(state) == 0 { fresh(state) } else { -1 };
        }
        if io_err {
            -1
        } else {
            0
        }
    }

    fn open_state(state: &mut TpmState, dir: &str) -> i32 {
        state.dir = dir.to_string();
        state.id.clear();
        state.told = 0;

        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return -1,
        }

        let lock_path = Path::new(dir).join(".lock");
        let Ok(lock_c) = CString::new(lock_path.as_os_str().as_bytes()) else {
            return -1;
        };
        // SAFETY: `lock_c` is a valid NUL-terminated path.
        let lock_fd = unsafe {
            libc::open(
                lock_c.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC,
                0o600 as c_int,
            )
        };
        state.lock_fd = lock_fd;
        // SAFETY: `lock_fd` is checked `>= 0` before `flock`.
        if lock_fd < 0 || unsafe { libc::flock(lock_fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            eprintln!("mn-tpm: {} is in use by another VM", dir);
            return -1;
        }

        let id_path = Path::new(dir).join("id");
        match fs::File::open(&id_path) {
            Ok(mut f) => {
                let mut content = String::new();
                if f.read_to_string(&mut content).is_ok() {
                    if let Some(tok) = content.split_whitespace().next() {
                        let id_tok: String = tok.chars().take(36).collect();
                        if !id_tok.is_empty() {
                            state.id = id_tok;
                            match key_get(state) {
                                Ok(true) => return check_files(state),
                                Ok(false) => {}
                                Err(()) => return -1,
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() != ErrorKind::NotFound => {
                eprintln!("mn-tpm: can't read {}", id_path.display());
                return -1;
            }
            Err(_) => {
                let mut empty = true;
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let fname = entry.file_name();
                        let bytes = fname.as_bytes();
                        if !bytes.starts_with(b".") && !bytes.starts_with(b"backup-") {
                            empty = false;
                            break;
                        }
                    }
                }
                if empty {
                    return fresh(state);
                }
            }
        }

        if backup(state) == 0 {
            fresh(state)
        } else {
            -1
        }
    }

    fn unlock(state: &mut TpmState) {
        if state.lock_fd >= 0 {
            // SAFETY: `state.lock_fd` is an open descriptor owned by `TpmState`.
            unsafe { libc::close(state.lock_fd) };
            state.lock_fd = -1;
        }
    }

    // ---- libtpms callbacks ----

    unsafe extern "C" fn nv_init() -> TpmResult {
        TPM_SUCCESS
    }

    unsafe extern "C" fn nv_load(
        data: *mut *mut u8,
        length: *mut u32,
        _tpm_number: u32,
        name: *const c_char,
    ) -> TpmResult {
        if data.is_null() || length.is_null() || name.is_null() {
            return TPM_FAIL;
        }
        // SAFETY: `data` and `length` are valid out pointers from libtpms; `name` is a NUL-terminated C string.
        unsafe {
            *data = ptr::null_mut();
            *length = 0;
        }
        // SAFETY: `name` is a valid C string provided by libtpms.
        let Ok(name_str) = unsafe { CStr::from_ptr(name) }.to_str() else {
            return TPM_FAIL;
        };

        let (dir, key) = {
            let state = lock_state();
            (state.dir.clone(), state.key)
        };

        match unseal(&dir, &key, name_str) {
            Ok(plain) => {
                let Ok(len_u32) = u32::try_from(plain.len()) else {
                    eprintln!("mn-tpm: can't read {} now", name_str);
                    return TPM_FAIL;
                };
                // SAFETY: libtpms frees `*data` using C `free(3)`, so allocate with `libc::malloc`.
                // `+ 1` guarantees non-null even for empty payloads.
                let buf = unsafe { libc::malloc(plain.len() + 1) }.cast::<u8>();
                if buf.is_null() {
                    eprintln!("mn-tpm: can't read {} now", name_str);
                    return TPM_FAIL;
                }
                if !plain.is_empty() {
                    // SAFETY: `buf` has `plain.len() + 1` writable bytes.
                    unsafe { ptr::copy_nonoverlapping(plain.as_ptr(), buf, plain.len()) };
                }
                // SAFETY: `data` and `length` are valid out pointers.
                unsafe {
                    *data = buf;
                    *length = len_u32;
                }
                TPM_SUCCESS
            }
            Err(UnsealError::Missing) => {
                if name_str == "permall" {
                    let mut state = lock_state();
                    if state.told == 0 {
                        eprintln!("mn-tpm: no saved state in {}: a new TPM", state.dir);
                    }
                    state.told = state.told.saturating_add(1);
                }
                TPM_RETRY
            }
            Err(UnsealError::DecryptOrFormat | UnsealError::Io) => {
                eprintln!("mn-tpm: can't read {} now", name_str);
                TPM_FAIL
            }
        }
    }

    unsafe extern "C" fn nv_store(
        data: *const u8,
        length: u32,
        _tpm_number: u32,
        name: *const c_char,
    ) -> TpmResult {
        if name.is_null() || (length > 0 && data.is_null()) {
            return TPM_FAIL;
        }
        // SAFETY: `name` is a valid C string provided by libtpms.
        let Ok(name_str) = unsafe { CStr::from_ptr(name) }.to_str() else {
            return TPM_FAIL;
        };
        let plain_len = length as usize;
        let plain: &[u8] = if plain_len == 0 {
            &[]
        } else {
            // SAFETY: `data` is valid for `plain_len` bytes when `plain_len > 0`.
            unsafe { std::slice::from_raw_parts(data, plain_len) }
        };

        let (dir, key) = {
            let state = lock_state();
            (state.dir.clone(), state.key)
        };

        let mut iv = [0u8; GCM_IV_LEN];
        fill_random(&mut iv);
        let mut tag = [0u8; GCM_TAG_LEN];
        let mut sealed = vec![0u8; plain_len + SEAL_OVERHEAD];
        sealed[..GCM_IV_LEN].copy_from_slice(&iv);
        let ok = gcm(
            true,
            &key,
            name_str,
            plain,
            &mut sealed[GCM_IV_LEN..GCM_IV_LEN + plain_len],
            &iv,
            &mut tag,
        ) && {
            sealed[GCM_IV_LEN + plain_len..].copy_from_slice(&tag);
            write_file(&dir, name_str, &sealed)
        };
        if !ok {
            eprintln!("mn-tpm: couldn't save {}", name_str);
            return TPM_FAIL;
        }
        TPM_SUCCESS
    }

    unsafe extern "C" fn nv_delete(
        _tpm_number: u32,
        name: *const c_char,
        must_exist: TpmBool,
    ) -> TpmResult {
        if name.is_null() {
            return TPM_FAIL;
        }
        // SAFETY: `name` is a valid C string provided by libtpms.
        let Ok(name_str) = unsafe { CStr::from_ptr(name) }.to_str() else {
            return TPM_FAIL;
        };
        let dir = lock_state().dir.clone();
        let path = Path::new(&dir).join(name_str);
        match fs::remove_file(path) {
            Ok(()) => TPM_SUCCESS,
            Err(e) if e.kind() == ErrorKind::NotFound && must_exist == 0 => TPM_SUCCESS,
            Err(_) => TPM_FAIL,
        }
    }

    unsafe extern "C" fn io_init() -> TpmResult {
        TPM_SUCCESS
    }

    unsafe extern "C" fn io_locality(
        locality_modifier: *mut TpmModifierIndicator,
        _tpm_number: u32,
    ) -> TpmResult {
        if locality_modifier.is_null() {
            return TPM_FAIL;
        }
        let loc = lock_state().locality;
        // SAFETY: `locality_modifier` is a valid out pointer from libtpms.
        unsafe { *locality_modifier = loc as TpmModifierIndicator };
        TPM_SUCCESS
    }

    unsafe extern "C" fn io_presence(
        physical_presence: *mut TpmBool,
        _tpm_number: u32,
    ) -> TpmResult {
        if physical_presence.is_null() {
            return TPM_FAIL;
        }
        // SAFETY: `physical_presence` is a valid out pointer from libtpms.
        unsafe { *physical_presence = 0 };
        TPM_SUCCESS
    }

    static CALLBACKS: LibtpmsCallbacks = LibtpmsCallbacks {
        size_of_struct: std::mem::size_of::<LibtpmsCallbacks>() as c_int,
        tpm_nvram_init: Some(nv_init),
        tpm_nvram_loaddata: Some(nv_load),
        tpm_nvram_storedata: Some(nv_store),
        tpm_nvram_deletename: Some(nv_delete),
        tpm_io_init: Some(io_init),
        tpm_io_getlocality: Some(io_locality),
        tpm_io_getphysicalpresence: Some(io_presence),
    };

    static PROFILE: &CStr = c"{\"Name\":\"default-v1\"}";

    pub fn start(dir: &CStr) -> i32 {
        let Ok(dir_str) = dir.to_str() else {
            return -1;
        };
        let _op = lock_op();
        let open_rc = {
            let mut state = lock_state();
            open_state(&mut state, dir_str)
        };
        if open_rc == 0 {
            // SAFETY: `CALLBACKS` and `PROFILE` are `'static`; `TPM_OP` serializes libtpms lifecycle.
            let started = unsafe {
                TPMLIB_ChooseTPMVersion(TPMLIB_TPM_VERSION_2) == TPM_SUCCESS
                    && TPMLIB_RegisterCallbacks(&CALLBACKS) == TPM_SUCCESS
                    && TPMLIB_SetProfile(PROFILE.as_ptr()) == TPM_SUCCESS
                    && TPMLIB_MainInit() == TPM_SUCCESS
            };
            if started {
                return 0;
            }
            eprintln!("mn-tpm: libtpms didn't start");
            // SAFETY: Cleaning up partially initialized libtpms state while `TPM_OP` is held.
            unsafe { TPMLIB_Terminate() };
        }
        unlock(&mut lock_state());
        -1
    }

    pub fn stop() {
        let _op = lock_op();
        // SAFETY: `TPM_OP` serializes libtpms lifecycle.
        unsafe { TPMLIB_Terminate() };
        unlock(&mut lock_state());
    }

    /// Executes a single TPM 2.0 command against the active `libtpms` instance.
    ///
    /// # Safety
    /// `cmd` must be valid to read for `len` bytes (when `len > 0`), and `resp` must be valid to
    /// write for `cap` bytes.
    pub unsafe extern "C" fn execute(
        _userdata: *mut c_void,
        locality: u8,
        cmd: *const u8,
        len: usize,
        resp: *mut u8,
        cap: usize,
    ) -> i32 {
        if len > TPM_COMMAND_MAX || (len > 0 && cmd.is_null()) || resp.is_null() {
            return -1;
        }
        let mut command = [0u8; TPM_COMMAND_MAX];
        if len > 0 {
            // SAFETY: `cmd` is valid for `len` bytes (`len <= TPM_COMMAND_MAX`), copied because
            // `TPMLIB_Process` mutates the command buffer in place.
            unsafe { ptr::copy_nonoverlapping(cmd, command.as_mut_ptr(), len) };
        }

        let mut op = lock_op();
        lock_state().locality = locality;

        let mut n: u32 = 0;
        let mut buf = op.resp_buf;
        let mut size = op.resp_cap;
        // SAFETY: `TPMLIB_Process` is serialized by `TPM_OP` and uses valid pointers for
        // `buf`, `n`, `size`, and `command[..len]`.
        let rc = unsafe {
            TPMLIB_Process(
                &mut buf,
                &mut n,
                &mut size,
                command.as_mut_ptr(),
                len as u32,
            )
        };
        op.resp_buf = buf;
        op.resp_cap = size;

        if rc != TPM_SUCCESS || (n as usize) > cap || (n > 0 && buf.is_null()) {
            return -1;
        }
        let Ok(ret) = i32::try_from(n) else {
            return -1;
        };
        if n > 0 {
            // SAFETY: `buf` has `n` valid response bytes and `resp` has `cap >= n` writable bytes.
            unsafe { ptr::copy_nonoverlapping(buf, resp, n as usize) };
        }
        ret
    }

    pub fn backend() -> KrunTpmBackend {
        KrunTpmBackend {
            userdata: ptr::null_mut(),
            execute: Some(execute),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, Ordering};

        const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
        const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
        const TPMLIB_STATE_PERMANENT: c_int = 1;
        const TEST_SERVICE: &str = "MacNeutron vTPM test";

        static TEST_LOCK: Mutex<()> = Mutex::new(());

        extern "C" {
            fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void)
                -> *const c_void;
            fn CFStringGetCString(
                the_string: CFStringRef,
                buffer: *mut c_char,
                buffer_size: CFIndex,
                encoding: CFStringEncoding,
            ) -> u8;
        }

        fn cf_dict_get_str(dict: CFDictionaryRef, key: CFTypeRef) -> Option<String> {
            // SAFETY: `dict` and `key` are valid CF objects.
            let val = unsafe { CFDictionaryGetValue(dict, key) };
            if val.is_null() {
                return None;
            }
            let mut buf = [0u8; 256];
            // SAFETY: `val` is a CFStringRef stored by `item_dict`.
            let ok = unsafe {
                CFStringGetCString(
                    val,
                    buf.as_mut_ptr().cast(),
                    buf.len() as CFIndex,
                    K_CF_STRING_ENCODING_UTF8,
                )
            };
            if ok == 0 {
                return None;
            }
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            Some(String::from_utf8_lossy(&buf[..end]).into_owned())
        }

        type KeychainMap = HashMap<(String, String), Vec<u8>>;

        struct TestKeychain {
            slow: AtomicBool,
            refuse: AtomicBool,
            in_memory: bool,
            store: Mutex<Option<KeychainMap>>,
        }

        impl KeychainOps for TestKeychain {
            fn copy_matching(&self, query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus {
                if self.slow.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1500));
                }
                if self.refuse.load(Ordering::SeqCst) {
                    return ERR_SEC_INTERACTION_NOT_ALLOWED;
                }
                if !self.in_memory {
                    // SAFETY: `query` and `result` are valid pointers passed from `key_get`.
                    return unsafe { SecItemCopyMatching(query, result) };
                }
                // SAFETY: `kSecAttrService` and `kSecAttrAccount` are valid CFStringRef constants.
                let (svc_key, acct_key) = unsafe { (kSecAttrService, kSecAttrAccount) };
                let (Some(svc), Some(acct)) = (
                    cf_dict_get_str(query, svc_key),
                    cf_dict_get_str(query, acct_key),
                ) else {
                    return -50;
                };
                let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                let Some(bytes) = store.as_ref().and_then(|m| m.get(&(svc, acct))) else {
                    return ERR_SEC_ITEM_NOT_FOUND;
                };
                // SAFETY: `bytes` is valid for `bytes.len()` bytes; caller owns returned `CFDataRef`.
                let d =
                    unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) };
                if d.is_null() {
                    return -50;
                }
                // SAFETY: `result` is a valid out pointer from `key_get`.
                unsafe { *result = d };
                ERR_SEC_SUCCESS
            }

            fn add_item(&self, attrs: CFDictionaryRef) -> OSStatus {
                if !self.in_memory {
                    // SAFETY: `attrs` is a valid CFDictionaryRef passed from `key_add`.
                    return unsafe { SecItemAdd(attrs, ptr::null_mut()) };
                }
                // SAFETY: `kSecAttrService` and `kSecAttrAccount` are valid CFStringRef constants.
                let (svc_key, acct_key) = unsafe { (kSecAttrService, kSecAttrAccount) };
                let (Some(svc), Some(acct)) = (
                    cf_dict_get_str(attrs, svc_key),
                    cf_dict_get_str(attrs, acct_key),
                ) else {
                    return -50;
                };
                // SAFETY: `attrs` and `kSecValueData` are valid CF objects.
                let val = unsafe { CFDictionaryGetValue(attrs, kSecValueData) };
                if val.is_null() {
                    return -50;
                }
                // SAFETY: `val` is a CFDataRef set by `key_add`.
                let len = unsafe { CFDataGetLength(val) } as usize;
                let mut buf = vec![0u8; len];
                if len > 0 {
                    // SAFETY: `buf` has `len` writable bytes.
                    unsafe {
                        CFDataGetBytes(
                            val,
                            CFRange {
                                location: 0,
                                length: len as CFIndex,
                            },
                            buf.as_mut_ptr(),
                        );
                    }
                }
                let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                let map = store.get_or_insert_with(HashMap::new);
                if map.contains_key(&(svc.clone(), acct.clone())) {
                    return ERR_SEC_DUPLICATE_ITEM;
                }
                map.insert((svc, acct), buf);
                ERR_SEC_SUCCESS
            }
        }

        static REAL_TEST_KEYCHAIN: TestKeychain = TestKeychain {
            slow: AtomicBool::new(false),
            refuse: AtomicBool::new(false),
            in_memory: false,
            store: Mutex::new(None),
        };

        static MEM_TEST_KEYCHAIN: TestKeychain = TestKeychain {
            slow: AtomicBool::new(false),
            refuse: AtomicBool::new(false),
            in_memory: true,
            store: Mutex::new(None),
        };

        fn clear_keys(kc: &TestKeychain, service: &str) {
            if kc.in_memory {
                let mut store = kc.store.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(map) = store.as_mut() {
                    map.retain(|(s, _), _| s != service);
                }
                return;
            }
            // SAFETY: `kCFTypeDictionaryKeyCallBacks` and `kCFTypeDictionaryValueCallBacks` are
            // valid CoreFoundation callback structs.
            let q = unsafe {
                CFDictionaryCreateMutable(
                    ptr::null(),
                    0,
                    ptr::addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
                    ptr::addr_of!(kCFTypeDictionaryValueCallBacks).cast(),
                )
            };
            if q.is_null() {
                return;
            }
            let _q_guard = CfOwned(q.cast());
            let Some(svc) = cf_string(service) else {
                return;
            };
            // SAFETY: `q`, `kSecClass*`, `kSecAttrService`, and `svc` are valid CF objects.
            unsafe {
                CFDictionarySetValue(q, kSecClass, kSecClassGenericPassword);
                CFDictionarySetValue(q, kSecAttrService, svc.0);
                while SecItemDelete(q.cast()) == ERR_SEC_SUCCESS {}
            }
        }

        fn mkdtemp(prefix: &str) -> PathBuf {
            let mut tmpl = format!("/tmp/{}.XXXXXX\0", prefix).into_bytes();
            // SAFETY: `tmpl` is a mutable NUL-terminated buffer ending in `XXXXXX`.
            let p = unsafe { libc::mkdtemp(tmpl.as_mut_ptr().cast()) };
            assert!(!p.is_null(), "mkdtemp failed for {}", prefix);
            let end = tmpl.iter().position(|&b| b == 0).unwrap();
            PathBuf::from(String::from_utf8_lossy(&tmpl[..end]).into_owned())
        }

        struct TestGuard {
            dir: PathBuf,
            toast_dir: Option<PathBuf>,
            kc: &'static TestKeychain,
        }

        impl Drop for TestGuard {
            fn drop(&mut self) {
                stop();
                self.kc.slow.store(false, Ordering::SeqCst);
                self.kc.refuse.store(false, Ordering::SeqCst);
                std::env::remove_var("MN_TOAST");
                clear_keys(self.kc, TEST_SERVICE);
                {
                    let mut st = lock_state();
                    st.service = DEFAULT_SERVICE;
                    st.keychain = &SYSTEM_KEYCHAIN;
                }
                let _ = fs::remove_dir_all(&self.dir);
                if let Some(td) = &self.toast_dir {
                    let _ = fs::remove_dir_all(td);
                }
            }
        }

        fn run_cmd(cmd: &[u8], resp: &mut [u8; TPM_COMMAND_MAX]) -> usize {
            // SAFETY: `cmd` is valid for `cmd.len()` bytes and `resp` is valid for `resp.len()` bytes.
            let n = unsafe {
                execute(
                    ptr::null_mut(),
                    0,
                    cmd.as_ptr(),
                    cmd.len(),
                    resp.as_mut_ptr(),
                    resp.len(),
                )
            };
            if n < 10 {
                0
            } else {
                n as usize
            }
        }

        fn resp_rc(r: &[u8]) -> u32 {
            u32::from_be_bytes([r[6], r[7], r[8], r[9]])
        }

        /// Power on: Startup(CLEAR), then an ECC P-256 storage primary under the owner hierarchy,
        /// whose x coordinate comes from the owner seed: the same TPM gives the same key.
        fn primary() -> Result<[u8; 32], String> {
            const STARTUP: [u8; 12] = [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x44, 0, 0];
            const CREATE: [u8; 67] = [
                0x80, 0x02, 0, 0, 0, 67, 0, 0, 0x01, 0x31, 0x40, 0, 0,
                0x01, // CreatePrimary(TPM_RH_OWNER)
                0, 0, 0, 9, 0x40, 0, 0, 0x09, 0, 0, 0, 0, 0, // password session, empty
                0, 4, 0, 0, 0, 0, // inSensitive
                0, 26, 0, 0x23, 0, 0x0b, 0, 0x03, 0, 0x72, 0,
                0, // ECC, SHA-256, restricted decrypt
                0, 0x06, 0, 0x80, 0, 0x43, 0, 0x10, 0, 0x03, 0, 0x10, 0, 0, 0,
                0, // AES-128-CFB, P-256
                0, 0, 0, 0, 0, 0, // outsideInfo, creationPCR
            ];
            let mut r = [0u8; TPM_COMMAND_MAX];
            let n = run_cmd(&STARTUP, &mut r);
            if n == 0 || resp_rc(&r) != 0 {
                return Err(format!(
                    "Startup: {} bytes, rc 0x{:x}",
                    n,
                    if n > 0 { resp_rc(&r) } else { 0 }
                ));
            }
            let n = run_cmd(&CREATE, &mut r);
            if n == 0 || resp_rc(&r) != 0 {
                return Err(format!(
                    "CreatePrimary: {} bytes, rc 0x{:x}",
                    n,
                    if n > 0 { resp_rc(&r) } else { 0 }
                ));
            }
            let policy = ((r[28] as usize) << 8) | (r[29] as usize);
            let at = 30 + policy + 12;
            if at + 34 > n || r[at] != 0 || r[at + 1] != 32 {
                return Err("CreatePrimary: no x".to_string());
            }
            let mut x = [0u8; 32];
            x.copy_from_slice(&r[at + 2..at + 34]);
            Ok(x)
        }

        fn boot(c_dir: &CStr) -> Result<[u8; 32], String> {
            if start(c_dir) != 0 {
                return Err("start failed".to_string());
            }
            primary()
        }

        fn chmod(path: &Path, mode: libc::mode_t) {
            let cs = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: `cs` is a valid NUL-terminated path.
            assert_eq!(unsafe { libc::chmod(cs.as_ptr(), mode) }, 0);
        }

        fn run_tpm_engine_suite(kc: &'static TestKeychain) {
            let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = mkdtemp("mn-tpm-test");
            let toast_dir = mkdtemp("mn-tpm-toast");
            let mut guard = TestGuard {
                dir: dir.clone(),
                toast_dir: Some(toast_dir.clone()),
                kc,
            };
            let c_dir = CString::new(dir.as_os_str().as_bytes()).unwrap();

            clear_keys(kc, TEST_SERVICE);
            {
                let mut st = lock_state();
                st.service = TEST_SERVICE;
                st.keychain = kc;
            }

            // 1. A new TPM, its NV sealed: the file holds none of libtpms's plaintext.
            let x1 = boot(&c_dir).expect("first start");
            let mut plain_ptr: *mut u8 = ptr::null_mut();
            let mut plain_len: u32 = 0;
            // SAFETY: `TPMLIB_GetState` writes an allocated buffer and length; freed below.
            let gs_rc =
                unsafe { TPMLIB_GetState(TPMLIB_STATE_PERMANENT, &mut plain_ptr, &mut plain_len) };
            assert_eq!(gs_rc, TPM_SUCCESS, "GetState");
            assert!(plain_len > 64, "plain_len too small: {}", plain_len);
            assert!(!plain_ptr.is_null());
            // SAFETY: `plain_ptr` is valid for `plain_len` bytes.
            let plain = unsafe { std::slice::from_raw_parts(plain_ptr, plain_len as usize) };
            let sealed = fs::read(dir.join("permall")).expect("read permall");
            let id1 = fs::read_to_string(dir.join("id")).expect("read id");
            let id1 = id1.trim().to_string();
            assert_eq!(
                sealed.len(),
                plain_len as usize + SEAL_OVERHEAD,
                "permall: {} bytes for {}",
                sealed.len(),
                plain_len
            );
            assert!(
                !sealed.windows(32).any(|w| w == &plain[16..48]),
                "permall holds plaintext"
            );
            // SAFETY: `plain_ptr` was allocated by `TPMLIB_GetState` via C malloc.
            unsafe { libc::free(plain_ptr.cast()) };
            stop();

            // 2. The same TPM after a restart.
            let x2 = boot(&c_dir).expect("restart");
            assert_eq!(x1, x2, "a restart changed the TPM");
            stop();

            // 3. A slow keychain (>1.5s) spawns MN_TOAST and closes its stdin when done; a quick
            //    restart does not spawn it.
            let toast = toast_dir.join("toast");
            let said = toast_dir.join("said");
            let ended = toast_dir.join("ended");
            let script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat > /dev/null\n: > '{}'\n",
                said.display(),
                ended.display()
            );
            fs::write(&toast, script).expect("write toast script");
            chmod(&toast, 0o755);
            std::env::set_var("MN_TOAST", &toast);

            kc.slow.store(true, Ordering::SeqCst);
            let x2 = boot(&c_dir).expect("slow keychain boot");
            kc.slow.store(false, Ordering::SeqCst);
            assert_eq!(x1, x2, "a slow keychain changed the TPM");
            stop();
            assert!(
                ended.exists(),
                "no toast while the keychain waited, or it stayed up"
            );
            let said_text = fs::read_to_string(&said).unwrap_or_default();
            let mut lines = said_text.lines();
            let _verb = lines.next().unwrap_or("");
            let title = lines.next().unwrap_or("");
            assert!(
                title.contains("password"),
                "the toast's title doesn't say why: {}",
                title
            );
            let _ = fs::remove_file(&said);
            let _ = fs::remove_file(&ended);

            let x2 = boot(&c_dir).expect("quick restart");
            assert_eq!(x1, x2, "quick restart changed the TPM");
            stop();
            assert!(!said.exists(), "a quick keychain showed the toast");
            std::env::remove_var("MN_TOAST");
            if let Some(td) = guard.toast_dir.take() {
                let _ = fs::remove_dir_all(td);
            }

            // 4. A file that can't be read just now (chmod 0 on permall and id): refuses start
            //    without backup or key loss.
            let bk1 = dir.join(format!("backup-{}", id1));
            for name in ["permall", "id"] {
                let p = dir.join(name);
                chmod(&p, 0o000);
                let started = start(&c_dir) == 0;
                if started {
                    stop();
                }
                chmod(&p, 0o600);
                assert!(!started, "the TPM started without its {}", name);
                assert!(!bk1.exists(), "an unreadable {} moved the TPM aside", name);
                let x2 = boot(&c_dir).expect("boot after unreadable file");
                assert_eq!(x1, x2, "an unreadable {} changed the TPM", name);
                stop();
            }

            // 5. A keychain that says no: refuses start without backup or key loss.
            kc.refuse.store(true, Ordering::SeqCst);
            let started = start(&c_dir) == 0;
            if started {
                stop();
            }
            kc.refuse.store(false, Ordering::SeqCst);
            assert!(!started, "the TPM started without its key");
            assert!(!bk1.exists(), "a keychain that said no moved the TPM aside");
            let x2 = boot(&c_dir).expect("boot after keychain refusal");
            assert_eq!(x1, x2, "a keychain that said no changed the TPM");
            stop();

            // 6. A TPM another VM runs (.lock held): refused.
            let lock_c = CString::new(dir.join(".lock").as_os_str().as_bytes()).unwrap();
            // SAFETY: `lock_c` is a valid NUL-terminated path.
            let held = unsafe {
                libc::open(
                    lock_c.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT,
                    0o600 as c_int,
                )
            };
            assert!(held >= 0, "open .lock");
            // SAFETY: `held` is a valid open descriptor.
            assert_eq!(
                unsafe { libc::flock(held, libc::LOCK_EX | libc::LOCK_NB) },
                0,
                "flock .lock"
            );
            let started = start(&c_dir) == 0;
            if started {
                stop();
            }
            // SAFETY: `held` is an open descriptor owned by this test.
            unsafe { libc::close(held) };
            assert!(!started, "a TPM in use started again");

            // 7. A file that doesn't open (damaged GCM tag): kept in backup-<id1>-2/ while
            //    backup-<id1>/ stays intact, and a new identity is created.
            fs::create_dir(&bk1).expect("mkdir earlier backup");
            fs::write(bk1.join("permall"), b"an earlier reset's").expect("write earlier backup");
            let permall_path = dir.join("permall");
            let mut permall_bytes = fs::read(&permall_path).expect("read permall to corrupt");
            let last = permall_bytes.len() - 1;
            permall_bytes[last] ^= 1;
            fs::write(&permall_path, &permall_bytes).expect("write corrupted permall");

            let x3 = boot(&c_dir).expect("damaged permall boot");
            assert_ne!(x1, x3, "a damaged permall kept the TPM");
            assert!(
                dir.join(format!("backup-{}-2/permall", id1)).exists(),
                "no backup-{}-2/permall",
                id1
            );
            let earlier = fs::read(bk1.join("permall")).expect("read earlier backup");
            assert_eq!(
                earlier.as_slice(),
                b"an earlier reset's",
                "the earlier backup was replaced"
            );
            let id3 = fs::read_to_string(dir.join("id")).expect("read id3");
            let id3 = id3.trim().to_string();
            assert_ne!(id1, id3, "the new TPM kept the old id");
            stop();

            // 8. Key gone from the keychain (copied from another Mac): backs up and rotates id.
            clear_keys(kc, TEST_SERVICE);
            let x4 = boot(&c_dir).expect("missing key boot");
            assert_ne!(x3, x4, "a missing key kept the TPM");
            assert!(
                dir.join(format!("backup-{}/permall", id3)).exists(),
                "no backup-{}/permall",
                id3
            );
            stop();
        }

        #[test]
        fn tpm_engine_in_memory_keychain() {
            run_tpm_engine_suite(&MEM_TEST_KEYCHAIN);
        }

        #[test]
        fn tpm_engine() {
            run_tpm_engine_suite(&REAL_TEST_KEYCHAIN);
        }
    }
}

#[cfg(not(has_libtpms))]
mod imp {
    use super::KrunTpmBackend;
    use core::ffi::c_void;
    use std::ffi::CStr;
    use std::ptr;

    pub fn start(_dir: &CStr) -> i32 {
        -1
    }

    pub fn stop() {}

    /// Stub TPM command execution when `libtpms` is unavailable at build time.
    ///
    /// # Safety
    /// Follows the `KrunTpmBackend::execute` C ABI signature; pointers are unused and ignored.
    pub unsafe extern "C" fn execute(
        _userdata: *mut c_void,
        _locality: u8,
        _cmd: *const u8,
        _len: usize,
        _resp: *mut u8,
        _cap: usize,
    ) -> i32 {
        -1
    }

    pub fn backend() -> KrunTpmBackend {
        KrunTpmBackend {
            userdata: ptr::null_mut(),
            execute: Some(execute),
        }
    }
}

pub use imp::{backend, execute, start, stop};
