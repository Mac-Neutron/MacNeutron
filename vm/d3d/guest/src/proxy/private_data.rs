//! Unified root-object `GetPrivateData` / `SetPrivateData` / `SetPrivateDataInterface` / `SetName`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use super::registry::{hold_root, release_obj};
use super::{
    cb_com_addref, cb_com_release, MnGuid, MnProxy, SendPtr, DEBUG_NAME_GUID, DXGI_ERROR_MORE_DATA,
    DXGI_ERROR_NOT_FOUND, E_INVALIDARG, S_FALSE, S_OK,
};

pub(crate) struct MnPdataEntry {
    pub guid: MnGuid,
    pub is_iface: bool,
    pub data: Vec<u8>,
    pub iface: SendPtr<c_void>,
}

/// Implements `GetPrivateData` across all D3D/DXGI proxy interfaces on the root `MnObj`.
///
/// # Safety
/// `this` must be a valid `MnProxy`. `guid` and `size` must be readable/writable if non-null;
/// if `data` is non-null, it must be writable for `*size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_get_private_data(
    this: *mut MnProxy,
    guid: *const c_void,
    size: *mut u32,
    data: *mut c_void,
) -> i32 {
    if this.is_null() || guid.is_null() || size.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `guid` points to a 16-byte `GUID`.
    let target = unsafe { ptr::read_unaligned(guid.cast::<MnGuid>()) };
    // SAFETY: [Category 3/4 — Dereference] `size` is non-null and readable.
    let cap = unsafe { *size };
    // SAFETY: [Category 3/4 — Dereference] `this` is a valid `MnProxy`.
    let root = unsafe { hold_root(this) };

    let mut hr = DXGI_ERROR_NOT_FOUND;
    let mut needed = 0u32;
    let mut iface_to_addref: Option<SendPtr<c_void>> = None;
    {
        // SAFETY: [Category 3/4 — Dereference] `root` is live with incremented refcount.
        let guard = unsafe { (*root).inner.lock().unwrap_or_else(|e| e.into_inner()) };
        for entry in &guard.private_data {
            if entry.guid != target {
                continue;
            }
            needed = if entry.is_iface {
                size_of::<*mut c_void>() as u32
            } else {
                u32::try_from(entry.data.len()).unwrap_or(u32::MAX)
            };
            if data.is_null() {
                hr = S_OK;
            } else if cap < needed {
                hr = DXGI_ERROR_MORE_DATA;
            } else {
                if entry.is_iface {
                    iface_to_addref = Some(entry.iface);
                } else if needed > 0 {
                    // SAFETY: [Category 3/10 — Copy] Caller guarantees `data` is writable for `cap >= needed` bytes.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            entry.data.as_ptr(),
                            data.cast::<u8>(),
                            needed as usize,
                        );
                    }
                }
                hr = S_OK;
            }
            break;
        }
    }

    if let Some(SendPtr(iface_ptr)) = iface_to_addref {
        cb_com_addref(iface_ptr);
        // SAFETY: [Category 3/6 — Dereference] `data` is writable for `size_of::<*mut c_void>()`.
        unsafe { ptr::write_unaligned(data.cast::<*mut c_void>(), iface_ptr) };
    }

    // SAFETY: [Category 3/4 — Dereference] Balance `hold_root`.
    unsafe { release_obj(root) };
    // SAFETY: [Category 3/6 — Dereference] `size` is writable.
    unsafe { *size = needed };
    hr
}

/// Implements `SetPrivateData` across all D3D/DXGI proxy interfaces on the root `MnObj`.
///
/// # Safety
/// `this` must be a valid `MnProxy`. If `guid` is non-null, it must point to 16 readable bytes.
/// If `data` is non-null, it must be readable for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_private_data(
    this: *mut MnProxy,
    guid: *const c_void,
    size: u32,
    data: *const c_void,
) -> i32 {
    if this.is_null() || guid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `guid` points to a 16-byte `GUID`.
    let target = unsafe { ptr::read_unaligned(guid.cast::<MnGuid>()) };
    // SAFETY: [Category 3/4 — Dereference] `this` is a valid `MnProxy`.
    let root = unsafe { hold_root(this) };

    if data.is_null() {
        let mut erased = false;
        let mut old: *mut c_void = ptr::null_mut();
        {
            // SAFETY: [Category 3/4 — Dereference] `root` is live with incremented refcount.
            let mut guard = unsafe { (*root).inner.lock().unwrap_or_else(|e| e.into_inner()) };
            if let Some(pos) = guard.private_data.iter().position(|e| e.guid == target) {
                let removed = guard.private_data.remove(pos);
                if removed.is_iface {
                    old = removed.iface.0;
                }
                erased = true;
            }
        }
        cb_com_release(old);
        // SAFETY: [Category 3/4 — Dereference] Balance `hold_root`.
        unsafe { release_obj(root) };
        return if erased { S_OK } else { S_FALSE };
    }

    // SAFETY: [Category 3/10 — Bounds] Caller guarantees `data` is readable for `size` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec();
    let mut old: *mut c_void = ptr::null_mut();
    {
        // SAFETY: [Category 3/4 — Dereference] `root` is live with incremented refcount.
        let mut guard = unsafe { (*root).inner.lock().unwrap_or_else(|e| e.into_inner()) };
        if let Some(entry) = guard.private_data.iter_mut().find(|e| e.guid == target) {
            if entry.is_iface {
                old = entry.iface.0;
            }
            entry.is_iface = false;
            entry.iface = SendPtr(ptr::null_mut());
            entry.data = bytes;
        } else {
            guard.private_data.push(MnPdataEntry {
                guid: target,
                is_iface: false,
                data: bytes,
                iface: SendPtr(ptr::null_mut()),
            });
        }
    }
    cb_com_release(old);
    // SAFETY: [Category 3/4 — Dereference] Balance `hold_root`.
    unsafe { release_obj(root) };
    S_OK
}

/// Implements `SetPrivateDataInterface` across all D3D/DXGI proxy interfaces on the root `MnObj`.
///
/// # Safety
/// `this` must be a valid `MnProxy`. If `guid` is non-null, it must point to 16 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_private_data_interface(
    this: *mut MnProxy,
    guid: *const c_void,
    unknown: *const c_void,
) -> i32 {
    if this.is_null() || guid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: [Category 3/4 — Dereference] `guid` points to a 16-byte `GUID`.
    let target = unsafe { ptr::read_unaligned(guid.cast::<MnGuid>()) };
    // SAFETY: [Category 3/4 — Dereference] `this` is a valid `MnProxy`.
    let root = unsafe { hold_root(this) };

    let unk = unknown.cast_mut();
    cb_com_addref(unk);

    let mut old: *mut c_void = ptr::null_mut();
    {
        // SAFETY: [Category 3/4 — Dereference] `root` is live with incremented refcount.
        let mut guard = unsafe { (*root).inner.lock().unwrap_or_else(|e| e.into_inner()) };
        if let Some(entry) = guard.private_data.iter_mut().find(|e| e.guid == target) {
            if entry.is_iface {
                old = entry.iface.0;
            }
            entry.is_iface = true;
            entry.data.clear();
            entry.iface = SendPtr(unk);
        } else {
            guard.private_data.push(MnPdataEntry {
                guid: target,
                is_iface: true,
                data: Vec::new(),
                iface: SendPtr(unk),
            });
        }
    }
    cb_com_release(old);
    // SAFETY: [Category 3/4 — Dereference] Balance `hold_root`.
    unsafe { release_obj(root) };
    S_OK
}

/// Implements `ID3D12Object::SetName` for UTF-16 (`WCHAR`) names via `WKPDID_D3DDebugObjectNameW`.
///
/// # Safety
/// `this` must be a valid `MnProxy`. If `name` is non-null, it must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_set_name_w(this: *mut MnProxy, name: *const u16) -> i32 {
    if name.is_null() {
        // SAFETY: [Category 8 — FFI] `DEBUG_NAME_GUID` is static; null data erases private data.
        return unsafe {
            mn_proxy_set_private_data(this, (&raw const DEBUG_NAME_GUID).cast(), 0, ptr::null())
        };
    }
    let mut len = 0usize;
    // SAFETY: [Category 10 — Bounds] Caller guarantees `name` is NUL-terminated.
    while unsafe { *name.add(len) } != 0 {
        len += 1;
    }
    let bytes = u32::try_from((len + 1).saturating_mul(2)).unwrap_or(u32::MAX);
    // SAFETY: [Category 8 — FFI] `name` has `len + 1` UTF-16 code units = `bytes` bytes.
    unsafe {
        mn_proxy_set_private_data(
            this,
            (&raw const DEBUG_NAME_GUID).cast(),
            bytes,
            name.cast(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::registry::mn_proxy_out;
    use crate::proxy::registry::mn_proxy_query_interface;
    use crate::proxy::registry::mn_proxy_release;
    use crate::proxy::registry::test_helpers::*;
    use crate::proxy::test_lock;
    use core::sync::atomic::Ordering;

    #[test]
    fn private_data_bytes_interface_and_set_name_roundtrip_on_root() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = (1 << 0) | (1 << 3);
        ifaces[4] = 1 << 3;
        let root_px =
            unsafe { mn_proxy_out(400, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        // Query companion so we can verify root sharing between companion and root.
        let mut comp_void: *mut c_void = ptr::null_mut();
        assert_eq!(
            unsafe {
                mn_proxy_query_interface(
                    root_px,
                    (&raw const IID_COMPANION).cast(),
                    &raw mut comp_void,
                )
            },
            S_OK
        );
        let comp_px = comp_void.cast::<MnProxy>();

        // Set UTF-16 name via companion, read back via root.
        let name: [u16; 5] = [b'T' as u16, b'e' as u16, b's' as u16, b't' as u16, 0];
        assert_eq!(unsafe { mn_proxy_set_name_w(comp_px, name.as_ptr()) }, S_OK);

        let mut sz = 0u32;
        assert_eq!(
            unsafe {
                mn_proxy_get_private_data(
                    root_px,
                    (&raw const DEBUG_NAME_GUID).cast(),
                    &raw mut sz,
                    ptr::null_mut(),
                )
            },
            S_OK
        );
        assert_eq!(sz, 10);

        // Insufficient buffer returns DXGI_ERROR_MORE_DATA and writes needed size.
        let mut small = [0u8; 4];
        let mut small_sz = 4u32;
        assert_eq!(
            unsafe {
                mn_proxy_get_private_data(
                    root_px,
                    (&raw const DEBUG_NAME_GUID).cast(),
                    &raw mut small_sz,
                    small.as_mut_ptr().cast(),
                )
            },
            DXGI_ERROR_MORE_DATA
        );
        assert_eq!(small_sz, 10);

        let mut got_name = [0u16; 5];
        let mut got_sz = 10u32;
        assert_eq!(
            unsafe {
                mn_proxy_get_private_data(
                    root_px,
                    (&raw const DEBUG_NAME_GUID).cast(),
                    &raw mut got_sz,
                    got_name.as_mut_ptr().cast(),
                )
            },
            S_OK
        );
        assert_eq!(got_name, name);

        // Store an interface pointer, verify AddRef on set & get, and Release on overwrite & clear.
        let custom_guid = MnGuid {
            data1: 0xDEAD_BEEF,
            ..MnGuid::default()
        };
        let dummy_iface = 0xCAFE_BABEusize as *mut c_void;
        assert_eq!(
            unsafe {
                mn_proxy_set_private_data_interface(
                    root_px,
                    (&raw const custom_guid).cast(),
                    dummy_iface,
                )
            },
            S_OK
        );
        assert_eq!(COM_ADDREF_COUNT.load(Ordering::Relaxed), 1);

        let mut out_iface: *mut c_void = ptr::null_mut();
        let mut ptr_sz = size_of::<*mut c_void>() as u32;
        assert_eq!(
            unsafe {
                mn_proxy_get_private_data(
                    comp_px,
                    (&raw const custom_guid).cast(),
                    &raw mut ptr_sz,
                    (&raw mut out_iface).cast(),
                )
            },
            S_OK
        );
        assert_eq!(out_iface, dummy_iface);
        assert_eq!(COM_ADDREF_COUNT.load(Ordering::Relaxed), 2);

        // Overwrite with ANSI bytes releases previous COM interface outside locks.
        let ansi = b"hello\0";
        assert_eq!(
            unsafe {
                mn_proxy_set_private_data(
                    root_px,
                    (&raw const custom_guid).cast(),
                    ansi.len() as u32,
                    ansi.as_ptr().cast(),
                )
            },
            S_OK
        );
        assert_eq!(COM_RELEASE_COUNT.load(Ordering::Relaxed), 1);

        // Erase with null data: S_OK first time, S_FALSE second time.
        assert_eq!(
            unsafe {
                mn_proxy_set_private_data(root_px, (&raw const custom_guid).cast(), 0, ptr::null())
            },
            S_OK
        );
        assert_eq!(
            unsafe {
                mn_proxy_set_private_data(root_px, (&raw const custom_guid).cast(), 0, ptr::null())
            },
            S_FALSE
        );
        assert_eq!(
            unsafe {
                mn_proxy_get_private_data(
                    root_px,
                    (&raw const custom_guid).cast(),
                    &raw mut ptr_sz,
                    ptr::null_mut(),
                )
            },
            DXGI_ERROR_NOT_FOUND
        );

        // Store another interface and verify teardown releases it on final object Release.
        assert_eq!(
            unsafe {
                mn_proxy_set_private_data_interface(
                    root_px,
                    (&raw const custom_guid).cast(),
                    dummy_iface,
                )
            },
            S_OK
        );
        unsafe {
            mn_proxy_release(comp_px);
            assert_eq!(mn_proxy_release(root_px), 0);
        }
        assert_eq!(COM_RELEASE_COUNT.load(Ordering::Relaxed), 2);
        assert_eq!(LOCK_CHECK_FAILED.load(Ordering::Relaxed), 0);
    }
}
