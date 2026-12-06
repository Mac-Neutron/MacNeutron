//! Wine Unix-lib entry point and registry replay against Wine's `ntdll.so`.

use std::ffi::{c_char, c_void};
use std::mem::{offset_of, size_of, size_of_val};
use std::ptr;

use crate::client::mn_client_init;
use crate::reg::{format_user_sid, resolve_registry_path};
use crate::vsock::mn_vsock_connect;

const TOKEN_USER_CLASS: u32 = 1;
const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const KEY_ALL_ACCESS: u32 = 0x000f_003f;
const SID_MAX_SUB_AUTHORITIES: usize = 15;
const SECURITY_MAX_SID_SIZE: usize =
    size_of::<Sid>() - size_of::<u32>() + SID_MAX_SUB_AUTHORITIES * size_of::<u32>();
const SID_BUF_WORDS: usize =
    (size_of::<TokenUser>() + SECURITY_MAX_SID_SIZE).div_ceil(size_of::<usize>());

/// Wine `UNICODE_STRING` (`-DWINE_UNIX_LIB`).
#[repr(C)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *mut u16,
}

/// Wine `OBJECT_ATTRIBUTES` (`-DWINE_UNIX_LIB`).
#[repr(C)]
pub struct ObjectAttributes {
    pub length: u32,
    pub root_directory: *mut c_void,
    pub object_name: *const UnicodeString,
    pub attributes: u32,
    pub security_descriptor: *mut c_void,
    pub security_quality_of_service: *mut c_void,
}

/// Wine `SID_IDENTIFIER_AUTHORITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SidIdentifierAuthority {
    pub value: [u8; 6],
}

/// Wine `SID` (`-DWINE_UNIX_LIB`).
#[repr(C)]
pub struct Sid {
    pub revision: u8,
    pub sub_authority_count: u8,
    pub identifier_authority: SidIdentifierAuthority,
    pub sub_authority: [u32; 1],
}

/// Wine `SID_AND_ATTRIBUTES`.
#[repr(C)]
pub struct SidAndAttributes {
    pub sid: *mut c_void,
    pub attributes: u32,
}

/// Wine `TOKEN_USER`.
#[repr(C)]
pub struct TokenUser {
    pub user: SidAndAttributes,
}

unsafe extern "C" {
    fn NtQueryInformationToken(
        token: *mut c_void,
        class: u32,
        info: *mut c_void,
        length: u32,
        retlen: *mut u32,
    ) -> u32;
    fn ntdll_umbstowcs(src: *const c_char, srclen: u32, dst: *mut u16, dstlen: u32) -> u32;
    fn NtCreateKey(
        retkey: *mut *mut c_void,
        access: u32,
        attr: *const ObjectAttributes,
        title_index: u32,
        class: *const UnicodeString,
        options: u32,
        disposition: *mut u32,
    ) -> u32;
    fn NtSetValueKey(
        key: *mut c_void,
        name: *const UnicodeString,
        title_index: u32,
        rtype: u32,
        data: *const c_void,
        data_size: u32,
    ) -> u32;
    fn NtClose(key: *mut c_void) -> u32;
}

fn user_prefix() -> Option<String> {
    let mut sid_data = [0usize; SID_BUF_WORDS];
    let buf_bytes = size_of_val(&sid_data);
    let mut len = u32::try_from(buf_bytes).ok()?;
    let eff_token = ptr::without_provenance_mut(!5usize);

    // SAFETY: `sid_data` is aligned to `usize` and writable for `len` bytes; `len` is a valid stack `u32`.
    let status = unsafe {
        NtQueryInformationToken(
            eff_token,
            TOKEN_USER_CLASS,
            sid_data.as_mut_ptr().cast(),
            len,
            &raw mut len,
        )
    };
    if status != 0 {
        return None;
    }

    let base = sid_data.as_ptr().addr();
    // SAFETY: `NtQueryInformationToken` succeeded and initialized `TokenUser` at the start of `sid_data`.
    let token_user = unsafe { &*sid_data.as_ptr().cast::<TokenUser>() };
    let sid_ptr = token_user.user.sid.cast::<Sid>();
    let sid_addr = sid_ptr.addr();
    let sid_offset = sid_addr.checked_sub(base)?;
    if sid_offset.checked_add(offset_of!(Sid, sub_authority))? > buf_bytes {
        return None;
    }

    // SAFETY: `sid_offset + offset_of!(Sid, sub_authority) <= buf_bytes`, so the `Sid` header fields are in bounds.
    let (revision, raw_count, id_auth) = unsafe {
        (
            (*sid_ptr).revision,
            (*sid_ptr).sub_authority_count,
            (*sid_ptr).identifier_authority.value,
        )
    };
    let sub_count = usize::from(raw_count).min(SID_MAX_SUB_AUTHORITIES);
    let subs_bytes = sub_count.checked_mul(size_of::<u32>())?;
    if sid_offset
        .checked_add(offset_of!(Sid, sub_authority))?
        .checked_add(subs_bytes)?
        > buf_bytes
    {
        return None;
    }

    // SAFETY: `sub_authority` start + `sub_count` `u32` elements were bounds-checked against `buf_bytes`.
    let subs = if sub_count == 0 {
        &[]
    } else {
        unsafe {
            let subs_ptr = ptr::addr_of!((*sid_ptr).sub_authority).cast::<u32>();
            std::slice::from_raw_parts(subs_ptr, sub_count)
        }
    };
    Some(format_user_sid(revision, id_auth, subs))
}

unsafe extern "C" fn replay(
    _ctx: *mut c_void,
    rtype: u32,
    key: *const c_char,
    key_len: usize,
    name: *const c_char,
    name_len: usize,
    data: *const c_void,
    data_len: usize,
) {
    let key_bytes = if key_len == 0 || key.is_null() {
        &[]
    } else {
        // SAFETY: Caller guarantees `key` is readable for `key_len` bytes.
        unsafe { std::slice::from_raw_parts(key.cast::<u8>(), key_len) }
    };
    let Some(path) = resolve_registry_path(key_bytes, user_prefix) else {
        return;
    };

    let Ok(path_len_u32) = u32::try_from(path.len()) else {
        return;
    };
    let mut wpath = [0u16; 2048];
    // SAFETY: `path` has `path_len_u32` bytes and `wpath` has 2047 UTF-16 code units before trailing NUL.
    let wl =
        unsafe { ntdll_umbstowcs(path.as_ptr().cast(), path_len_u32, wpath.as_mut_ptr(), 2047) }
            .min(2047);

    let mut wname = [0u16; 512];
    let nl = if name_len == 0 || name.is_null() {
        0
    } else {
        let Ok(name_len_u32) = u32::try_from(name_len) else {
            return;
        };
        // SAFETY: Caller guarantees `name` is readable for `name_len` bytes; `wname` has 511 code units before NUL.
        unsafe { ntdll_umbstowcs(name, name_len_u32, wname.as_mut_ptr(), 511) }.min(511)
    };

    let Ok(wl_bytes) = u16::try_from(wl * 2) else {
        return;
    };
    let Ok(nl_bytes) = u16::try_from(nl * 2) else {
        return;
    };
    let key_u = UnicodeString {
        length: wl_bytes,
        maximum_length: wl_bytes,
        buffer: wpath.as_mut_ptr(),
    };
    let name_u = UnicodeString {
        length: nl_bytes,
        maximum_length: nl_bytes,
        buffer: wname.as_mut_ptr(),
    };
    let Ok(attr_len) = u32::try_from(size_of::<ObjectAttributes>()) else {
        return;
    };
    let attr = ObjectAttributes {
        length: attr_len,
        root_directory: ptr::null_mut(),
        object_name: &raw const key_u,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: ptr::null_mut(),
        security_quality_of_service: ptr::null_mut(),
    };

    let mut hkey: *mut c_void = ptr::null_mut();
    // SAFETY: `hkey` and `attr` (pointing to valid `key_u`) are valid stack locals.
    let status = unsafe {
        NtCreateKey(
            &raw mut hkey,
            KEY_ALL_ACCESS,
            &raw const attr,
            0,
            ptr::null(),
            0,
            ptr::null_mut(),
        )
    };
    if status != 0 {
        eprintln!(
            "mn-steam: cannot create registry key {}",
            String::from_utf8_lossy(&path)
        );
        return;
    }

    if let Ok(data_len_u32) = u32::try_from(data_len) {
        // SAFETY: `hkey` is an open registry key handle, `name_u` is valid, and `data` is readable for `data_len` bytes.
        unsafe {
            NtSetValueKey(hkey, &raw const name_u, 0, rtype, data, data_len_u32);
        }
    }
    // SAFETY: `hkey` was opened by `NtCreateKey` above.
    unsafe {
        NtClose(hkey);
    }
}

/// Initializes the forwarding client with the vsock transport and Wine registry replay callback.
#[unsafe(no_mangle)]
pub extern "C" fn mn_steam_init() {
    let connect_fn: unsafe extern "C" fn() -> std::ffi::c_int = mn_vsock_connect;
    // SAFETY: `mn_vsock_connect` and `replay` are valid `extern "C"` callbacks for the process lifetime.
    unsafe {
        mn_client_init(Some(connect_fn), Some(replay), ptr::null_mut());
    }
}

/// ELF `.init_array` constructor entry that calls [`mn_steam_init`] when `lsteamclient.so` loads.
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".init_array")]
pub static MN_STEAM_INIT_ENTRY: extern "C" fn() = mn_steam_init;
