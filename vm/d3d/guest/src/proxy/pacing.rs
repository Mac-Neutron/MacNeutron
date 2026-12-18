//! Guest frame pacing, waitable swapchain semaphore pacer, and fence event relay helpers
//! (`proxy.cpp` lines 239-585, 802-839).

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(windows)]
use std::sync::Once;

use super::cache::{
    mn_proxy_get_latency, mn_proxy_max_unshown_drawables, mn_proxy_note_present,
};
use super::win32::{
    CloseHandle, CreateEventA, SetEvent, WaitForSingleObject, INFINITE,
};
#[cfg(windows)]
use super::win32::{
    CreateSemaphoreA, CreateThread, DuplicateHandle, GetCurrentProcess, ReleaseSemaphore,
    DUPLICATE_SAME_ACCESS,
};
#[cfg(windows)]
use super::{E_INVALIDARG, MN_D3D_OP_LISTEN};
#[cfg(not(windows))]
use super::win32::{win32_ref, win32_unref};

#[cfg(windows)]
use super::MN_D3D_OP_DRAWABLES;
#[cfg(not(windows))]
use super::MN_D3D_OP_DRAWABLES;

use super::{
    cb_d3d_call, mn_proxy_now_us, mn_proxy_tracing, MnGuid, MnProxy, SendPtr, E_OUTOFMEMORY,
    MN_D3D_OP_SHOWN,
};

const K_IN_FLIGHT: u32 = 3;
pub const DXGI_PRESENT_TEST: u32 = 0x0000_0001;
const D3D12_FENCE_FLAG_NONE: u32 = 0;
const D3D11_FENCE_FLAG_NONE: u32 = 0;
#[cfg(windows)]
const DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT: u32 = 0x40;
#[cfg(windows)]
const DXGI_MAX_SWAP_CHAIN_BUFFERS: i32 = 16;

static IID_ID3D12_COMMAND_QUEUE: MnGuid = MnGuid {
    data1: 0x0ec8_70a6,
    data2: 0x5d7e,
    data3: 0x4c22,
    data4: [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
};
static IID_ID3D12_DEVICE: MnGuid = MnGuid {
    data1: 0x1898_19f1,
    data2: 0x1db6,
    data3: 0x4b57,
    data4: [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
};
static IID_ID3D12_FENCE: MnGuid = MnGuid {
    data1: 0x0a75_3dcf,
    data2: 0xc4d8,
    data3: 0x4b91,
    data4: [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
};
static IID_ID3D11_DEVICE5: MnGuid = MnGuid {
    data1: 0x8ffd_e202,
    data2: 0xa0e7,
    data3: 0x45df,
    data4: [0x9e, 0x01, 0xe8, 0x37, 0x80, 0x1b, 0x5e, 0xa0],
};
static IID_ID3D11_DEVICE_CONTEXT4: MnGuid = MnGuid {
    data1: 0x9176_00da,
    data2: 0xf58c,
    data3: 0x4c33,
    data4: [0x98, 0xd8, 0x3e, 0x15, 0xb3, 0x90, 0xfa, 0x24],
};
static IID_ID3D11_FENCE: MnGuid = MnGuid {
    data1: 0xaffd_e9d1,
    data2: 0x1df7,
    data3: 0x4bb7,
    data4: [0x8a, 0x34, 0x0f, 0x46, 0x25, 0x1d, 0xab, 0x80],
};
static IID_IDXGIDEVICE1: MnGuid = MnGuid {
    data1: 0x77db_970f,
    data2: 0x6276,
    data3: 0x48ba,
    data4: [0xba, 0x28, 0x07, 0x01, 0x43, 0xb4, 0x39, 0x2c],
};
#[cfg(windows)]
static IID_IDXGISWAPCHAIN2: MnGuid = MnGuid {
    data1: 0xa8be_2ac4,
    data2: 0x199f,
    data3: 0x4946,
    data4: [0xb3, 0x31, 0x79, 0x59, 0x9f, 0xb9, 0x8d, 0xe7],
};

#[inline]
unsafe fn vslot<F: Copy>(obj: *mut c_void, slot: usize) -> F {
    debug_assert_eq!(core::mem::size_of::<F>(), core::mem::size_of::<*const c_void>());
    let vtbl = unsafe { *obj.cast::<*const *const c_void>() };
    unsafe { core::mem::transmute_copy::<*const c_void, F>(&*vtbl.add(slot)) }
}

#[inline]
unsafe fn com_query(obj: *mut c_void, iid: *const MnGuid, out: *mut *mut c_void) -> i32 {
    let qi: unsafe extern "system" fn(*mut c_void, *const MnGuid, *mut *mut c_void) -> i32 =
        unsafe { vslot(obj, 0) };
    unsafe { qi(obj, iid, out) }
}

#[inline]
unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let rel: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { vslot(obj, 2) };
        unsafe { rel(obj) };
    }
}

#[inline]
unsafe fn fence_completed(fence: *mut c_void) -> u64 {
    // Both `ID3D12Fence` and `ID3D11Fence` place `GetCompletedValue` at slot 8.
    let f: unsafe extern "system" fn(*mut c_void) -> u64 = unsafe { vslot(fence, 8) };
    unsafe { f(fence) }
}

#[inline]
unsafe fn fence_set_event(fence: *mut c_void, value: u64, event: *mut c_void) -> i32 {
    // Both `ID3D12Fence` and `ID3D11Fence` place `SetEventOnCompletion` at slot 9.
    let f: unsafe extern "system" fn(*mut c_void, u64, *mut c_void) -> i32 =
        unsafe { vslot(fence, 9) };
    unsafe { f(fence, value, event) }
}

pub fn listen() {
    #[cfg(windows)]
    {
        static LISTENING: Once = Once::new();
        LISTENING.call_once(|| {
            unsafe extern "system" fn listener_main(_: *mut c_void) -> u32 {
                cb_d3d_call(MN_D3D_OP_LISTEN, 0, ptr::null_mut());
                0
            }
            let t = unsafe {
                CreateThread(
                    ptr::null_mut(),
                    0,
                    listener_main,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )
            };
            if !t.is_null() {
                unsafe { CloseHandle(t) };
            }
        });
    }
}

/// Dispatches `send(ctx, theirs)` with a relayable Win32 event handle, blocking if `event` is null.
///
/// # Safety
/// `ctx` must be valid for `send`.
pub unsafe fn on_event(
    event: *mut c_void,
    send: unsafe fn(*mut c_void, *mut c_void) -> i32,
    ctx: *mut c_void,
) -> i32 {
    listen();
    let own = if event.is_null() {
        unsafe { CreateEventA(ptr::null_mut(), 0, 0, ptr::null()) }
    } else {
        ptr::null_mut()
    };
    let e = if event.is_null() { own } else { event };
    if e.is_null() {
        return E_OUTOFMEMORY;
    }
    #[cfg(windows)]
    let theirs = {
        let mut h = ptr::null_mut();
        let proc_h = unsafe { GetCurrentProcess() };
        if unsafe { DuplicateHandle(proc_h, e, proc_h, &raw mut h, 0, 0, DUPLICATE_SAME_ACCESS) }
            == 0
        {
            if !own.is_null() {
                unsafe { CloseHandle(own) };
            }
            return E_INVALIDARG;
        }
        h
    };
    #[cfg(not(windows))]
    let theirs = {
        unsafe { win32_ref(e) };
        e
    };
    let hr = unsafe { send(ctx, theirs) };
    if hr < 0 {
        #[cfg(windows)]
        unsafe {
            CloseHandle(theirs);
        }
        #[cfg(not(windows))]
        unsafe {
            win32_unref(theirs);
        }
    }
    if !own.is_null() {
        if hr >= 0 {
            unsafe { WaitForSingleObject(own, INFINITE) };
        }
        unsafe { CloseHandle(own) };
    }
    hr
}

pub(crate) struct MnPacing {
    pub queue: SendPtr<c_void>,
    pub fence: SendPtr<c_void>,
    pub context: SendPtr<c_void>,
    pub fence11: SendPtr<c_void>,
    pub dxgi: SendPtr<c_void>,
    pub presented: AtomicU64,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub latency: u32,
    pub waitable: SendPtr<c_void>,
    pub thread: SendPtr<c_void>,
    pub wake: SendPtr<c_void>,
    pub waitable_used: AtomicBool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub waitable_base: AtomicU64,
    pub stop: AtomicBool,
    pub m: Mutex<()>,
    pub drawables: *const [AtomicU64; 2],
}

unsafe impl Send for MnPacing {}
unsafe impl Sync for MnPacing {}

fn shown_event() -> *mut c_void {
    static SHOWN: OnceLock<SendPtr<c_void>> = OnceLock::new();
    SHOWN
        .get_or_init(|| {
            listen();
            let mut h = unsafe { CreateEventA(ptr::null_mut(), 0, 0, ptr::null()) };
            if !h.is_null() {
                let mut v = h as usize as u64;
                if cb_d3d_call(MN_D3D_OP_SHOWN, 0, (&raw mut v).cast::<c_void>()) != 0 {
                    unsafe { CloseHandle(h) };
                    h = ptr::null_mut();
                }
            }
            SendPtr(h)
        })
        .0
}

pub unsafe fn wait_fence(fence: *mut c_void, v: u64, e: *mut c_void) {
    if v == 0 || unsafe { fence_completed(fence) } >= v {
        return;
    }
    thread_local! {
        static OWN: SendPtr<c_void> = SendPtr(unsafe { CreateEventA(ptr::null_mut(), 0, 0, ptr::null()) });
    }
    let w = if e.is_null() {
        OWN.with(|c| c.0)
    } else {
        e
    };
    if unsafe { fence_set_event(fence, v, w) } >= 0 {
        unsafe { WaitForSingleObject(w, INFINITE) };
    }
}

unsafe fn wait_frame(p: &MnPacing, v: u64, e: *mut c_void) {
    let f = if !p.fence.0.is_null() {
        p.fence.0
    } else {
        p.fence11.0
    };
    unsafe { wait_fence(f, v, e) };
}

unsafe fn signal_frame(p: &MnPacing, v: u64) {
    if !p.queue.0.is_null() {
        // `ID3D12CommandQueue::Signal` = slot 14.
        let sig: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> i32 =
            unsafe { vslot(p.queue.0, 14) };
        unsafe { sig(p.queue.0, p.fence.0, v) };
    } else if !p.context.0.is_null() {
        // `ID3D11DeviceContext4::Signal` = slot 147.
        let sig: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> i32 =
            unsafe { vslot(p.context.0, 147) };
        unsafe { sig(p.context.0, p.fence11.0, v) };
    }
}

#[cfg(windows)]
unsafe extern "system" fn pacer(arg: *mut c_void) -> u32 {
    let p = unsafe { &*arg.cast::<MnPacing>() };
    let mut active = false;
    let mut released = 0u64;
    while !p.stop.load(Ordering::Relaxed) {
        if !p.waitable_used.load(Ordering::Acquire) {
            unsafe { WaitForSingleObject(p.wake.0, INFINITE) };
            continue;
        }
        if !active {
            released = p.waitable_base.load(Ordering::Acquire);
            active = true;
        }
        if released + 1 > p.presented.load(Ordering::Acquire) {
            unsafe { WaitForSingleObject(p.wake.0, INFINITE) };
            continue;
        }
        let completed = unsafe {
            let f = if !p.fence.0.is_null() {
                p.fence.0
            } else {
                p.fence11.0
            };
            fence_completed(f)
        };
        if completed < released + 1 {
            unsafe { wait_frame(p, released + 1, p.wake.0) };
            continue;
        }
        unsafe { ReleaseSemaphore(p.waitable.0, 1, ptr::null_mut()) };
        released += 1;
    }
    0
}

unsafe fn d3d11_pacing(p: &mut MnPacing, device: *mut c_void) -> bool {
    let mut d5 = ptr::null_mut();
    if unsafe { com_query(device, &raw const IID_ID3D11_DEVICE5, &raw mut d5) } < 0 || d5.is_null()
    {
        return false;
    }
    let mut imm = ptr::null_mut();
    // `ID3D11Device::GetImmediateContext` = slot 40.
    let get_imm: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) =
        unsafe { vslot(d5, 40) };
    unsafe { get_imm(d5, &raw mut imm) };
    if !imm.is_null() {
        let mut ctx4 = ptr::null_mut();
        unsafe {
            com_query(imm, &raw const IID_ID3D11_DEVICE_CONTEXT4, &raw mut ctx4);
            com_release(imm);
        }
        p.context = SendPtr(ctx4);
    }
    let mut f11 = ptr::null_mut();
    // `ID3D11Device5::CreateFence` = slot 68.
    let create_f11: unsafe extern "system" fn(
        *mut c_void,
        u64,
        u32,
        *const MnGuid,
        *mut *mut c_void,
    ) -> i32 = unsafe { vslot(d5, 68) };
    unsafe {
        create_f11(
            d5,
            0,
            D3D11_FENCE_FLAG_NONE,
            &raw const IID_ID3D11_FENCE,
            &raw mut f11,
        );
    }
    p.fence11 = SendPtr(f11);
    let mut dxgi = ptr::null_mut();
    unsafe { com_query(d5, &raw const IID_IDXGIDEVICE1, &raw mut dxgi) };
    p.dxgi = SendPtr(dxgi);
    unsafe { com_release(d5) };
    !p.context.0.is_null() && !p.fence11.0.is_null()
}

pub(crate) unsafe fn start_pacing(
    device: *mut c_void,
    swapchain: *mut c_void,
    flags: u32,
) -> *mut MnPacing {
    if device.is_null() {
        return ptr::null_mut();
    }
    let mut p = Box::new(MnPacing {
        queue: SendPtr(ptr::null_mut()),
        fence: SendPtr(ptr::null_mut()),
        context: SendPtr(ptr::null_mut()),
        fence11: SendPtr(ptr::null_mut()),
        dxgi: SendPtr(ptr::null_mut()),
        presented: AtomicU64::new(0),
        latency: K_IN_FLIGHT,
        waitable: SendPtr(ptr::null_mut()),
        thread: SendPtr(ptr::null_mut()),
        wake: SendPtr(ptr::null_mut()),
        waitable_used: AtomicBool::new(false),
        waitable_base: AtomicU64::new(0),
        stop: AtomicBool::new(false),
        m: Mutex::new(()),
        drawables: ptr::null(),
    });

    let mut queue = ptr::null_mut();
    if unsafe { com_query(device, &raw const IID_ID3D12_COMMAND_QUEUE, &raw mut queue) } >= 0
        && !queue.is_null()
    {
        p.queue = SendPtr(queue);
        let mut dev = ptr::null_mut();
        // `ID3D12CommandQueue::GetDevice` = slot 7.
        let get_dev: unsafe extern "system" fn(*mut c_void, *const MnGuid, *mut *mut c_void) -> i32 =
            unsafe { vslot(queue, 7) };
        if unsafe { get_dev(queue, &raw const IID_ID3D12_DEVICE, &raw mut dev) } >= 0
            && !dev.is_null()
        {
            let mut f = ptr::null_mut();
            // `ID3D12Device::CreateFence` = slot 36.
            let create_f: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u32,
                *const MnGuid,
                *mut *mut c_void,
            ) -> i32 = unsafe { vslot(dev, 36) };
            unsafe {
                create_f(
                    dev,
                    0,
                    D3D12_FENCE_FLAG_NONE,
                    &raw const IID_ID3D12_FENCE,
                    &raw mut f,
                );
                com_release(dev);
            }
            p.fence = SendPtr(f);
        }
        if p.fence.0.is_null() {
            unsafe { end_pacing(Box::into_raw(p)) };
            return ptr::null_mut();
        }
    } else if !unsafe { d3d11_pacing(&mut p, device) } {
        unsafe { end_pacing(Box::into_raw(p)) };
        return ptr::null_mut();
    }

    let mut at = 0u64;
    if cb_d3d_call(MN_D3D_OP_DRAWABLES, 0, (&raw mut at).cast::<c_void>()) == 0 {
        p.drawables = at as usize as *const [AtomicU64; 2];
    }

    #[cfg(windows)]
    if (flags & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT) != 0 && !swapchain.is_null() {
        let mut sc2 = ptr::null_mut();
        if unsafe { com_query(swapchain, &raw const IID_IDXGISWAPCHAIN2, &raw mut sc2) } >= 0
            && !sc2.is_null()
        {
            // `IDXGISwapChain2::GetMaximumFrameLatency` = slot 32.
            let get_lat: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
                unsafe { vslot(sc2, 32) };
            unsafe {
                get_lat(sc2, &raw mut p.latency);
                com_release(sc2);
            }
        }
        let raw_p = Box::into_raw(p);
        unsafe {
            let w = CreateSemaphoreA(
                ptr::null_mut(),
                (*raw_p).latency as i32,
                DXGI_MAX_SWAP_CHAIN_BUFFERS,
                ptr::null(),
            );
            let k = CreateEventA(ptr::null_mut(), 0, 0, ptr::null());
            (*raw_p).waitable = SendPtr(w);
            (*raw_p).wake = SendPtr(k);
            if !w.is_null() && !k.is_null() {
                (*raw_p).thread = SendPtr(CreateThread(
                    ptr::null_mut(),
                    0,
                    pacer,
                    raw_p.cast::<c_void>(),
                    0,
                    ptr::null_mut(),
                ));
            }
        }
        return raw_p;
    }
    #[cfg(not(windows))]
    let _ = (swapchain, flags);

    Box::into_raw(p)
}

pub(crate) unsafe fn end_pacing(p_raw: *mut MnPacing) {
    if p_raw.is_null() {
        return;
    }
    let p = unsafe { Box::from_raw(p_raw) };
    if !p.thread.0.is_null() {
        p.stop.store(true, Ordering::Relaxed);
        unsafe {
            SetEvent(p.wake.0);
            WaitForSingleObject(p.thread.0, INFINITE);
            CloseHandle(p.thread.0);
        }
    }
    if !p.wake.0.is_null() {
        unsafe { CloseHandle(p.wake.0) };
    }
    if !p.waitable.0.is_null() {
        unsafe { CloseHandle(p.waitable.0) };
    }
    unsafe {
        com_release(p.fence.0);
        com_release(p.queue.0);
        com_release(p.fence11.0);
        com_release(p.context.0);
        com_release(p.dxgi.0);
    }
}

static SPENT: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static TIMED: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn spend(k: usize, since: u64) {
    SPENT[k].fetch_add(mn_proxy_now_us().saturating_sub(since), Ordering::Relaxed);
}

pub fn timed_present() {
    if (TIMED.fetch_add(1, Ordering::Relaxed) + 1) % 300 != 0 {
        return;
    }
    let v = [
        SPENT[0].swap(0, Ordering::Relaxed) as f64 / 300e3,
        SPENT[1].swap(0, Ordering::Relaxed) as f64 / 300e3,
        SPENT[2].swap(0, Ordering::Relaxed) as f64 / 300e3,
        SPENT[3].swap(0, Ordering::Relaxed) as f64 / 300e3,
        SPENT[4].swap(0, Ordering::Relaxed) as f64 / 300e3,
    ];
    eprintln!(
        "mn-d3d: presents: push {:.2}, frames {:.2}, display {:.2}, present {:.2}, after {:.2} ms a present",
        v[0], v[1], v[2], v[3], v[4]
    );
}

fn max_drawables() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        if std::env::var("MN_MAX_DRAWABLES").as_deref() == Ok("2") {
            2
        } else {
            3
        }
    })
}

fn min_d3d12_pacing_latency() -> u32 {
    static FLOOR: OnceLock<u32> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        if let Ok(v) = std::env::var("MN_D3D12_MIN_LATENCY") {
            let b = v.as_bytes();
            if b.len() == 1 && (b'1'..=b'8').contains(&b[0]) {
                return u32::from(b[0] - b'0');
            }
        }
        2
    })
}

pub(crate) unsafe fn pace_before(p_raw: *mut MnPacing, flags: u32, is_d3d12: bool) {
    mn_proxy_note_present(flags);
    if p_raw.is_null() || (flags & DXGI_PRESENT_TEST) != 0 {
        return;
    }
    let p = unsafe { &*p_raw };
    let n = p.presented.load(Ordering::Acquire);
    let mut t = if mn_proxy_tracing() != 0 {
        mn_proxy_now_us()
    } else {
        0
    };
    if p.waitable.0.is_null() || !p.waitable_used.load(Ordering::Acquire) {
        let latency = if !p.dxgi.0.is_null() {
            unsafe { mn_proxy_get_latency(p.dxgi.0.cast::<MnProxy>()) }
        } else {
            0
        };
        let mut cap = if latency != 0 { latency } else { K_IN_FLIGHT };
        if is_d3d12 {
            cap = cap.max(min_d3d12_pacing_latency());
        }
        let target = (n + 1).saturating_sub(u64::from(cap));
        unsafe { wait_frame(p, target, ptr::null_mut()) };
    }
    if t != 0 {
        spend(1, t);
        t = mn_proxy_now_us();
    }
    let shown = if !p.drawables.is_null() {
        shown_event()
    } else {
        ptr::null_mut()
    };
    let waitable_paced =
        u8::from(!p.waitable.0.is_null() && p.waitable_used.load(Ordering::Acquire));
    let max_unshown = mn_proxy_max_unshown_drawables(
        max_drawables().saturating_sub(1),
        u8::from(is_d3d12),
        waitable_paced,
    );
    if !shown.is_null() {
        for _ in 0..10 {
            let pair = unsafe { &*p.drawables };
            let d0 = pair[0].load(Ordering::Acquire);
            let d1 = pair[1].load(Ordering::Acquire);
            if d0 <= d1.saturating_add(max_unshown) {
                break;
            }
            unsafe { WaitForSingleObject(shown, 10) };
        }
    }
    if t != 0 {
        spend(2, t);
    }
}

pub(crate) unsafe fn pace_after(p_raw: *mut MnPacing, hr: i32, flags: u32) {
    if p_raw.is_null() || hr < 0 || (flags & DXGI_PRESENT_TEST) != 0 {
        return;
    }
    let p = unsafe { &*p_raw };
    if !p.waitable.0.is_null() {
        let _g = p.m.lock().unwrap_or_else(|e| e.into_inner());
        let next = p.presented.load(Ordering::Acquire) + 1;
        unsafe { signal_frame(p, next) };
        p.presented.store(next, Ordering::Release);
        if p.waitable_used.load(Ordering::Relaxed) && !p.wake.0.is_null() {
            unsafe { SetEvent(p.wake.0) };
        }
    } else {
        let next = p.presented.fetch_add(1, Ordering::AcqRel) + 1;
        unsafe { signal_frame(p, next) };
    }
}

pub(crate) unsafe fn drain(p_raw: *mut MnPacing) {
    if p_raw.is_null() {
        return;
    }
    let p = unsafe { &*p_raw };
    unsafe { wait_frame(p, p.presented.load(Ordering::Acquire), ptr::null_mut()) };
}

pub(crate) unsafe fn latency_object(p_raw: *mut MnPacing) -> *mut c_void {
    #[cfg(windows)]
    {
        if p_raw.is_null() {
            return ptr::null_mut();
        }
        let p = unsafe { &*p_raw };
        if p.waitable.0.is_null() {
            return ptr::null_mut();
        }
        {
            let _g = p.m.lock().unwrap_or_else(|e| e.into_inner());
            if !p.waitable_used.load(Ordering::Relaxed) {
                p.waitable_base
                    .store(p.presented.load(Ordering::Acquire), Ordering::Release);
                p.waitable_used.store(true, Ordering::Release);
                if !p.wake.0.is_null() {
                    unsafe { SetEvent(p.wake.0) };
                }
            }
        }
        let mut h = ptr::null_mut();
        let proc_h = unsafe { GetCurrentProcess() };
        unsafe {
            DuplicateHandle(
                proc_h,
                p.waitable.0,
                proc_h,
                &raw mut h,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            );
        }
        h
    }
    #[cfg(not(windows))]
    {
        let _ = p_raw;
        ptr::null_mut()
    }
}

pub(crate) unsafe fn update_waitable_latency(p_raw: *mut MnPacing, latency: u32) {
    #[cfg(windows)]
    {
        if p_raw.is_null() {
            return;
        }
        let p = unsafe { &mut *p_raw };
        if p.waitable.0.is_null() {
            return;
        }
        let eff = if !p.queue.0.is_null() {
            latency.max(min_d3d12_pacing_latency())
        } else {
            latency
        };
        let _g = p.m.lock().unwrap_or_else(|e| e.into_inner());
        if eff > p.latency {
            unsafe {
                ReleaseSemaphore(p.waitable.0, (eff - p.latency) as i32, ptr::null_mut());
            }
            p.latency = eff;
        }
    }
    #[cfg(not(windows))]
    let _ = (p_raw, latency);
}
