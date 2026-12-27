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
    use core::ffi::{c_char, c_int, c_long, c_uint, c_void};
    use std::ffi::{CStr, CString};
    use std::fs::{self, DirBuilder};
    use std::io::{ErrorKind, Read};
    use std::mem::MaybeUninit;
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

    // ---- OpenSSL libcrypto FFI (evp.h, x509.h, x509v3.h, param_build.h, bn.h, asn1.h) ----

    #[repr(C)]
    struct EvpCipherCtx {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct EvpCipher {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct EvpPkey {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct EvpPkeyCtx {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct EvpMd {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct OsslParamBld {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct OsslParam {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct Bignum {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct Asn1Integer {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct Asn1Time {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct X509 {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct X509Name {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct X509Extension {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct Pkcs8PrivKeyInfo {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct X509V3Ctx {
        flags: c_int,
        issuer_cert: *mut X509,
        subject_cert: *mut X509,
        subject_req: *mut c_void,
        crl: *mut c_void,
        db_meth: *mut c_void,
        db: *mut c_void,
        issuer_pkey: *mut EvpPkey,
    }

    const EVP_CTRL_GCM_GET_TAG: c_int = 0x10;
    const EVP_CTRL_GCM_SET_TAG: c_int = 0x11;
    const EVP_PKEY_PUBLIC_KEY: c_int = 0x86;
    const X509_VERSION_3: c_long = 2;
    const MBSTRING_UTF8: c_int = 0x1000;
    const NID_SUBJECT_KEY_IDENTIFIER: c_int = 82;
    const NID_KEY_USAGE: c_int = 83;
    const NID_BASIC_CONSTRAINTS: c_int = 87;
    const NID_AUTHORITY_KEY_IDENTIFIER: c_int = 90;
    const NID_EXT_KEY_USAGE: c_int = 126;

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

        fn OPENSSL_cleanse(ptr: *mut c_void, len: usize);

        fn EVP_sha256() -> *const EvpMd;
        fn EVP_PKEY_Q_keygen(
            libctx: *mut c_void,
            propq: *const c_char,
            type_: *const c_char,
            ...
        ) -> *mut EvpPkey;
        fn EVP_PKEY_CTX_new_from_name(
            libctx: *mut c_void,
            name: *const c_char,
            propquery: *const c_char,
        ) -> *mut EvpPkeyCtx;
        fn EVP_PKEY_CTX_free(ctx: *mut EvpPkeyCtx);
        fn EVP_PKEY_fromdata_init(ctx: *mut EvpPkeyCtx) -> c_int;
        fn EVP_PKEY_fromdata(
            ctx: *mut EvpPkeyCtx,
            ppkey: *mut *mut EvpPkey,
            selection: c_int,
            params: *mut OsslParam,
        ) -> c_int;
        fn EVP_PKEY_free(pkey: *mut EvpPkey);

        fn OSSL_PARAM_BLD_new() -> *mut OsslParamBld;
        fn OSSL_PARAM_BLD_free(bld: *mut OsslParamBld);
        fn OSSL_PARAM_BLD_to_param(bld: *mut OsslParamBld) -> *mut OsslParam;
        fn OSSL_PARAM_BLD_push_uint(
            bld: *mut OsslParamBld,
            key: *const c_char,
            val: c_uint,
        ) -> c_int;
        fn OSSL_PARAM_BLD_push_BN(
            bld: *mut OsslParamBld,
            key: *const c_char,
            bn: *const Bignum,
        ) -> c_int;
        fn OSSL_PARAM_BLD_push_utf8_string(
            bld: *mut OsslParamBld,
            key: *const c_char,
            buf: *const c_char,
            bsize: usize,
        ) -> c_int;
        fn OSSL_PARAM_BLD_push_octet_string(
            bld: *mut OsslParamBld,
            key: *const c_char,
            buf: *const c_void,
            bsize: usize,
        ) -> c_int;
        fn OSSL_PARAM_free(params: *mut OsslParam);

        fn BN_bin2bn(s: *const u8, len: c_int, ret: *mut Bignum) -> *mut Bignum;
        fn BN_free(a: *mut Bignum);
        fn BN_to_ASN1_INTEGER(bn: *const Bignum, ai: *mut Asn1Integer) -> *mut Asn1Integer;
        fn ASN1_INTEGER_free(a: *mut Asn1Integer);

        fn X509_new() -> *mut X509;
        fn X509_free(a: *mut X509);
        fn X509_set_version(x: *mut X509, version: c_long) -> c_int;
        fn X509_set_serialNumber(x: *mut X509, serial: *mut Asn1Integer) -> c_int;
        fn X509_get_subject_name(a: *const X509) -> *mut X509Name;
        fn X509_set_issuer_name(x: *mut X509, name: *const X509Name) -> c_int;
        fn X509_NAME_add_entry_by_txt(
            name: *mut X509Name,
            field: *const c_char,
            type_: c_int,
            bytes: *const u8,
            len: c_int,
            loc: c_int,
            set: c_int,
        ) -> c_int;
        fn X509_getm_notBefore(x: *const X509) -> *mut Asn1Time;
        fn X509_getm_notAfter(x: *const X509) -> *mut Asn1Time;
        fn X509_gmtime_adj(s: *mut Asn1Time, adj: c_long) -> *mut Asn1Time;
        fn X509_set_pubkey(x: *mut X509, pkey: *mut EvpPkey) -> c_int;
        fn X509_add_ext(x: *mut X509, ex: *mut X509Extension, loc: c_int) -> c_int;
        fn X509_EXTENSION_free(a: *mut X509Extension);
        fn X509_sign(x: *mut X509, pkey: *mut EvpPkey, md: *const EvpMd) -> c_int;
        fn X509_verify(a: *mut X509, r: *mut EvpPkey) -> c_int;
        fn i2d_X509(a: *const X509, out: *mut *mut u8) -> c_int;
        fn d2i_X509(a: *mut *mut X509, in_: *mut *const u8, len: c_long) -> *mut X509;

        fn X509V3_set_ctx(
            ctx: *mut X509V3Ctx,
            issuer: *mut X509,
            subject: *mut X509,
            req: *mut c_void,
            crl: *mut c_void,
            flags: c_int,
        );
        fn X509V3_EXT_conf_nid(
            conf: *mut c_void,
            ctx: *mut X509V3Ctx,
            ext_nid: c_int,
            value: *const c_char,
        ) -> *mut X509Extension;

        fn EVP_PKEY2PKCS8(pkey: *const EvpPkey) -> *mut Pkcs8PrivKeyInfo;
        fn EVP_PKCS82PKEY(p8: *const Pkcs8PrivKeyInfo) -> *mut EvpPkey;
        fn i2d_PKCS8_PRIV_KEY_INFO(a: *const Pkcs8PrivKeyInfo, out: *mut *mut u8) -> c_int;
        fn d2i_PKCS8_PRIV_KEY_INFO(
            a: *mut *mut Pkcs8PrivKeyInfo,
            in_: *mut *const u8,
            len: c_long,
        ) -> *mut Pkcs8PrivKeyInfo;
        fn PKCS8_PRIV_KEY_INFO_free(a: *mut Pkcs8PrivKeyInfo);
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
    #[cfg(test)]
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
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

    // ---- OpenSSL X.509 & Root CA helpers ----

    struct OsslOwned<T>(*mut T, unsafe extern "C" fn(*mut T));

    impl<T> OsslOwned<T> {
        fn new(ptr: *mut T, free: unsafe extern "C" fn(*mut T)) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self(ptr, free))
            }
        }
    }

    impl<T> Drop for OsslOwned<T> {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was checked non-null and is freed with its matching OpenSSL free fn.
                unsafe { (self.1)(self.0) };
            }
        }
    }

    struct SecretBuf(Vec<u8>);

    impl Drop for SecretBuf {
        fn drop(&mut self) {
            if !self.0.is_empty() {
                // SAFETY: `self.0` owns `self.0.len()` writable bytes.
                unsafe { OPENSSL_cleanse(self.0.as_mut_ptr().cast(), self.0.len()) };
            }
        }
    }

    fn build_rsa_pubkey(modulus: &[u8], exponent: u32) -> Option<OsslOwned<EvpPkey>> {
        let len = c_int::try_from(modulus.len()).ok()?;
        let e = if exponent == 0 { 65537 } else { exponent };
        // SAFETY: `modulus` is valid for `len` bytes.
        let bn = OsslOwned::new(
            unsafe { BN_bin2bn(modulus.as_ptr(), len, ptr::null_mut()) },
            BN_free,
        )?;
        // SAFETY: OpenSSL parameter builder lifecycle; pointers checked non-null.
        let bld = OsslOwned::new(unsafe { OSSL_PARAM_BLD_new() }, OSSL_PARAM_BLD_free)?;
        // SAFETY: `bld.0` and `bn.0` are valid OpenSSL objects; key names are NUL-terminated.
        let pushed = unsafe {
            OSSL_PARAM_BLD_push_BN(bld.0, c"n".as_ptr(), bn.0) == 1
                && OSSL_PARAM_BLD_push_uint(bld.0, c"e".as_ptr(), e) == 1
        };
        if !pushed {
            return None;
        }
        // SAFETY: `bld.0` is valid.
        let params = OsslOwned::new(unsafe { OSSL_PARAM_BLD_to_param(bld.0) }, OSSL_PARAM_free)?;
        // SAFETY: Creating RSA key context from name.
        let ctx = OsslOwned::new(
            unsafe { EVP_PKEY_CTX_new_from_name(ptr::null_mut(), c"RSA".as_ptr(), ptr::null()) },
            EVP_PKEY_CTX_free,
        )?;
        let mut pkey: *mut EvpPkey = ptr::null_mut();
        // SAFETY: `ctx.0` and `params.0` are valid; `pkey` receives the created key.
        let ok = unsafe {
            EVP_PKEY_fromdata_init(ctx.0) == 1
                && EVP_PKEY_fromdata(ctx.0, &mut pkey, EVP_PKEY_PUBLIC_KEY, params.0) == 1
        };
        if !ok {
            return None;
        }
        OsslOwned::new(pkey, EVP_PKEY_free)
    }

    fn build_ec_p256_pubkey(x: &[u8; 32], y: &[u8; 32]) -> Option<OsslOwned<EvpPkey>> {
        let mut point = [0u8; 65];
        point[0] = 0x04;
        point[1..33].copy_from_slice(x);
        point[33..65].copy_from_slice(y);

        // SAFETY: OpenSSL parameter builder lifecycle; pointers checked non-null.
        let bld = OsslOwned::new(unsafe { OSSL_PARAM_BLD_new() }, OSSL_PARAM_BLD_free)?;
        // SAFETY: `bld.0` is valid; string/octet buffers remain valid through `OSSL_PARAM_BLD_to_param`.
        let pushed = unsafe {
            OSSL_PARAM_BLD_push_utf8_string(bld.0, c"group".as_ptr(), c"P-256".as_ptr(), 0) == 1
                && OSSL_PARAM_BLD_push_octet_string(
                    bld.0,
                    c"pub".as_ptr(),
                    point.as_ptr().cast(),
                    point.len(),
                ) == 1
        };
        if !pushed {
            return None;
        }
        // SAFETY: `bld.0` is valid.
        let params = OsslOwned::new(unsafe { OSSL_PARAM_BLD_to_param(bld.0) }, OSSL_PARAM_free)?;
        // SAFETY: Creating EC key context from name.
        let ctx = OsslOwned::new(
            unsafe { EVP_PKEY_CTX_new_from_name(ptr::null_mut(), c"EC".as_ptr(), ptr::null()) },
            EVP_PKEY_CTX_free,
        )?;
        let mut pkey: *mut EvpPkey = ptr::null_mut();
        // SAFETY: `ctx.0` and `params.0` are valid; `pkey` receives the created key.
        let ok = unsafe {
            EVP_PKEY_fromdata_init(ctx.0) == 1
                && EVP_PKEY_fromdata(ctx.0, &mut pkey, EVP_PKEY_PUBLIC_KEY, params.0) == 1
        };
        if !ok {
            return None;
        }
        OsslOwned::new(pkey, EVP_PKEY_free)
    }

    fn add_dn_entry(name: *mut X509Name, field: &CStr, val: &str) -> bool {
        let Ok(len) = c_int::try_from(val.len()) else {
            return false;
        };
        // SAFETY: `name` is a valid `X509_NAME*`, `field` is NUL-terminated, `val` is valid for `len` bytes.
        unsafe {
            X509_NAME_add_entry_by_txt(
                name,
                field.as_ptr(),
                MBSTRING_UTF8,
                val.as_ptr(),
                len,
                -1,
                0,
            ) == 1
        }
    }

    fn set_random_serial(cert: *mut X509) -> bool {
        let mut serial = [0u8; 16];
        fill_random(&mut serial);
        serial[0] &= 0x7F;
        if serial.iter().all(|&b| b == 0) {
            serial[15] = 1;
        }
        // SAFETY: `serial` is 16 bytes; `bn` and `ai` are checked non-null and freed via `OsslOwned`.
        let Some(bn) = OsslOwned::new(
            unsafe { BN_bin2bn(serial.as_ptr(), serial.len() as c_int, ptr::null_mut()) },
            BN_free,
        ) else {
            return false;
        };
        let Some(ai) = OsslOwned::new(
            unsafe { BN_to_ASN1_INTEGER(bn.0, ptr::null_mut()) },
            ASN1_INTEGER_free,
        ) else {
            return false;
        };
        // SAFETY: `cert` and `ai.0` are valid OpenSSL objects.
        unsafe { X509_set_serialNumber(cert, ai.0) == 1 }
    }

    fn set_validity(cert: *mut X509, years: c_long) -> bool {
        let Some(after_secs) = years.checked_mul(365 * 86400) else {
            return false;
        };
        // SAFETY: `X509_getm_notBefore` / `X509_getm_notAfter` return borrowed pointers inside `cert`.
        unsafe {
            let nb = X509_getm_notBefore(cert);
            let na = X509_getm_notAfter(cert);
            !nb.is_null()
                && !na.is_null()
                && !X509_gmtime_adj(nb, -3600).is_null()
                && !X509_gmtime_adj(na, after_secs).is_null()
        }
    }

    fn add_ext(cert: *mut X509, issuer: *mut X509, nid: c_int, val: &CStr) -> bool {
        let mut ctx = MaybeUninit::<X509V3Ctx>::zeroed();
        // SAFETY: `ctx` is initialized by `X509V3_set_ctx`; `db` remains null (nodb).
        unsafe {
            X509V3_set_ctx(
                ctx.as_mut_ptr(),
                issuer,
                cert,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            );
            let Some(ext) = OsslOwned::new(
                X509V3_EXT_conf_nid(ptr::null_mut(), ctx.as_mut_ptr(), nid, val.as_ptr()),
                X509_EXTENSION_free,
            ) else {
                return false;
            };
            X509_add_ext(cert, ext.0, -1) == 1
        }
    }

    fn encode_x509_der(cert: *const X509) -> Option<Vec<u8>> {
        // SAFETY: `cert` is a valid `X509*`; passing null `out` returns required DER length.
        let len = unsafe { i2d_X509(cert, ptr::null_mut()) };
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let mut p = buf.as_mut_ptr();
        // SAFETY: `buf` has `len` writable bytes; `i2d_X509` writes DER and advances `p`.
        let written = unsafe { i2d_X509(cert, &mut p) };
        if written != len {
            return None;
        }
        Some(buf)
    }

    fn decode_x509_der(der: &[u8]) -> Option<OsslOwned<X509>> {
        let len = c_long::try_from(der.len()).ok()?;
        let mut p = der.as_ptr();
        // SAFETY: `der` is valid for `len` bytes.
        let cert = OsslOwned::new(
            unsafe { d2i_X509(ptr::null_mut(), &mut p, len) },
            X509_free,
        )?;
        // SAFETY: Check exact consumption of the DER slice.
        if p != unsafe { der.as_ptr().add(der.len()) } {
            return None;
        }
        Some(cert)
    }

    fn encode_pkcs8_der(pkey: *const EvpPkey) -> Option<SecretBuf> {
        // SAFETY: `pkey` is a valid `EVP_PKEY*`.
        let p8 = OsslOwned::new(unsafe { EVP_PKEY2PKCS8(pkey) }, PKCS8_PRIV_KEY_INFO_free)?;
        // SAFETY: `p8.0` is valid; null `out` queries DER length.
        let len = unsafe { i2d_PKCS8_PRIV_KEY_INFO(p8.0, ptr::null_mut()) };
        if len <= 0 {
            return None;
        }
        let mut buf = SecretBuf(vec![0u8; len as usize]);
        let mut p = buf.0.as_mut_ptr();
        // SAFETY: `buf.0` has `len` writable bytes.
        let written = unsafe { i2d_PKCS8_PRIV_KEY_INFO(p8.0, &mut p) };
        if written != len {
            return None;
        }
        Some(buf)
    }

    fn decode_pkcs8_der(der: &[u8]) -> Option<OsslOwned<EvpPkey>> {
        let len = c_long::try_from(der.len()).ok()?;
        let mut p = der.as_ptr();
        // SAFETY: `der` is valid for `len` bytes.
        let p8 = OsslOwned::new(
            unsafe { d2i_PKCS8_PRIV_KEY_INFO(ptr::null_mut(), &mut p, len) },
            PKCS8_PRIV_KEY_INFO_free,
        )?;
        // SAFETY: Check exact consumption of the DER slice.
        if p != unsafe { der.as_ptr().add(der.len()) } {
            return None;
        }
        // SAFETY: `p8.0` is valid.
        OsslOwned::new(unsafe { EVP_PKCS82PKEY(p8.0) }, EVP_PKEY_free)
    }

    type CaPair = (OsslOwned<EvpPkey>, OsslOwned<X509>);

    fn create_root_ca() -> Option<CaPair> {
        // SAFETY: `EVP_PKEY_Q_keygen` generates an EC P-256 keypair.
        let ca_key = OsslOwned::new(
            unsafe { EVP_PKEY_Q_keygen(ptr::null_mut(), ptr::null(), c"EC".as_ptr(), c"P-256".as_ptr()) },
            EVP_PKEY_free,
        )?;
        // SAFETY: `X509_new` allocates a new X509 object freed by `OsslOwned`.
        let ca_cert = OsslOwned::new(unsafe { X509_new() }, X509_free)?;
        // SAFETY: `ca_cert.0` is non-null.
        let subj = unsafe { X509_get_subject_name(ca_cert.0) };
        if subj.is_null() {
            return None;
        }
        // SAFETY: `ca_cert.0` and `ca_key.0` are valid OpenSSL objects.
        let ok = unsafe { X509_set_version(ca_cert.0, X509_VERSION_3) == 1 }
            && set_random_serial(ca_cert.0)
            && set_validity(ca_cert.0, 20)
            && add_dn_entry(subj, c"O", "MacNeutron Virtual Platform")
            && add_dn_entry(subj, c"CN", "MacNeutron Virtual TPM Root CA")
            && unsafe { X509_set_issuer_name(ca_cert.0, subj) == 1 }
            && unsafe { X509_set_pubkey(ca_cert.0, ca_key.0) == 1 }
            && add_ext(
                ca_cert.0,
                ca_cert.0,
                NID_BASIC_CONSTRAINTS,
                c"critical,CA:TRUE,pathlen:0",
            )
            && add_ext(
                ca_cert.0,
                ca_cert.0,
                NID_KEY_USAGE,
                c"critical,keyCertSign,cRLSign",
            )
            && add_ext(ca_cert.0, ca_cert.0, NID_SUBJECT_KEY_IDENTIFIER, c"hash")
            && unsafe { X509_sign(ca_cert.0, ca_key.0, EVP_sha256()) > 0 };
        if !ok {
            return None;
        }
        Some((ca_key, ca_cert))
    }

    fn create_ek_cert(
        ca_key: *mut EvpPkey,
        ca_cert: *mut X509,
        ek_pubkey: *mut EvpPkey,
        key_usage: &CStr,
    ) -> Option<Vec<u8>> {
        // SAFETY: `X509_new` allocates a new X509 object freed by `OsslOwned`.
        let cert = OsslOwned::new(unsafe { X509_new() }, X509_free)?;
        // SAFETY: `cert.0` and `ca_cert` are valid `X509*`.
        let subj = unsafe { X509_get_subject_name(cert.0) };
        let issuer = unsafe { X509_get_subject_name(ca_cert) };
        if subj.is_null() || issuer.is_null() {
            return None;
        }
        // SAFETY: `cert.0`, `ca_cert`, `ca_key`, and `ek_pubkey` are valid OpenSSL objects.
        let ok = unsafe { X509_set_version(cert.0, X509_VERSION_3) == 1 }
            && set_random_serial(cert.0)
            && set_validity(cert.0, 10)
            && add_dn_entry(subj, c"O", "MacNeutron Virtual Platform")
            && add_dn_entry(subj, c"CN", "MacNeutron Virtual TPM EK")
            && unsafe { X509_set_issuer_name(cert.0, issuer) == 1 }
            && unsafe { X509_set_pubkey(cert.0, ek_pubkey) == 1 }
            && add_ext(cert.0, ca_cert, NID_BASIC_CONSTRAINTS, c"critical,CA:FALSE")
            && add_ext(cert.0, ca_cert, NID_KEY_USAGE, key_usage)
            && add_ext(cert.0, ca_cert, NID_EXT_KEY_USAGE, c"2.23.133.8.1")
            && add_ext(cert.0, ca_cert, NID_SUBJECT_KEY_IDENTIFIER, c"hash")
            && add_ext(cert.0, ca_cert, NID_AUTHORITY_KEY_IDENTIFIER, c"keyid")
            && unsafe { X509_sign(cert.0, ca_key, EVP_sha256()) > 0 };
        if !ok {
            return None;
        }
        encode_x509_der(cert.0)
    }

    // ---- Virtual TPM Root CA sealed persistence ----

    fn load_ca(dir: &str, key: &[u8; 32]) -> Result<Option<CaPair>, ()> {
        let bytes = match unseal(dir, key, "ca") {
            Ok(bytes) => bytes,
            Err(UnsealError::Missing) => return Ok(None),
            Err(UnsealError::DecryptOrFormat | UnsealError::Io) => {
                eprintln!("mn-tpm: couldn't read vTPM Root CA");
                return Err(());
            }
        };
        let blob = SecretBuf(bytes);
        if blob.0.len() < 4 {
            eprintln!("mn-tpm: malformed vTPM Root CA");
            return Err(());
        }
        let key_len = u32::from_be_bytes([blob.0[0], blob.0[1], blob.0[2], blob.0[3]]) as usize;
        if key_len == 0 || 4usize.checked_add(key_len).is_none_or(|end| end >= blob.0.len()) {
            eprintln!("mn-tpm: malformed vTPM Root CA length");
            return Err(());
        }
        let pkcs8_der = &blob.0[4..4 + key_len];
        let cert_der = &blob.0[4 + key_len..];
        let Some(pkey) = decode_pkcs8_der(pkcs8_der) else {
            eprintln!("mn-tpm: couldn't decode vTPM Root CA key");
            return Err(());
        };
        let Some(cert) = decode_x509_der(cert_der) else {
            eprintln!("mn-tpm: couldn't decode vTPM Root CA cert");
            return Err(());
        };
        // SAFETY: `cert.0` and `pkey.0` are valid OpenSSL objects.
        if unsafe { X509_verify(cert.0, pkey.0) } != 1 {
            eprintln!("mn-tpm: vTPM Root CA key/cert mismatch");
            return Err(());
        }
        Ok(Some((pkey, cert)))
    }

    fn store_ca(
        dir: &str,
        key: &[u8; 32],
        pkey: *const EvpPkey,
        cert: *const X509,
    ) -> Result<(), ()> {
        let Some(pkcs8_der) = encode_pkcs8_der(pkey) else {
            return Err(());
        };
        let Some(cert_der) = encode_x509_der(cert) else {
            return Err(());
        };
        let Ok(key_len) = u32::try_from(pkcs8_der.0.len()) else {
            return Err(());
        };
        let mut plain = SecretBuf(Vec::with_capacity(4 + pkcs8_der.0.len() + cert_der.len()));
        plain.0.extend_from_slice(&key_len.to_be_bytes());
        plain.0.extend_from_slice(&pkcs8_der.0);
        plain.0.extend_from_slice(&cert_der);

        let plain_len = plain.0.len();
        let mut iv = [0u8; GCM_IV_LEN];
        fill_random(&mut iv);
        let mut tag = [0u8; GCM_TAG_LEN];
        let mut sealed = vec![0u8; plain_len + SEAL_OVERHEAD];
        sealed[..GCM_IV_LEN].copy_from_slice(&iv);
        let ok = gcm(
            true,
            key,
            "ca",
            &plain.0,
            &mut sealed[GCM_IV_LEN..GCM_IV_LEN + plain_len],
            &iv,
            &mut tag,
        ) && {
            sealed[GCM_IV_LEN + plain_len..].copy_from_slice(&tag);
            write_file(dir, "ca", &sealed)
        };
        if !ok {
            eprintln!("mn-tpm: couldn't save vTPM Root CA");
            return Err(());
        }
        Ok(())
    }

    fn load_or_create_ca(dir: &str, key: &[u8; 32]) -> Result<CaPair, ()> {
        if let Some(ca) = load_ca(dir, key)? {
            return Ok(ca);
        }
        let Some((pkey, cert)) = create_root_ca() else {
            eprintln!("mn-tpm: couldn't generate vTPM Root CA");
            return Err(());
        };
        store_ca(dir, key, pkey.0, cert.0)?;
        Ok((pkey, cert))
    }

    // ---- In-process TCG EK certificate provisioning ----

    const TPM_ST_NO_SESSIONS: u16 = 0x8001;
    const TPM_ST_SESSIONS: u16 = 0x8002;
    const TPM_CC_NV_UNDEFINE_SPACE: u32 = 0x0000_0122;
    const TPM_CC_NV_DEFINE_SPACE: u32 = 0x0000_012A;
    const TPM_CC_CREATE_PRIMARY: u32 = 0x0000_0131;
    const TPM_CC_NV_WRITE: u32 = 0x0000_0137;
    const TPM_CC_STARTUP: u32 = 0x0000_0144;
    const TPM_CC_SHUTDOWN: u32 = 0x0000_0145;
    const TPM_CC_FLUSH_CONTEXT: u32 = 0x0000_0165;
    const TPM_CC_NV_READ_PUBLIC: u32 = 0x0000_0169;
    const TPM_RC_INITIALIZE: u32 = 0x0000_0100;
    const TPM_RS_PW: u32 = 0x4000_0009;
    const TPM_RH_ENDORSEMENT: u32 = 0x4000_000B;
    const TPM_RH_PLATFORM: u32 = 0x4000_000C;
    const TPM_ALG_RSA: u16 = 0x0001;
    const TPM_ALG_SHA256: u16 = 0x000B;
    const TPM_ALG_AES: u16 = 0x0006;
    const TPM_ALG_NULL: u16 = 0x0010;
    const TPM_ALG_ECC: u16 = 0x0023;
    const TPM_ALG_CFB: u16 = 0x0043;
    const TPM_ECC_NIST_P256: u16 = 0x0003;

    const NV_INDEX_EK_CERT_RSA: u32 = 0x01c0_0002;
    const NV_INDEX_EK_CERT_ECC: u32 = 0x01c0_000a;
    // TCG TPM 2.0 Part 2 Table 204 (TPMA_NV), verified against libtpms TpmTypes.h:
    // PPWRITE (1<<0) | PPREAD (1<<16) | OWNERREAD (1<<17) | AUTHREAD (1<<18) | NO_DA (1<<25) | PLATFORMCREATE (1<<30)
    const TPMA_NV_PPWRITE: u32 = 1 << 0;
    const TPMA_NV_PPREAD: u32 = 1 << 16;
    const TPMA_NV_OWNERREAD: u32 = 1 << 17;
    const TPMA_NV_AUTHREAD: u32 = 1 << 18;
    const TPMA_NV_NO_DA: u32 = 1 << 25;
    const TPMA_NV_WRITTEN: u32 = 1 << 29;
    const TPMA_NV_PLATFORMCREATE: u32 = 1 << 30;
    const EK_CERT_NV_ATTRS: u32 = TPMA_NV_PLATFORMCREATE
        | TPMA_NV_PPWRITE
        | TPMA_NV_PPREAD
        | TPMA_NV_OWNERREAD
        | TPMA_NV_AUTHREAD
        | TPMA_NV_NO_DA;

    const EK_OBJECT_ATTRIBUTES: u32 = 0x0003_0072;
    const EK_AUTH_POLICY: [u8; 32] = [
        0x83, 0x71, 0x97, 0x67, 0x44, 0x84, 0xB3, 0xF8, 0x1A, 0x90, 0xCC, 0x8D, 0x46, 0xA5, 0xD7,
        0x24, 0xFD, 0x52, 0xD7, 0x6E, 0x06, 0x52, 0x0B, 0x64, 0xF2, 0xA1, 0xDA, 0x1B, 0x33, 0x14,
        0x69, 0xAA,
    ];

    struct TpmCursor<'a>(&'a [u8]);

    impl<'a> TpmCursor<'a> {
        fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], ()> {
            if self.0.len() < n {
                return Err(());
            }
            let (head, tail) = self.0.split_at(n);
            self.0 = tail;
            Ok(head)
        }

        fn read_u16(&mut self) -> Result<u16, ()> {
            let b = self.read_bytes(2)?;
            Ok(u16::from_be_bytes([b[0], b[1]]))
        }

        fn read_u32(&mut self) -> Result<u32, ()> {
            let b = self.read_bytes(4)?;
            Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        }

        fn read_tpm2b(&mut self) -> Result<&'a [u8], ()> {
            let len = self.read_u16()? as usize;
            self.read_bytes(len)
        }
    }

    fn push_pw_session(buf: &mut Vec<u8>) {
        buf.extend_from_slice(&9u32.to_be_bytes()); // authorizationSize
        buf.extend_from_slice(&TPM_RS_PW.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes()); // nonce
        buf.push(0); // sessionAttributes
        buf.extend_from_slice(&0u16.to_be_bytes()); // hmac
    }

    fn finish_tpm_cmd(buf: &mut [u8]) {
        let len = buf.len() as u32;
        buf[2..6].copy_from_slice(&len.to_be_bytes());
    }

    fn process_tpm(op: &mut ExecBuf, cmd: &[u8]) -> Result<(u32, Vec<u8>), ()> {
        if cmd.len() > TPM_COMMAND_MAX {
            return Err(());
        }
        let mut command = [0u8; TPM_COMMAND_MAX];
        command[..cmd.len()].copy_from_slice(cmd);
        lock_state().locality = 0;

        let mut n: u32 = 0;
        let mut buf = op.resp_buf;
        let mut size = op.resp_cap;
        // SAFETY: Caller holds `TPM_OP`; `command` and output pointers are valid.
        let rc = unsafe {
            TPMLIB_Process(
                &mut buf,
                &mut n,
                &mut size,
                command.as_mut_ptr(),
                cmd.len() as u32,
            )
        };
        op.resp_buf = buf;
        op.resp_cap = size;

        let n_usize = n as usize;
        if rc != TPM_SUCCESS || n_usize < 10 || buf.is_null() {
            return Err(());
        }
        // SAFETY: `buf` is valid for `n_usize` bytes as returned by `TPMLIB_Process`.
        let resp = unsafe { std::slice::from_raw_parts(buf, n_usize) }.to_vec();
        let resp_rc = u32::from_be_bytes([resp[6], resp[7], resp[8], resp[9]]);
        Ok((resp_rc, resp))
    }

    fn tpm_startup_clear(op: &mut ExecBuf) -> Result<(), ()> {
        let mut cmd = Vec::with_capacity(12);
        cmd.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_STARTUP.to_be_bytes());
        cmd.extend_from_slice(&0u16.to_be_bytes()); // TPM_SU_CLEAR
        finish_tpm_cmd(&mut cmd);
        let (rc, _) = process_tpm(op, &cmd)?;
        if rc == TPM_SUCCESS || rc == TPM_RC_INITIALIZE {
            Ok(())
        } else {
            Err(())
        }
    }

    fn tpm_shutdown_clear(op: &mut ExecBuf) -> Result<(), ()> {
        let mut cmd = Vec::with_capacity(12);
        cmd.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_SHUTDOWN.to_be_bytes());
        cmd.extend_from_slice(&0u16.to_be_bytes()); // TPM_SU_CLEAR
        finish_tpm_cmd(&mut cmd);
        let (rc, _) = process_tpm(op, &cmd)?;
        if rc == TPM_SUCCESS {
            Ok(())
        } else {
            Err(())
        }
    }

    fn nv_read_public(op: &mut ExecBuf, nv_index: u32) -> Result<Option<u32>, ()> {
        let mut cmd = Vec::with_capacity(14);
        cmd.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_NV_READ_PUBLIC.to_be_bytes());
        cmd.extend_from_slice(&nv_index.to_be_bytes());
        finish_tpm_cmd(&mut cmd);
        let (rc, resp) = process_tpm(op, &cmd)?;
        if rc != TPM_SUCCESS {
            return Ok(None);
        }
        let mut cur = TpmCursor(&resp[10..]);
        let nv_pub = cur.read_tpm2b()?;
        let mut pub_cur = TpmCursor(nv_pub);
        let _idx = pub_cur.read_u32()?;
        let _name_alg = pub_cur.read_u16()?;
        let attrs = pub_cur.read_u32()?;
        Ok(Some(attrs))
    }

    fn nv_undefine_space(op: &mut ExecBuf, nv_index: u32) -> Result<(), ()> {
        let mut cmd = Vec::with_capacity(32);
        cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_NV_UNDEFINE_SPACE.to_be_bytes());
        cmd.extend_from_slice(&TPM_RH_PLATFORM.to_be_bytes());
        cmd.extend_from_slice(&nv_index.to_be_bytes());
        push_pw_session(&mut cmd);
        finish_tpm_cmd(&mut cmd);
        let (rc, _) = process_tpm(op, &cmd)?;
        if rc == TPM_SUCCESS {
            Ok(())
        } else {
            Err(())
        }
    }

    fn nv_define_space(op: &mut ExecBuf, nv_index: u32, data_size: u16) -> Result<(), ()> {
        let mut pub_info = Vec::with_capacity(14);
        pub_info.extend_from_slice(&nv_index.to_be_bytes());
        pub_info.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        pub_info.extend_from_slice(&EK_CERT_NV_ATTRS.to_be_bytes());
        pub_info.extend_from_slice(&0u16.to_be_bytes()); // empty authPolicy
        pub_info.extend_from_slice(&data_size.to_be_bytes());

        let mut cmd = Vec::with_capacity(64);
        cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_NV_DEFINE_SPACE.to_be_bytes());
        cmd.extend_from_slice(&TPM_RH_PLATFORM.to_be_bytes());
        push_pw_session(&mut cmd);
        cmd.extend_from_slice(&0u16.to_be_bytes()); // empty auth
        cmd.extend_from_slice(&(pub_info.len() as u16).to_be_bytes());
        cmd.extend_from_slice(&pub_info);
        finish_tpm_cmd(&mut cmd);
        let (rc, _) = process_tpm(op, &cmd)?;
        if rc == TPM_SUCCESS {
            Ok(())
        } else {
            Err(())
        }
    }

    fn nv_write_all(op: &mut ExecBuf, nv_index: u32, data: &[u8]) -> Result<(), ()> {
        let mut offset: usize = 0;
        for chunk in data.chunks(512) {
            let Ok(off_u16) = u16::try_from(offset) else {
                return Err(());
            };
            let mut cmd = Vec::with_capacity(36 + chunk.len());
            cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
            cmd.extend_from_slice(&0u32.to_be_bytes());
            cmd.extend_from_slice(&TPM_CC_NV_WRITE.to_be_bytes());
            cmd.extend_from_slice(&TPM_RH_PLATFORM.to_be_bytes());
            cmd.extend_from_slice(&nv_index.to_be_bytes());
            push_pw_session(&mut cmd);
            cmd.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
            cmd.extend_from_slice(chunk);
            cmd.extend_from_slice(&off_u16.to_be_bytes());
            finish_tpm_cmd(&mut cmd);
            let (rc, _) = process_tpm(op, &cmd)?;
            if rc != TPM_SUCCESS {
                return Err(());
            }
            offset += chunk.len();
        }
        Ok(())
    }

    fn flush_context(op: &mut ExecBuf, handle: u32) {
        let mut cmd = Vec::with_capacity(14);
        cmd.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_FLUSH_CONTEXT.to_be_bytes());
        cmd.extend_from_slice(&handle.to_be_bytes());
        finish_tpm_cmd(&mut cmd);
        let _ = process_tpm(op, &cmd);
    }

    #[derive(Clone, Copy)]
    enum EkKind {
        Rsa2048,
        EccP256,
    }

    enum EkPublic {
        Rsa { modulus: Vec<u8>, exponent: u32 },
        Ecc { x: [u8; 32], y: [u8; 32] },
    }

    fn build_create_primary_ek(kind: EkKind) -> Vec<u8> {
        let mut tpmt = Vec::with_capacity(320);
        match kind {
            EkKind::Rsa2048 => tpmt.extend_from_slice(&TPM_ALG_RSA.to_be_bytes()),
            EkKind::EccP256 => tpmt.extend_from_slice(&TPM_ALG_ECC.to_be_bytes()),
        }
        tpmt.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        tpmt.extend_from_slice(&EK_OBJECT_ATTRIBUTES.to_be_bytes());
        tpmt.extend_from_slice(&(EK_AUTH_POLICY.len() as u16).to_be_bytes());
        tpmt.extend_from_slice(&EK_AUTH_POLICY);
        // symmetric: AES-128-CFB
        tpmt.extend_from_slice(&TPM_ALG_AES.to_be_bytes());
        tpmt.extend_from_slice(&128u16.to_be_bytes());
        tpmt.extend_from_slice(&TPM_ALG_CFB.to_be_bytes());
        // scheme: TPM_ALG_NULL
        tpmt.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
        match kind {
            EkKind::Rsa2048 => {
                tpmt.extend_from_slice(&2048u16.to_be_bytes());
                tpmt.extend_from_slice(&0u32.to_be_bytes()); // exponent 0 => 65537
                tpmt.extend_from_slice(&256u16.to_be_bytes());
                tpmt.resize(tpmt.len() + 256, 0);
            }
            EkKind::EccP256 => {
                tpmt.extend_from_slice(&TPM_ECC_NIST_P256.to_be_bytes());
                tpmt.extend_from_slice(&TPM_ALG_NULL.to_be_bytes()); // kdf
                tpmt.extend_from_slice(&32u16.to_be_bytes());
                tpmt.resize(tpmt.len() + 32, 0);
                tpmt.extend_from_slice(&32u16.to_be_bytes());
                tpmt.resize(tpmt.len() + 32, 0);
            }
        }

        let mut cmd = Vec::with_capacity(64 + tpmt.len());
        cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_CREATE_PRIMARY.to_be_bytes());
        cmd.extend_from_slice(&TPM_RH_ENDORSEMENT.to_be_bytes());
        push_pw_session(&mut cmd);
        // inSensitive: empty userAuth + empty data
        cmd.extend_from_slice(&4u16.to_be_bytes());
        cmd.extend_from_slice(&0u16.to_be_bytes());
        cmd.extend_from_slice(&0u16.to_be_bytes());
        // inPublic
        cmd.extend_from_slice(&(tpmt.len() as u16).to_be_bytes());
        cmd.extend_from_slice(&tpmt);
        // outsideInfo, creationPCR
        cmd.extend_from_slice(&0u16.to_be_bytes());
        cmd.extend_from_slice(&0u32.to_be_bytes());
        finish_tpm_cmd(&mut cmd);
        cmd
    }

    fn parse_ek_public_from_response(resp: &[u8], kind: EkKind) -> Result<(u32, EkPublic), ()> {
        let mut cur = TpmCursor(resp);
        let tag = cur.read_u16()?;
        let _size = cur.read_u32()?;
        let rc = cur.read_u32()?;
        if tag != TPM_ST_SESSIONS || rc != TPM_SUCCESS {
            return Err(());
        }
        let handle = cur.read_u32()?;
        let res = (|| -> Result<EkPublic, ()> {
            let _param_size = cur.read_u32()?;
            let out_pub = cur.read_tpm2b()?;
            let mut pub_cur = TpmCursor(out_pub);
            let alg = pub_cur.read_u16()?;
            let _name_alg = pub_cur.read_u16()?;
            let _obj_attrs = pub_cur.read_u32()?;
            let _auth_policy = pub_cur.read_tpm2b()?;
            let sym_alg = pub_cur.read_u16()?;
            if sym_alg != TPM_ALG_NULL {
                let _key_bits = pub_cur.read_u16()?;
                let _mode = pub_cur.read_u16()?;
            }
            let scheme = pub_cur.read_u16()?;
            if scheme != TPM_ALG_NULL {
                return Err(());
            }
            match (kind, alg) {
                (EkKind::Rsa2048, TPM_ALG_RSA) => {
                    let key_bits = pub_cur.read_u16()?;
                    if key_bits != 2048 {
                        return Err(());
                    }
                    let exponent = pub_cur.read_u32()?;
                    let modulus = pub_cur.read_tpm2b()?;
                    if modulus.len() != 256 {
                        return Err(());
                    }
                    Ok(EkPublic::Rsa {
                        modulus: modulus.to_vec(),
                        exponent,
                    })
                }
                (EkKind::EccP256, TPM_ALG_ECC) => {
                    let curve = pub_cur.read_u16()?;
                    let kdf = pub_cur.read_u16()?;
                    if curve != TPM_ECC_NIST_P256 || kdf != TPM_ALG_NULL {
                        return Err(());
                    }
                    let xb = pub_cur.read_tpm2b()?;
                    let yb = pub_cur.read_tpm2b()?;
                    if xb.len() > 32 || yb.len() > 32 {
                        return Err(());
                    }
                    let mut x = [0u8; 32];
                    let mut y = [0u8; 32];
                    x[32 - xb.len()..].copy_from_slice(xb);
                    y[32 - yb.len()..].copy_from_slice(yb);
                    Ok(EkPublic::Ecc { x, y })
                }
                _ => Err(()),
            }
        })();
        match res {
            Ok(pk) => Ok((handle, pk)),
            Err(()) => Err(()),
        }
    }

    fn create_ek_public(op: &mut ExecBuf, kind: EkKind) -> Result<EkPublic, ()> {
        let cmd = build_create_primary_ek(kind);
        let (rc, resp) = process_tpm(op, &cmd)?;
        if rc != TPM_SUCCESS {
            return Err(());
        }
        let handle = if resp.len() >= 14 {
            Some(u32::from_be_bytes([resp[10], resp[11], resp[12], resp[13]]))
        } else {
            None
        };
        let parsed = parse_ek_public_from_response(&resp, kind);
        if let Some(h) = handle {
            flush_context(op, h);
        }
        parsed.map(|(_, pk)| pk)
    }

    fn provision_ek_index(
        op: &mut ExecBuf,
        ca_key: *mut EvpPkey,
        ca_cert: *mut X509,
        nv_index: u32,
        kind: EkKind,
        existing_attrs: Option<u32>,
    ) -> Result<(), ()> {
        if let Some(attrs) = existing_attrs {
            if (attrs & TPMA_NV_WRITTEN) != 0 {
                return Ok(());
            }
            nv_undefine_space(op, nv_index)?;
        }
        let ek_pub = create_ek_public(op, kind)?;
        let (pkey, usage): (OsslOwned<EvpPkey>, &CStr) = match &ek_pub {
            EkPublic::Rsa { modulus, exponent } => (
                build_rsa_pubkey(modulus, *exponent).ok_or(())?,
                c"critical,keyEncipherment",
            ),
            EkPublic::Ecc { x, y } => (
                build_ec_p256_pubkey(x, y).ok_or(())?,
                c"critical,keyAgreement",
            ),
        };
        let cert_der = create_ek_cert(ca_key, ca_cert, pkey.0, usage).ok_or(())?;
        let data_size = u16::try_from(cert_der.len()).map_err(|_| ())?;
        nv_define_space(op, nv_index, data_size)?;
        nv_write_all(op, nv_index, &cert_der)
    }

    fn init_libtpms() -> bool {
        // SAFETY: `CALLBACKS` and `PROFILE` are `'static`; caller holds `TPM_OP`.
        unsafe {
            TPMLIB_ChooseTPMVersion(TPMLIB_TPM_VERSION_2) == TPM_SUCCESS
                && TPMLIB_RegisterCallbacks(&CALLBACKS) == TPM_SUCCESS
                && TPMLIB_SetProfile(PROFILE.as_ptr()) == TPM_SUCCESS
                && TPMLIB_MainInit() == TPM_SUCCESS
        }
    }

    fn ensure_ek_certificates(op: &mut ExecBuf) -> bool {
        if tpm_startup_clear(op).is_err() {
            return false;
        }
        let Ok(rsa_attrs) = nv_read_public(op, NV_INDEX_EK_CERT_RSA) else {
            return false;
        };
        let Ok(ecc_attrs) = nv_read_public(op, NV_INDEX_EK_CERT_ECC) else {
            return false;
        };
        let rsa_written = rsa_attrs.is_some_and(|a| (a & TPMA_NV_WRITTEN) != 0);
        let ecc_written = ecc_attrs.is_some_and(|a| (a & TPMA_NV_WRITTEN) != 0);

        if !rsa_written || !ecc_written {
            let (dir, key) = {
                let st = lock_state();
                (st.dir.clone(), st.key)
            };
            let Ok((ca_key, ca_cert)) = load_or_create_ca(&dir, &key) else {
                return false;
            };
            if provision_ek_index(
                op,
                ca_key.0,
                ca_cert.0,
                NV_INDEX_EK_CERT_RSA,
                EkKind::Rsa2048,
                rsa_attrs,
            )
            .is_err()
                || provision_ek_index(
                    op,
                    ca_key.0,
                    ca_cert.0,
                    NV_INDEX_EK_CERT_ECC,
                    EkKind::EccP256,
                    ecc_attrs,
                )
                .is_err()
            {
                return false;
            }
        }

        if tpm_shutdown_clear(op).is_err() {
            return false;
        }
        // Reset libtpms so `g_initialized` is FALSE for the guest's `TPM2_Startup(TPM_SU_CLEAR)`.
        // SAFETY: Caller holds `TPM_OP`.
        unsafe { TPMLIB_Terminate() };
        init_libtpms()
    }

    pub fn start(dir: &CStr) -> i32 {
        let Ok(dir_str) = dir.to_str() else {
            return -1;
        };
        let mut op = lock_op();
        let open_rc = {
            let mut state = lock_state();
            open_state(&mut state, dir_str)
        };
        if open_rc == 0 {
            if init_libtpms() {
                if ensure_ek_certificates(&mut op) {
                    return 0;
                }
                eprintln!("mn-tpm: couldn't provision EK certificates");
            } else {
                eprintln!("mn-tpm: libtpms didn't start");
            }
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
        const TPMLIB_STATE_PERMANENT: c_int = 1;
        const TEST_SERVICE: &str = "MacNeutron vTPM test";
        const NID_COMMON_NAME: c_int = 13;
        const NID_ORGANIZATION_NAME: c_int = 17;
        const TPM_CC_NV_READ: u32 = 0x0000_014E;
        const TPM_RH_OWNER: u32 = 0x4000_0001;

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
            fn X509_get0_pubkey(x: *const X509) -> *mut EvpPkey;
            fn X509_get_ext_d2i(
                x: *const X509,
                nid: c_int,
                crit: *mut c_int,
                idx: *mut c_int,
            ) -> *mut c_void;
            fn X509_NAME_get_text_by_NID(
                name: *const X509Name,
                nid: c_int,
                buf: *mut c_char,
                len: c_int,
            ) -> c_int;
            fn X509_check_ca(x: *mut X509) -> c_int;
            fn EVP_PKEY_eq(a: *const EvpPkey, b: *const EvpPkey) -> c_int;
            fn OPENSSL_sk_num(st: *const c_void) -> c_int;
            fn OPENSSL_sk_value(st: *const c_void, i: c_int) -> *const c_void;
            fn EXTENDED_KEY_USAGE_free(eku: *mut c_void);
            fn OBJ_obj2txt(
                buf: *mut c_char,
                buf_len: c_int,
                a: *const c_void,
                no_name: c_int,
            ) -> c_int;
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

        fn exec_tpm_cmd(cmd: &[u8]) -> Result<(u32, Vec<u8>), String> {
            let mut r = [0u8; TPM_COMMAND_MAX];
            let n = run_cmd(cmd, &mut r);
            if n < 10 {
                return Err(format!("TPM command returned {} bytes", n));
            }
            let rc = resp_rc(&r[..n]);
            Ok((rc, r[..n].to_vec()))
        }

        fn guest_startup_clear() -> Result<(), String> {
            const STARTUP: [u8; 12] = [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x44, 0, 0];
            let (rc, _) = exec_tpm_cmd(&STARTUP)?;
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("Startup(CLEAR) failed: 0x{:x}", rc))
            }
        }

        fn guest_nv_read_all(nv_index: u32) -> Result<(u32, Vec<u8>), String> {
            let mut pub_cmd = Vec::with_capacity(14);
            pub_cmd.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
            pub_cmd.extend_from_slice(&14u32.to_be_bytes());
            pub_cmd.extend_from_slice(&TPM_CC_NV_READ_PUBLIC.to_be_bytes());
            pub_cmd.extend_from_slice(&nv_index.to_be_bytes());
            let (rc, pub_resp) = exec_tpm_cmd(&pub_cmd)?;
            if rc != 0 {
                return Err(format!("NV_ReadPublic(0x{:08x}) rc=0x{:x}", nv_index, rc));
            }
            let mut cur = TpmCursor(&pub_resp[10..]);
            let nv_pub = cur.read_tpm2b().map_err(|_| "bad nvPublic".to_string())?;
            let mut pcur = TpmCursor(nv_pub);
            let idx = pcur.read_u32().map_err(|_| "bad idx".to_string())?;
            assert_eq!(idx, nv_index);
            let _name_alg = pcur.read_u16().map_err(|_| "bad nameAlg".to_string())?;
            let attrs = pcur.read_u32().map_err(|_| "bad attrs".to_string())?;
            let _policy = pcur.read_tpm2b().map_err(|_| "bad policy".to_string())?;
            let data_size = pcur.read_u16().map_err(|_| "bad dataSize".to_string())? as usize;

            let mut out = Vec::with_capacity(data_size);
            while out.len() < data_size {
                let chunk = std::cmp::min(256, data_size - out.len()) as u16;
                let off = out.len() as u16;
                let mut cmd = Vec::with_capacity(35);
                cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
                cmd.extend_from_slice(&0u32.to_be_bytes());
                cmd.extend_from_slice(&TPM_CC_NV_READ.to_be_bytes());
                cmd.extend_from_slice(&TPM_RH_OWNER.to_be_bytes());
                cmd.extend_from_slice(&nv_index.to_be_bytes());
                push_pw_session(&mut cmd);
                cmd.extend_from_slice(&chunk.to_be_bytes());
                cmd.extend_from_slice(&off.to_be_bytes());
                finish_tpm_cmd(&mut cmd);
                let (rrc, rresp) = exec_tpm_cmd(&cmd)?;
                if rrc != 0 {
                    return Err(format!("NV_Read(0x{:08x}) rc=0x{:x}", nv_index, rrc));
                }
                let mut rcur = TpmCursor(&rresp[14..]);
                let bytes = rcur.read_tpm2b().map_err(|_| "bad NV_Read data".to_string())?;
                out.extend_from_slice(bytes);
            }
            Ok((attrs, out))
        }

        fn guest_create_ek_pubkey(kind: EkKind) -> OsslOwned<EvpPkey> {
            let cmd = build_create_primary_ek(kind);
            let (rc, resp) = exec_tpm_cmd(&cmd).expect("CreatePrimary EK");
            assert_eq!(rc, 0, "CreatePrimary EK rc=0x{:x}", rc);
            let (handle, ek_pub) =
                parse_ek_public_from_response(&resp, kind).expect("parse EK public");
            let mut flush = Vec::with_capacity(14);
            flush.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
            flush.extend_from_slice(&14u32.to_be_bytes());
            flush.extend_from_slice(&TPM_CC_FLUSH_CONTEXT.to_be_bytes());
            flush.extend_from_slice(&handle.to_be_bytes());
            let (frc, _) = exec_tpm_cmd(&flush).expect("FlushContext EK");
            assert_eq!(frc, 0);
            match ek_pub {
                EkPublic::Rsa { modulus, exponent } => {
                    build_rsa_pubkey(&modulus, exponent).expect("build RSA EVP_PKEY")
                }
                EkPublic::Ecc { x, y } => {
                    build_ec_p256_pubkey(&x, &y).expect("build ECC EVP_PKEY")
                }
            }
        }

        fn x509_name_nid(name: *const X509Name, nid: c_int) -> String {
            let mut buf = [0u8; 256];
            // SAFETY: `name` is valid and `buf` has 256 writable bytes.
            let n = unsafe {
                X509_NAME_get_text_by_NID(name, nid, buf.as_mut_ptr().cast(), buf.len() as c_int)
            };
            assert!(n >= 0, "missing X509 name NID {}", nid);
            String::from_utf8_lossy(&buf[..n as usize]).into_owned()
        }

        fn x509_has_eku_oid(cert: *const X509, target_oid: &str) -> bool {
            // SAFETY: `cert` is a valid `X509*`.
            let eku = unsafe {
                X509_get_ext_d2i(
                    cert,
                    NID_EXT_KEY_USAGE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if eku.is_null() {
                return false;
            }
            let _guard = OsslOwned::new(eku, EXTENDED_KEY_USAGE_free);
            // SAFETY: `eku` is a `STACK_OF(ASN1_OBJECT)`.
            let count = unsafe { OPENSSL_sk_num(eku) };
            for i in 0..count {
                // SAFETY: `i` is in `0..count`.
                let obj = unsafe { OPENSSL_sk_value(eku, i) };
                if obj.is_null() {
                    continue;
                }
                let mut buf = [0u8; 128];
                // SAFETY: `obj` is an `ASN1_OBJECT*`, `buf` has 128 writable bytes.
                let n = unsafe { OBJ_obj2txt(buf.as_mut_ptr().cast(), buf.len() as c_int, obj, 1) };
                if n > 0 && &buf[..n as usize] == target_oid.as_bytes() {
                    return true;
                }
            }
            false
        }

        #[test]
        fn ek_certificates_provisioned_and_stable() {
            let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = mkdtemp("mn-tpm-ek");
            let kc = &MEM_TEST_KEYCHAIN;
            let _guard = TestGuard {
                dir: dir.clone(),
                toast_dir: None,
                kc,
            };
            let c_dir = CString::new(dir.as_os_str().as_bytes()).unwrap();

            clear_keys(kc, TEST_SERVICE);
            {
                let mut st = lock_state();
                st.service = TEST_SERVICE;
                st.keychain = kc;
            }

            // 1. Fresh TPM provisions RSA + ECC EK certs and leaves Startup(CLEAR) ready for guest.
            assert_eq!(start(&c_dir), 0, "fresh start failed");
            guest_startup_clear().expect("guest Startup(CLEAR) after fresh start");

            let (rsa_attrs, rsa_der) =
                guest_nv_read_all(NV_INDEX_EK_CERT_RSA).expect("read RSA EK cert");
            let (ecc_attrs, ecc_der) =
                guest_nv_read_all(NV_INDEX_EK_CERT_ECC).expect("read ECC EK cert");
            assert_eq!(rsa_attrs, EK_CERT_NV_ATTRS | TPMA_NV_WRITTEN);
            assert_eq!(ecc_attrs, EK_CERT_NV_ATTRS | TPMA_NV_WRITTEN);

            let (ca_dir, ca_key_bytes) = {
                let st = lock_state();
                (st.dir.clone(), st.key)
            };
            let (ca_key, ca_cert) = load_ca(&ca_dir, &ca_key_bytes)
                .expect("load_ca")
                .expect("CA missing from TPM state");
            // SAFETY: `ca_cert.0` and `ca_key.0` are valid OpenSSL objects.
            let ca_pubkey = unsafe { X509_get0_pubkey(ca_cert.0) };
            assert!(!ca_pubkey.is_null());
            // SAFETY: `ca_cert.0` is valid.
            assert!(unsafe { X509_check_ca(ca_cert.0) } >= 1, "CA cert not CA");
            // SAFETY: `ca_cert.0` and `ca_key.0` are valid.
            assert_eq!(unsafe { X509_verify(ca_cert.0, ca_key.0) }, 1);
            // SAFETY: `ca_cert.0` is valid.
            let ca_subj = unsafe { X509_get_subject_name(ca_cert.0) };
            assert_eq!(
                x509_name_nid(ca_subj, NID_ORGANIZATION_NAME),
                "MacNeutron Virtual Platform"
            );
            assert_eq!(
                x509_name_nid(ca_subj, NID_COMMON_NAME),
                "MacNeutron Virtual TPM Root CA"
            );

            let tpm_rsa_pub = guest_create_ek_pubkey(EkKind::Rsa2048);
            let tpm_ecc_pub = guest_create_ek_pubkey(EkKind::EccP256);

            for (der, expected_pub) in [(&rsa_der, tpm_rsa_pub.0), (&ecc_der, tpm_ecc_pub.0)] {
                let cert = decode_x509_der(der).expect("d2i_X509 EK cert");
                // SAFETY: `cert.0` and `ca_pubkey` are valid OpenSSL objects.
                assert_eq!(
                    unsafe { X509_verify(cert.0, ca_pubkey) },
                    1,
                    "EK cert signature verify failed"
                );
                // SAFETY: `cert.0` is valid.
                assert_eq!(unsafe { X509_check_ca(cert.0) }, 0, "EK cert must be CA:FALSE");
                // SAFETY: `cert.0` is valid.
                let subj = unsafe { X509_get_subject_name(cert.0) };
                assert_eq!(
                    x509_name_nid(subj, NID_ORGANIZATION_NAME),
                    "MacNeutron Virtual Platform"
                );
                assert_eq!(
                    x509_name_nid(subj, NID_COMMON_NAME),
                    "MacNeutron Virtual TPM EK"
                );
                assert!(
                    x509_has_eku_oid(cert.0, "2.23.133.8.1"),
                    "missing TCG EK EKU 2.23.133.8.1"
                );
                // SAFETY: `cert.0` is valid.
                let cert_pub = unsafe { X509_get0_pubkey(cert.0) };
                assert!(!cert_pub.is_null());
                // SAFETY: `cert_pub` and `expected_pub` are valid `EVP_PKEY*`.
                assert_eq!(
                    unsafe { EVP_PKEY_eq(cert_pub, expected_pub) },
                    1,
                    "EK cert pubkey does not match TPM2_CreatePrimary(TPM_RH_ENDORSEMENT)"
                );
            }
            stop();

            // 2. Restart preserves exact EK certificate bytes without re-issuing.
            assert_eq!(start(&c_dir), 0, "restart failed");
            guest_startup_clear().expect("guest Startup(CLEAR) after restart");
            let (_, rsa_der_2) =
                guest_nv_read_all(NV_INDEX_EK_CERT_RSA).expect("read RSA EK cert on restart");
            let (_, ecc_der_2) =
                guest_nv_read_all(NV_INDEX_EK_CERT_ECC).expect("read ECC EK cert on restart");
            assert_eq!(rsa_der, rsa_der_2, "RSA EK cert changed across restart");
            assert_eq!(ecc_der, ecc_der_2, "ECC EK cert changed across restart");

            // 3. If one index is missing, restart provisions only the missing index while preserving the other.
            let mut undef = Vec::with_capacity(32);
            undef.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
            undef.extend_from_slice(&0u32.to_be_bytes());
            undef.extend_from_slice(&TPM_CC_NV_UNDEFINE_SPACE.to_be_bytes());
            undef.extend_from_slice(&TPM_RH_PLATFORM.to_be_bytes());
            undef.extend_from_slice(&NV_INDEX_EK_CERT_ECC.to_be_bytes());
            push_pw_session(&mut undef);
            finish_tpm_cmd(&mut undef);
            let (urc, _) = exec_tpm_cmd(&undef).expect("undefine ECC EK cert");
            assert_eq!(urc, 0);
            stop();

            assert_eq!(start(&c_dir), 0, "restart after undefine failed");
            guest_startup_clear().expect("guest Startup(CLEAR) after partial re-provision");
            let (_, rsa_der_3) =
                guest_nv_read_all(NV_INDEX_EK_CERT_RSA).expect("read RSA EK cert after partial");
            let (_, ecc_der_3) =
                guest_nv_read_all(NV_INDEX_EK_CERT_ECC).expect("read ECC EK cert after partial");
            assert_eq!(rsa_der, rsa_der_3, "existing RSA EK cert was overwritten");
            let ecc_cert_3 = decode_x509_der(&ecc_der_3).expect("re-provisioned ECC cert");
            // SAFETY: `ecc_cert_3.0` and `ca_pubkey` are valid.
            assert_eq!(unsafe { X509_verify(ecc_cert_3.0, ca_pubkey) }, 1);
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
