//! Intra-process shared fence handles for `CreateSharedHandle` / `OpenSharedHandle`
//! (`d3d12_shared_fence.hpp`).

use core::ffi::c_void;
use core::mem::transmute;
use core::ptr;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::win32::{handle_count, CloseHandle, CreateEventW};
use super::{MnGuid, SendPtr, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, S_OK};

#[cfg(windows)]
use super::win32::{DuplicateHandle, GetCurrentProcess, DUPLICATE_SAME_ACCESS};
#[cfg(not(windows))]
use super::win32::win32_ref;

const D3D12_FENCE_FLAG_SHARED: u32 = 0x1;
const D3D12_FENCE_FLAG_SHARED_CROSS_ADAPTER: u32 = 0x2;

static IID_ID3D12_FENCE1: MnGuid = MnGuid {
    data1: 0x4336_85fe,
    data2: 0xe22b,
    data3: 0x4ca0,
    data4: [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
};

#[derive(Clone, Copy)]
struct SharedFenceEntry {
    ours: SendPtr<c_void>,
    fence: SendPtr<c_void>,
}

static SHARED_FENCES: OnceLock<Mutex<HashMap<usize, SharedFenceEntry>>> = OnceLock::new();

#[inline]
fn shared_fences() -> &'static Mutex<HashMap<usize, SharedFenceEntry>> {
    SHARED_FENCES.get_or_init(|| Mutex::new(HashMap::new()))
}

#[inline]
unsafe fn com_query(obj: *mut c_void, iid: *const MnGuid, out: *mut *mut c_void) -> i32 {
    let vtbl = unsafe { *obj.cast::<*const *const c_void>() };
    let qi: unsafe extern "system" fn(*mut c_void, *const MnGuid, *mut *mut c_void) -> i32 =
        unsafe { transmute(*vtbl.add(0)) };
    unsafe { qi(obj, iid, out) }
}

#[inline]
unsafe fn com_release(obj: *mut c_void) {
    let vtbl = unsafe { *obj.cast::<*const *const c_void>() };
    let rel: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { transmute(*vtbl.add(2)) };
    unsafe { rel(obj) };
}

#[inline]
unsafe fn fence1_creation_flags(fence: *mut c_void) -> u32 {
    let vtbl = unsafe { *fence.cast::<*const *const c_void>() };
    // `ID3D12Fence1::GetCreationFlags` is COM vtable slot 11.
    let get_flags: unsafe extern "system" fn(*mut c_void) -> u32 =
        unsafe { transmute(*vtbl.add(11)) };
    unsafe { get_flags(fence) }
}

unsafe fn sweep(map: &mut HashMap<usize, SharedFenceEntry>) {
    map.retain(|_, entry| {
        if unsafe { handle_count(entry.ours.0) } > 1 {
            true
        } else {
            unsafe {
                CloseHandle(entry.ours.0);
                com_release(entry.fence.0);
            }
            false
        }
    });
}

/// Implements `ID3D12Device::CreateSharedHandle` for `ID3D12Fence1` objects.
///
/// # Safety
/// `object` and `handle` must follow `CreateSharedHandle` COM pointer contracts.
pub unsafe fn share_fence(
    object: *mut c_void,
    name: *const c_void,
    handle: *mut *mut c_void,
) -> i32 {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *handle = ptr::null_mut() };
    if object.is_null() {
        return E_INVALIDARG;
    }
    let mut fence = ptr::null_mut();
    if !name.is_null() || unsafe { com_query(object, &raw const IID_ID3D12_FENCE1, &raw mut fence) } < 0
        || fence.is_null()
    {
        return E_NOTIMPL;
    }
    let flags = unsafe { fence1_creation_flags(fence) };
    if (flags & (D3D12_FENCE_FLAG_SHARED | D3D12_FENCE_FLAG_SHARED_CROSS_ADAPTER)) == 0 {
        unsafe { com_release(fence) };
        return E_INVALIDARG;
    }
    let h = unsafe { CreateEventW(ptr::null_mut(), 1, 0, ptr::null()) };
    if h.is_null() {
        unsafe { com_release(fence) };
        return E_OUTOFMEMORY;
    }
    #[cfg(windows)]
    let ours = {
        let mut dup = ptr::null_mut();
        let proc_h = unsafe { GetCurrentProcess() };
        if unsafe { DuplicateHandle(proc_h, h, proc_h, &raw mut dup, 0, 0, DUPLICATE_SAME_ACCESS) }
            == 0
        {
            unsafe {
                CloseHandle(h);
                com_release(fence);
            }
            return E_OUTOFMEMORY;
        }
        dup
    };
    #[cfg(not(windows))]
    let ours = {
        unsafe { win32_ref(h) };
        h
    };
    let mut map = shared_fences().lock().unwrap_or_else(|e| e.into_inner());
    unsafe { sweep(&mut map) };
    map.insert(
        h as usize,
        SharedFenceEntry {
            ours: SendPtr(ours),
            fence: SendPtr(fence),
        },
    );
    unsafe { *handle = h };
    S_OK
}

/// Implements `ID3D12Device::OpenSharedHandle` for handles previously created by [`share_fence`].
///
/// # Safety
/// `riid` must point to 16 readable bytes and `object` (if non-null) must be writable.
pub unsafe fn open_shared_fence(
    handle: *mut c_void,
    riid: *const MnGuid,
    object: *mut *mut c_void,
) -> i32 {
    if !object.is_null() {
        unsafe { *object = ptr::null_mut() };
    }
    let mut map = shared_fences().lock().unwrap_or_else(|e| e.into_inner());
    unsafe { sweep(&mut map) };
    match map.get(&(handle as usize)) {
        None => E_INVALIDARG,
        Some(&entry) => unsafe { com_query(entry.fence.0, riid, object) },
    }
}
