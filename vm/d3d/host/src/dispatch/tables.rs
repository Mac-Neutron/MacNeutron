//! Dynamic call/stub tables and native DXMT loader (`vm/d3d/host/dispatch.c`).

use core::ffi::{c_char, c_int, c_void, CStr};
#[cfg(not(test))]
use core::mem::transmute;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::ffi::CString;
use std::sync::{Mutex, MutexGuard, OnceLock};

use mn_metal_host::wm::invoke::mn_wm_d3d_release;
use mn_metal_host::wm::marshal::TableInvokeFn;
use mn_metal_host::wm::types::{
    MnWmCall, MN_HK_D3D, MN_SP_NONE, MN_WM_QUEUED, MN_WM_SYNC, WMF_HANDLE_IN, WMF_HANDLE_OUT,
};
#[cfg(not(test))]
use mn_metal_host::wm::types::{MN_WM_LOCAL, MN_WM_REFUSED};

#[cfg(not(test))]
use crate::memory::{mn_d3d_memory_hooks, MemoryHooksSetter};
#[cfg(not(test))]
use crate::types::MnD3dExport;
use crate::types::MN_D3D_FIRST;
#[cfg(not(test))]
use crate::window::mn_d3d_wsi_hooks;

#[cfg(not(test))]
extern "C" {
    static mn_d3d_calls: [MnWmCall; 0];
    static mn_d3d_calls_count: u32;
    static mn_d3d_arena_call: [u8; 0];
    static mut mn_d3d_stubs: [Option<TableInvokeFn>; 0];
    static mn_d3d_export_names: [MnD3dExport; 0];
    static mut mn_d3d_exports: [*mut c_void; 0];
    static mn_d3d_exports_count: u32;

    pub(super) fn mn_d3d_iface_of(iid: *const c_void) -> c_int;
    fn mn_d3d_install_fast_stubs(stubs: *mut Option<TableInvokeFn>);

    fn mn_d3d_map_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_buffer11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex1d11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex2d11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex3d11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex2d1_11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex3d1_11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_buffer10_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex1d10_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex2d10_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_tex3d10_stub(params: *mut c_void) -> u32;
    fn mn_d3d_update11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_update1_11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_update10_stub(params: *mut c_void) -> u32;
    fn mn_d3d_map11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_map10_buffer_stub(params: *mut c_void) -> u32;
    fn mn_d3d_map10_tex1d_stub(params: *mut c_void) -> u32;
    fn mn_d3d_map10_tex2d_stub(params: *mut c_void) -> u32;
    fn mn_d3d_map10_tex3d_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_fence_stub(params: *mut c_void) -> u32;
    fn mn_d3d_create_fence11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_context_signal_stub(params: *mut c_void) -> u32;
    fn mn_d3d_set_event11_stub(params: *mut c_void) -> u32;
    fn mn_d3d_flush1_stub(params: *mut c_void) -> u32;
    fn mn_d3d_get_pieces_stub(params: *mut c_void) -> u32;
    fn mn_d3d_fence_signal_stub(params: *mut c_void) -> u32;
    fn mn_d3d_queue_signal_stub(params: *mut c_void) -> u32;
    fn mn_d3d_set_event_stub(params: *mut c_void) -> u32;
    fn mn_d3d_set_event_multi_stub(params: *mut c_void) -> u32;
    fn mn_d3d_enqueue_resident_stub(params: *mut c_void) -> u32;
    fn mn_d3d_check_feature_stub(params: *mut c_void) -> u32;
    fn mn_d3d_adapter_desc_stub(params: *mut c_void) -> u32;
    fn mn_d3d_adapter_desc1_stub(params: *mut c_void) -> u32;
    fn mn_d3d_adapter_desc2_stub(params: *mut c_void) -> u32;
    fn mn_d3d_adapter_desc3_stub(params: *mut c_void) -> u32;
    fn mn_d3d_output_desc_stub(params: *mut c_void) -> u32;
    fn mn_d3d_output_desc1_stub(params: *mut c_void) -> u32;
}

/// Native winemetal `MTLD3DNotImplemented` function pointer, populated by `mn_d3d_load`.
#[cfg_attr(
    test,
    expect(non_upper_case_globals, reason = "C ABI exported symbol name")
)]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static mn_not_impl: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

pub(super) static D3D11_WAIT_IDLE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
pub(super) static DIR_PATH: Mutex<Option<CString>> = Mutex::new(None);
static TABLES: OnceLock<DispatchTables> = OnceLock::new();

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct FastCall {
    pub ok: bool,
    pub nfields: u8,
    pub offs: [u16; 4],
}

pub(super) struct DispatchTables {
    pub counts: Vec<AtomicU64>,
    pub slow: Vec<AtomicU64>,
    pub slowest_us: Vec<AtomicU64>,
    pub said: Vec<AtomicU64>,
    pub told: Vec<AtomicU64>,
    pub arena_create: Vec<bool>,
    pub queue_op_table: Vec<bool>,
    pub no_drain_others: Vec<bool>,
    pub has_handle_out: Vec<bool>,
    pub fast_d3d: Vec<FastCall>,
    pub present_ids: [u32; 2],
}

const ARENA_METHODS: &[&str] = &[
    "CreateCommittedResource",
    "CreateCommittedResource1",
    "CreateCommittedResource2",
    "CreateCommittedResource3",
    "CreatePlacedResource",
    "CreatePlacedResource1",
    "CreatePlacedResource2",
    "CreateReservedResource",
    "CreateReservedResource1",
    "CreateReservedResource2",
    "CreateHeap",
    "CreateHeap1",
    "OpenSharedHandle",
    "OpenSharedHandleByName",
    "OpenSharedResource",
    "OpenSharedResource1",
    "OpenSharedResourceByName",
    "CreateBuffer",
    "CreateTexture1D",
    "CreateTexture2D",
    "CreateTexture2D1",
    "CreateTexture3D",
    "CreateTexture3D1",
];

const QUEUE_OPS: &[&str] = &[
    "ID3D12CommandQueue::ExecuteCommandLists",
    "ID3D12CommandQueue::Signal",
    "ID3D12CommandQueue::Wait",
    "IDXGISwapChain::Present",
    "IDXGISwapChain1::Present1",
    "IDXGISwapChain::ResizeBuffers",
    "IDXGISwapChain3::ResizeBuffers1",
    "ID3D11DeviceContext::Flush",
    "ID3D11DeviceContext3::Flush1",
    "ID3D11DeviceContext4::Signal",
    "ID3D12Device3::EnqueueMakeResident",
];

const NO_DRAIN_OPS: &[&str] = &["ID3D12CommandQueue::Signal", "ID3D12CommandQueue::Wait"];

#[inline]
pub(super) fn lock_mu<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// # Safety
/// `p` must be null or point to a valid NUL-terminated static C string.
pub(super) unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `p` is a valid static NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    }
}

pub(super) fn calls_slice() -> &'static [MnWmCall] {
    #[cfg(not(test))]
    // SAFETY: Generated `mn_d3d_calls` has `mn_d3d_calls_count` static entries.
    unsafe {
        let count = mn_d3d_calls_count as usize;
        slice::from_raw_parts((&raw const mn_d3d_calls).cast::<MnWmCall>(), count)
    }
    #[cfg(test)]
    {
        super::tests::mock_calls_slice()
    }
}

fn arena_call_slice() -> &'static [u8] {
    #[cfg(not(test))]
    // SAFETY: Generated `mn_d3d_arena_call` has `mn_d3d_calls_count` static entries.
    unsafe {
        let count = mn_d3d_calls_count as usize;
        slice::from_raw_parts((&raw const mn_d3d_arena_call).cast::<u8>(), count)
    }
    #[cfg(test)]
    {
        super::tests::mock_arena_calls_slice()
    }
}

pub(super) fn stubs_ptr() -> *mut Option<TableInvokeFn> {
    #[cfg(not(test))]
    {
        (&raw mut mn_d3d_stubs).cast::<Option<TableInvokeFn>>()
    }
    #[cfg(test)]
    {
        super::tests::mock_stubs_ptr()
    }
}

impl DispatchTables {
    pub(super) fn build(calls: &[MnWmCall], arena_calls: &[u8]) -> Self {
        let n = calls.len();
        let words = n.div_ceil(64);
        let mut t = Self {
            counts: (0..n).map(|_| AtomicU64::new(0)).collect(),
            slow: (0..n).map(|_| AtomicU64::new(0)).collect(),
            slowest_us: (0..n).map(|_| AtomicU64::new(0)).collect(),
            said: (0..words).map(|_| AtomicU64::new(0)).collect(),
            told: (0..words).map(|_| AtomicU64::new(0)).collect(),
            arena_create: vec![false; n],
            queue_op_table: vec![false; n],
            no_drain_others: vec![false; n],
            has_handle_out: vec![false; n],
            fast_d3d: vec![FastCall::default(); n],
            present_ids: [0; 2],
        };

        for (i, call) in calls.iter().enumerate().skip(MN_D3D_FIRST as usize) {
            // SAFETY: `call.name` in generated/mock tables is null or a static C string.
            let name = unsafe { cstr_opt(call.name) };
            let meth = name.and_then(|s| s.split_once("::").map(|(_, m)| m));

            if name == Some("IDXGISwapChain::Present") {
                t.present_ids[0] = i as u32;
            } else if name == Some("IDXGISwapChain1::Present1") {
                t.present_ids[1] = i as u32;
            }

            if arena_calls.get(i).copied().unwrap_or(0) != 0
                || meth.is_some_and(|m| ARENA_METHODS.contains(&m))
            {
                t.arena_create[i] = true;
            }
            if name.is_some_and(|s| QUEUE_OPS.contains(&s)) {
                t.queue_op_table[i] = true;
            }
            if name.is_some_and(|s| NO_DRAIN_OPS.contains(&s)) {
                t.no_drain_others[i] = true;
            }

            let fields = if call.nfields > 0 && !call.fields.is_null() {
                // SAFETY: `call.fields` has `call.nfields` static descriptor entries.
                unsafe { slice::from_raw_parts(call.fields, call.nfields as usize) }
            } else {
                &[]
            };
            if fields.iter().any(|f| f.kind == WMF_HANDLE_OUT) {
                t.has_handle_out[i] = true;
            }

            if (call.mode == MN_WM_QUEUED || call.mode == MN_WM_SYNC)
                && call.special == MN_SP_NONE
                && call.params_size <= 64
                && !t.arena_create[i]
                && !t.has_handle_out[i]
                && i as u32 != t.present_ids[0]
                && i as u32 != t.present_ids[1]
                && call.nfields <= 4
                && fields.len() == call.nfields as usize
                && fields
                    .iter()
                    .all(|f| f.kind == WMF_HANDLE_IN && u32::from(f.hkind) == MN_HK_D3D.0)
            {
                let mut offs = [0u16; 4];
                for (j, f) in fields.iter().enumerate() {
                    offs[j] = f.offset;
                }
                t.fast_d3d[i] = FastCall {
                    ok: true,
                    nfields: call.nfields as u8,
                    offs,
                };
            }
        }
        t
    }
}

pub(super) fn ensure_tables() -> &'static DispatchTables {
    TABLES.get_or_init(|| DispatchTables::build(calls_slice(), arena_call_slice()))
}

#[cfg(not(test))]
fn dlerror_string() -> String {
    // SAFETY: `dlerror()` returns null or a thread-local C string describing the last dl error.
    let err = unsafe { libc::dlerror() };
    if err.is_null() {
        "unknown dlopen error".to_owned()
    } else {
        // SAFETY: `err` is non-null and NUL-terminated per POSIX `dlerror`.
        unsafe { CStr::from_ptr(err) }
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(not(test))]
fn refused_export(name: *const c_char, calls: &[MnWmCall]) -> bool {
    // SAFETY: `name` comes from static `mn_d3d_export_names`.
    let Some(want) = (unsafe { cstr_opt(name) }) else {
        return false;
    };
    calls.iter().any(|c| {
        // SAFETY: `c.name` is static C string or null.
        unsafe { cstr_opt(c.name) }
            .and_then(|s| s.strip_prefix("::"))
            .is_some_and(|rest| rest == want)
            && (c.mode == MN_WM_LOCAL || c.mode == MN_WM_REFUSED)
    })
}

#[cfg(not(test))]
fn resolve_own_stubs(
    calls: &[MnWmCall],
    stubs: *mut Option<TableInvokeFn>,
) -> Result<(), &'static str> {
    let own: [(&str, unsafe extern "C" fn(*mut c_void) -> u32); 37] = [
        ("ID3D12Resource::Map", mn_d3d_map_stub),
        ("ID3D11Device::CreateBuffer", mn_d3d_create_buffer11_stub),
        ("ID3D11Device::CreateTexture1D", mn_d3d_create_tex1d11_stub),
        ("ID3D11Device::CreateTexture2D", mn_d3d_create_tex2d11_stub),
        ("ID3D11Device::CreateTexture3D", mn_d3d_create_tex3d11_stub),
        (
            "ID3D11Device3::CreateTexture2D1",
            mn_d3d_create_tex2d1_11_stub,
        ),
        (
            "ID3D11Device3::CreateTexture3D1",
            mn_d3d_create_tex3d1_11_stub,
        ),
        ("ID3D10Device::CreateBuffer", mn_d3d_create_buffer10_stub),
        ("ID3D10Device::CreateTexture1D", mn_d3d_create_tex1d10_stub),
        ("ID3D10Device::CreateTexture2D", mn_d3d_create_tex2d10_stub),
        ("ID3D10Device::CreateTexture3D", mn_d3d_create_tex3d10_stub),
        (
            "ID3D11DeviceContext::UpdateSubresource",
            mn_d3d_update11_stub,
        ),
        (
            "ID3D11DeviceContext1::UpdateSubresource1",
            mn_d3d_update1_11_stub,
        ),
        ("ID3D10Device::UpdateSubresource", mn_d3d_update10_stub),
        ("ID3D11DeviceContext::Map", mn_d3d_map11_stub),
        ("ID3D10Buffer::Map", mn_d3d_map10_buffer_stub),
        ("ID3D10Texture1D::Map", mn_d3d_map10_tex1d_stub),
        ("ID3D10Texture2D::Map", mn_d3d_map10_tex2d_stub),
        ("ID3D10Texture3D::Map", mn_d3d_map10_tex3d_stub),
        ("ID3D12Device::CreateFence", mn_d3d_create_fence_stub),
        ("ID3D11Device5::CreateFence", mn_d3d_create_fence11_stub),
        ("ID3D11DeviceContext4::Signal", mn_d3d_context_signal_stub),
        ("ID3D11Fence::SetEventOnCompletion", mn_d3d_set_event11_stub),
        ("ID3D11DeviceContext3::Flush1", mn_d3d_flush1_stub),
        ("IMTLD3D11ContextExt2::GetPieces", mn_d3d_get_pieces_stub),
        ("ID3D12Fence::Signal", mn_d3d_fence_signal_stub),
        ("ID3D12CommandQueue::Signal", mn_d3d_queue_signal_stub),
        ("ID3D12Fence::SetEventOnCompletion", mn_d3d_set_event_stub),
        (
            "ID3D12Device1::SetEventOnMultipleFenceCompletion",
            mn_d3d_set_event_multi_stub,
        ),
        (
            "ID3D12Device3::EnqueueMakeResident",
            mn_d3d_enqueue_resident_stub,
        ),
        (
            "ID3D12Device::CheckFeatureSupport",
            mn_d3d_check_feature_stub,
        ),
        ("IDXGIAdapter::GetDesc", mn_d3d_adapter_desc_stub),
        ("IDXGIAdapter1::GetDesc1", mn_d3d_adapter_desc1_stub),
        ("IDXGIAdapter2::GetDesc2", mn_d3d_adapter_desc2_stub),
        ("IDXGIAdapter4::GetDesc3", mn_d3d_adapter_desc3_stub),
        ("IDXGIOutput::GetDesc", mn_d3d_output_desc_stub),
        ("IDXGIOutput6::GetDesc1", mn_d3d_output_desc1_stub),
    ];

    let mut matched = [false; 37];
    for (idx, call) in calls.iter().enumerate().skip(MN_D3D_FIRST as usize) {
        // SAFETY: `call.name` is a static C string or null.
        let Some(name) = (unsafe { cstr_opt(call.name) }) else {
            continue;
        };
        for (k, &(target, stub_fn)) in own.iter().enumerate() {
            if name == target {
                matched[k] = true;
                // SAFETY: `idx < calls.len()` and `stubs` points to `mn_d3d_stubs[calls.len()]`.
                unsafe { *stubs.add(idx) = Some(stub_fn) };
                break;
            }
        }
    }
    for (k, &ok) in matched.iter().enumerate() {
        if !ok {
            return Err(own[k].0);
        }
    }
    Ok(())
}

/// Sets the native DXMT dylib directory (`d3d12.dylib`, `dxgi.dylib`, `winemetal.dylib`, etc.).
///
/// # Safety
/// `d` must be null or a valid NUL-terminated C string path.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_set_dir(d: *const c_char) {
    let new_dir = if d.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `d` is a valid NUL-terminated C string.
        Some(unsafe { CStr::from_ptr(d) }.to_owned())
    };
    *lock_mu(&DIR_PATH) = new_dir;
    let _ = ensure_tables();
}

/// Loads native DXMT dylibs from `d`, resolves exports/hooks/own stubs, and enables D3D release.
///
/// # Safety
/// `d` must be a valid NUL-terminated C string directory path.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_load(d: *const c_char) -> c_int {
    let _ = ensure_tables();
    if d.is_null() {
        eprintln!("mn-d3d: error: native DXMT: null directory");
        return -1;
    }
    #[cfg(test)]
    {
        let _ = d;
        mn_wm_d3d_release.store(
            (super::release as *const ()).cast_mut().cast::<c_void>(),
            Ordering::Release,
        );
        0
    }
    #[cfg(not(test))]
    {
        // SAFETY: Caller guarantees `d` is a valid NUL-terminated C string.
        let dir_str = unsafe { CStr::from_ptr(d) }.to_string_lossy();
        let names = ["d3d12", "dxgi", "winemetal", "d3d11", "d3d10core"];
        let mut libs = [ptr::null_mut::<c_void>(); 5];
        for (i, name) in names.iter().enumerate() {
            let Ok(path) = CString::new(format!("{dir_str}/{name}.dylib")) else {
                eprintln!("mn-d3d: error: native DXMT: invalid path");
                return -1;
            };
            // SAFETY: `path` is NUL-terminated; `RTLD_NOW | RTLD_LOCAL` loads native DXMT locally.
            libs[i] = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if libs[i].is_null() {
                eprintln!("mn-d3d: error: native DXMT: {}", dlerror_string());
                return -1;
            }
        }

        let calls = calls_slice();
        // SAFETY: Generated export arrays have `mn_d3d_exports_count` entries.
        let exports_count = unsafe { mn_d3d_exports_count as usize };
        // SAFETY: `mn_d3d_export_names` has `exports_count` entries.
        let export_names = unsafe {
            slice::from_raw_parts(
                (&raw const mn_d3d_export_names).cast::<MnD3dExport>(),
                exports_count,
            )
        };
        let exports_ptr = (&raw mut mn_d3d_exports).cast::<*mut c_void>();
        for (k, exp) in export_names.iter().enumerate() {
            let mut lib = libs[1];
            // SAFETY: `exp.dll` is a static C string.
            if let Some(dll) = unsafe { cstr_opt(exp.dll) } {
                for (i, &n) in names.iter().enumerate() {
                    if dll == n {
                        lib = libs[i];
                    }
                }
            }
            // SAFETY: `lib` is a valid dlopen handle and `exp.name` is a static C string.
            let sym = unsafe { libc::dlsym(lib, exp.name) };
            // SAFETY: `k < exports_count`.
            unsafe { *exports_ptr.add(k) = sym };
            if sym.is_null() && !refused_export(exp.name, calls) {
                eprintln!("mn-d3d: error: native DXMT: {}", dlerror_string());
                return -1;
            }
        }

        // SAFETY: `libs[2]` is `winemetal.dylib`; symbol names are static C strings.
        let mem_hooks = unsafe { libc::dlsym(libs[2], c"WMTSetMemoryHooks".as_ptr()) };
        if mem_hooks.is_null() {
            eprintln!("mn-d3d: error: native DXMT: {}", dlerror_string());
            return -1;
        }
        // SAFETY: `WMTSetMemoryHooks` matches `MemoryHooksSetter`.
        unsafe {
            mn_d3d_memory_hooks(Some(transmute::<*mut c_void, MemoryHooksSetter>(mem_hooks)))
        };

        // SAFETY: `libs[2]` is `winemetal.dylib`.
        let present_hook = unsafe { libc::dlsym(libs[2], c"WMTSetPresentHook".as_ptr()) };
        if present_hook.is_null() {
            eprintln!("mn-d3d: error: native DXMT: {}", dlerror_string());
            return -1;
        }
        // SAFETY: `WMTSetPresentHook` takes `fn(*mut c_void, *mut c_void)`.
        let set_present: unsafe extern "C" fn(unsafe extern "C" fn(*mut c_void, *mut c_void)) =
            unsafe { transmute(present_hook) };
        // SAFETY: `super::present` matches the present hook callback ABI.
        unsafe { set_present(super::present) };

        // SAFETY: Optional DXMT 0090 symbol in `d3d11.dylib`.
        let wait_idle = unsafe { libc::dlsym(libs[3], c"MTLD3D11WaitIdle".as_ptr()) };
        D3D11_WAIT_IDLE.store(wait_idle, Ordering::Release);

        // SAFETY: Optional Rust front-end flag in `winemetal.dylib`.
        let not_impl = unsafe { libc::dlsym(libs[2], c"MTLD3DNotImplemented".as_ptr()) };
        mn_not_impl.store(not_impl, Ordering::Release);

        // SAFETY: `libs[2]` is `winemetal.dylib`.
        let wsi = unsafe { libc::dlsym(libs[2], c"WMTSetWsiHooks".as_ptr()) };
        if wsi.is_null() {
            eprintln!("mn-d3d: error: native DXMT: {}", dlerror_string());
            return -1;
        }
        // SAFETY: `WMTSetWsiHooks` takes `*const c_void`.
        unsafe {
            mn_d3d_wsi_hooks(Some(transmute::<
                *mut c_void,
                unsafe extern "C" fn(*const c_void),
            >(wsi)));
        }

        let stubs = stubs_ptr();
        if let Err(missing) = resolve_own_stubs(calls, stubs) {
            eprintln!("mn-d3d: error: native DXMT: missing own stub {missing}");
            return -1;
        }
        // SAFETY: `stubs` points to `mn_d3d_stubs[calls.len()]`.
        unsafe { mn_d3d_install_fast_stubs(stubs) };
        mn_wm_d3d_release.store(
            (super::release as *const ()).cast_mut().cast::<c_void>(),
            Ordering::Release,
        );
        0
    }
}
