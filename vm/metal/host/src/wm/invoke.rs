//! Invocation and release dispatch into `winemetal.so` (`vm/metal/wm/host/invoke.m`).

use core::ffi::{c_int, c_void};
use core::mem::transmute;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::LazyLock;

use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{class, msg_send};

use super::events::mn_wm_listener_release;
use super::loader::{mn_wm_is_real, wm_func};
use super::present::mn_desired_max_drawables;
use super::types::{
    MnHkind, NtStatus, UnixcallGenericObjNoret, UnixcallGenericObjObjRet,
    UnixcallGenericObjUint64Noret, UnixcallGenericObjUint64ObjRet, UnixcallGenericObjUint64Ret,
    UnixcallMtlDeviceNewRenderPso, UnixcallMtlDeviceNewRenderPsoVertex, UnixcallWmtAttachMetalView,
    WmUnixFn, WmtRenderPipelineInfo, MN_HK_ATTACHED_VIEW, MN_HK_D3D, MN_HK_HEAP_EMU,
    MN_HK_LISTENER, MN_HK_OBJC, MN_HK_POOL, MN_HK_SM50_BITCODE, MN_HK_SM50_ERROR,
    MN_HK_SM50_SHADER, MN_HK_VIEW, MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_IMPLEMENTED,
    WMT_COMMAND_BUFFER_STATUS_COMMITTED,
};

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {}

extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

#[cfg(not(test))]
extern "C" {
    fn mn_objc_try_call(
        fn_ptr: WmUnixFn,
        params: *mut c_void,
        slot: u32,
        err_status: NtStatus,
        log_err: c_int,
    ) -> NtStatus;
}

#[cfg(test)]
unsafe fn mn_objc_try_call(
    fn_ptr: WmUnixFn,
    params: *mut c_void,
    _slot: u32,
    _err_status: NtStatus,
    _log_err: c_int,
) -> NtStatus {
    // SAFETY: Caller passes valid `fn_ptr` and `params` for unit tests without external `objc_try_call.o`.
    unsafe { fn_ptr(params) }
}

/// D3D object release callback (set by the Direct3D dispatcher).
#[allow(non_upper_case_globals)]
#[cfg_attr(not(test), unsafe(no_mangle))]
pub static mn_wm_d3d_release: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

static METAL_DEVICE_ACTIVE: AtomicBool = AtomicBool::new(false);

const GPU_PRIORITY_HIGH: usize = 0;

/// Bit 63 of a slot 9 `arg`: keep the queue at normal GPU priority.
///
/// Mirrors `WMT_QUEUE_NORMAL_PRIORITY` in winemetal-wire; the remaining
/// bits carry `maxCommandBufferCount`.
pub const WMT_QUEUE_NORMAL_PRIORITY: u64 = 1u64 << 63;

/// Whether a slot 9 `arg` asks for normal rather than high GPU priority.
#[must_use]
pub const fn queue_keep_normal(arg: u64) -> bool {
    arg & WMT_QUEUE_NORMAL_PRIORITY != 0
}

/// The command-buffer count in a slot 9 `arg`, with the priority flag masked out.
#[must_use]
pub const fn queue_cmdbuf_count(arg: u64) -> u64 {
    arg & !WMT_QUEUE_NORMAL_PRIORITY
}

static HIGH_PRIORITY_QUEUE: LazyLock<bool> = LazyLock::new(|| {
    std::env::var_os("DXMT_HIGH_PRIORITY_QUEUE").as_deref() != Some(std::ffi::OsStr::new("0"))
});

/// Promotes an `MTLCommandQueue` to `MTLGPUQueuePriorityHigh` (`0`) when `enabled` is true.
///
/// # Safety
/// `obj` must be null or point to a live Objective-C object.
unsafe fn promote_queue_priority(obj: *mut AnyObject, enabled: bool) -> bool {
    type SetGpuPriorityFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, usize) -> Bool;
    if !enabled || obj.is_null() {
        return false;
    }
    if core::mem::size_of::<SetGpuPriorityFn>() != core::mem::size_of::<Imp>() {
        return false;
    }
    // SAFETY: Caller guarantees `obj` is non-null and points to a live Objective-C object.
    let any = unsafe { &*obj };
    let sel = Sel::register(c"setGPUPriority:");
    let Some(method) = any.class().instance_method(sel) else {
        return false;
    };
    let imp = method.implementation();
    // SAFETY: `SetGpuPriorityFn` has `Imp`'s size and matches `-[MTLCommandQueue setGPUPriority:]`.
    let func = unsafe { core::mem::transmute_copy::<Imp, SetGpuPriorityFn>(&imp) };
    // SAFETY: `obj` implements `setGPUPriority:` taking `NSUInteger` and returning `BOOL`.
    unsafe { func(obj, sel, GPU_PRIORITY_HIGH) }.as_bool()
}

/// Marks that guest Metal/Direct3D initialization has passed shader-cache path selection.
#[inline]
pub fn mark_metal_device_active() {
    if !METAL_DEVICE_ACTIVE.load(Ordering::Relaxed) {
        METAL_DEVICE_ACTIVE.store(true, Ordering::Release);
    }
}

/// Returns `true` once guest Metal or native Direct3D has initialized a Metal device.
pub fn is_metal_device_active() -> bool {
    METAL_DEVICE_ACTIVE.load(Ordering::Acquire)
}

/// Pushes a host Objective-C autorelease pool for a forwarded call.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_wm_autorelease_push() -> *mut c_void {
    // SAFETY: `objc_autoreleasePoolPush` is part of the macOS ObjC runtime.
    unsafe { objc_autoreleasePoolPush() }
}

/// Pops a host Objective-C autorelease pool previously pushed on the current thread.
///
/// # Safety
/// `pool` must be a token returned by `mn_wm_autorelease_push` on the current thread in LIFO order.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_autorelease_pop(pool: *mut c_void) {
    // SAFETY: Caller guarantees `pool` is the innermost pool token on the current thread.
    unsafe { objc_autoreleasePoolPop(pool) };
}

fn apply_max_drawables(layer_addr: usize, max_d: usize) {
    let layer_ptr = layer_addr as *mut AnyObject;
    let ca_tx = class!(CATransaction);
    // SAFETY: `CATransaction` begin/setDisableActions/commit/flush and `CAMetalLayer.setMaximumDrawableCount:`
    // are executed on the main thread when attaching a Metal view.
    unsafe {
        let _: () = msg_send![ca_tx, begin];
        let _: () = msg_send![ca_tx, setDisableActions: Bool::YES];
        let _: () = msg_send![layer_ptr, setMaximumDrawableCount: max_d];
        let _: () = msg_send![ca_tx, commit];
        let _: () = msg_send![ca_tx, flush];
    }
}

/// Invokes winemetal Unix-call `slot` with `params`, enforcing host safety guards and catching ObjC exceptions.
///
/// # Safety
/// `params` must point to a valid parameter block matching `slot`'s layout (or be non-null as required by `slot`).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_invoke(slot: u32, params: *mut c_void) -> NtStatus {
    if params.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    if slot == 10 {
        // SAFETY: `NSObject` alloc/init returns a +1 retained stand-in object; `params` holds a `u64` out slot.
        unsafe {
            let alloc: *mut AnyObject = msg_send![class!(NSObject), alloc];
            let obj: *mut AnyObject = msg_send![alloc, init];
            ptr::write_unaligned(params.cast::<u64>(), obj as usize as u64);
        }
        return 0;
    }

    let is_real = mn_wm_is_real.load(Ordering::Acquire) != 0;

    if matches!(slot, 30 | 31 | 32 | 129 | 147) {
        // SAFETY: `params` begins with an `obj_handle_t` (`u64`) command buffer handle.
        let cb_raw = unsafe { ptr::read_unaligned(params.cast::<u64>()) };
        if cb_raw == 0 {
            return MN_STATUS_INVALID_PARAMETER;
        }
        if is_real {
            if let Some(f14) = wm_func(14) {
                let mut st = UnixcallGenericObjUint64Ret {
                    handle: cb_raw,
                    ret: 0,
                };
                // Use `u32::MAX` sentinel so an ObjC exception is distinguishable from a normal non-zero status.
                // SAFETY: `f14` is `MTLCommandBuffer_status` taking `UnixcallGenericObjUint64Ret`.
                let res = unsafe {
                    mn_objc_try_call(f14, (&raw mut st).cast::<c_void>(), 14, u32::MAX, 0)
                };
                if res == u32::MAX {
                    return MN_STATUS_INVALID_PARAMETER;
                }
                if res == 0 && st.ret >= WMT_COMMAND_BUFFER_STATUS_COMMITTED {
                    eprintln!(
                        "mn-winemetal: slot {slot} refused on committed cmdbuf (status {})",
                        st.ret
                    );
                    return MN_STATUS_INVALID_PARAMETER;
                }
            }
        }
    }

    if (slot == 34 || slot == 156) && is_real {
        // SAFETY: `params` is `UnixcallMtlDeviceNewRenderPso` (slot 34) or `UnixcallMtlDeviceNewRenderPsoVertex` (slot 156).
        let info_ptr = unsafe {
            if slot == 34 {
                (*(params.cast::<UnixcallMtlDeviceNewRenderPso>()))
                    .info
                    .ptr
                    .cast::<WmtRenderPipelineInfo>()
            } else {
                (*(params.cast::<UnixcallMtlDeviceNewRenderPsoVertex>()))
                    .info
                    .ptr
                    .cast::<WmtRenderPipelineInfo>()
            }
        };
        // SAFETY: When `info_ptr` is non-null, it points to a readable `WmtRenderPipelineInfo`.
        if info_ptr.is_null() || unsafe { (*info_ptr).vertex_function } == 0 {
            eprintln!("mn-winemetal: slot {slot} refused null vertex_function");
            return MN_STATUS_INVALID_PARAMETER;
        }
    }

    let Some(func) = wm_func(slot as usize) else {
        return MN_STATUS_NOT_IMPLEMENTED;
    };
    // SAFETY: `func` is a valid slot function in `mn_wm_funcs` and `params` matches `slot`.
    let s = unsafe { mn_objc_try_call(func, params, slot, MN_STATUS_INVALID_PARAMETER, 1) };

    if s == 0 && slot == 4 && is_real {
        mark_metal_device_active();
    }

    if s == 0 && slot == 9 && is_real {
        // SAFETY: `params` is `UnixcallGenericObjUint64ObjRet` for slot 9 (`_MTLDevice_newCommandQueue`).
        let q = unsafe { &*(params.cast::<UnixcallGenericObjUint64ObjRet>()) };
        if q.ret != 0 {
            let keep_normal = queue_keep_normal(q.arg);
            let queue_ptr = q.ret as usize as *mut AnyObject;
            // SAFETY: `queue_ptr` is a live ObjC object returned by `_MTLDevice_newCommandQueue`.
            unsafe { promote_queue_priority(queue_ptr, *HIGH_PRIORITY_QUEUE && !keep_normal) };
        }
    }

    if s == 0 && slot == 159 && is_real {
        // SAFETY: `params` is `UnixcallWmtAttachMetalView`.
        let a = unsafe { &*(params.cast::<UnixcallWmtAttachMetalView>()) };
        if a.ret_layer != 0 {
            let layer = a.ret_layer as usize as *mut AnyObject;
            if let Some(mlc) = AnyClass::get(c"CAMetalLayer") {
                // SAFETY: `layer` is an ObjC object returned by `WMTAttachMetalView`.
                let is_ml: Bool = unsafe { msg_send![layer, isKindOfClass: mlc] };
                if is_ml.as_bool() {
                    let max_d = mn_desired_max_drawables() as usize;
                    let layer_addr = layer as usize;
                    // SAFETY: `[NSThread isMainThread]` is a standard Foundation class query.
                    let is_main: Bool = unsafe { msg_send![class!(NSThread), isMainThread] };
                    if is_main.as_bool() {
                        apply_max_drawables(layer_addr, max_d);
                    } else {
                        DispatchQueue::main().exec_sync(move || {
                            apply_max_drawables(layer_addr, max_d);
                        });
                    }
                }
            }
        }
    }

    if s == 0 && slot == 67 {
        // SAFETY: `params` is `UnixcallGenericObjObjRet`.
        let nd = unsafe { &*(params.cast::<UnixcallGenericObjObjRet>()) };
        static NIL_ND_LOGS: AtomicU32 = AtomicU32::new(0);
        if nd.ret == 0 && NIL_ND_LOGS.fetch_add(1, Ordering::Relaxed) < 4 {
            eprintln!("mn-winemetal: slot 67 returned nil drawable");
        }
    }

    s
}

/// Closes an open Metal command encoder via winemetal slot 33 (`MTLCommandEncoder_endEncoding`).
///
/// # Safety
/// `obj` must be null or a valid `MTLCommandEncoder` pointer.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_end_encoder(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let Some(f33) = wm_func(33) else {
        return;
    };
    autoreleasepool(|_| {
        let mut a = UnixcallGenericObjNoret {
            handle: obj as usize as u64,
        };
        // SAFETY: `f33` is `MTLCommandEncoder_endEncoding` taking `UnixcallGenericObjNoret`.
        let _ = unsafe {
            mn_objc_try_call(
                f33,
                (&raw mut a).cast::<c_void>(),
                33,
                MN_STATUS_INVALID_PARAMETER,
                0,
            )
        };
    });
}

/// Releases a host handle-table object according to its `MnHkind`.
///
/// # Safety
/// `obj` must be a valid host object pointer matching `kind`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_release_object(kind: MnHkind, obj: *mut c_void) {
    match kind {
        MN_HK_OBJC => {
            // SAFETY: `obj` is a valid ObjC object before final release.
            unsafe { super::memory::mn_wm_will_release(obj) };
            let mut arg = obj;
            // SAFETY: Slot 1 (`NSObject_release`) takes `&obj` (8-byte handle).
            unsafe { mn_wm_invoke(1, (&raw mut arg).cast::<c_void>()) };
        }
        MN_HK_POOL => {
            if !obj.is_null() {
                // SAFETY: `obj` is a +1 retained `NSObject` stand-in allocated in slot 10.
                unsafe {
                    let _: () = msg_send![obj.cast::<AnyObject>(), release];
                }
            }
        }
        MN_HK_HEAP_EMU => {
            let mut arg = obj;
            // SAFETY: Slot 1 (`NSObject_release`) releases the emulated `MNHeap` object.
            unsafe { mn_wm_invoke(1, (&raw mut arg).cast::<c_void>()) };
        }
        MN_HK_VIEW => {
            let mut arg = obj;
            // SAFETY: Slot 73 (`ReleaseMetalView`) takes `&obj`.
            unsafe { mn_wm_invoke(73, (&raw mut arg).cast::<c_void>()) };
        }
        MN_HK_ATTACHED_VIEW => {
            let mut a = UnixcallGenericObjUint64Noret {
                handle: obj as usize as u64,
                arg: 0,
            };
            // SAFETY: Slot 160 (`WMTRetireMetalView`) takes `UnixcallGenericObjUint64Noret`.
            unsafe { mn_wm_invoke(160, (&raw mut a).cast::<c_void>()) };
        }
        MN_HK_LISTENER => {
            // SAFETY: `obj` is a `Listener` wrapper allocated by `events.rs`.
            unsafe { mn_wm_listener_release(obj) };
        }
        MN_HK_SM50_SHADER | MN_HK_SM50_BITCODE | MN_HK_SM50_ERROR => {
            // SAFETY: `obj` is an SM50 shader/bitcode/error object matching `kind`.
            unsafe { super::slots::mn_wm_sm50_release(kind, obj) };
        }
        MN_HK_D3D => {
            let p = mn_wm_d3d_release.load(Ordering::Acquire);
            if !p.is_null() {
                // SAFETY: `mn_wm_d3d_release` was set to `unsafe extern "C" fn(*mut c_void)`.
                let f: unsafe extern "C" fn(*mut c_void) = unsafe { transmute(p) };
                // SAFETY: `obj` is a native DXMT COM object.
                unsafe { f(obj) };
            }
        }
        _ => {
            eprintln!("mn-winemetal: no release for a kind-{} object", kind.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::WMT_COMMAND_BUFFER_STATUS_ENQUEUED;
    use super::*;
    use core::sync::atomic::AtomicUsize;

    static LAST_SLOT_CALLED: AtomicU32 = AtomicU32::new(0);
    static LAST_OBJ_RELEASED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C-unwind" fn mock_slot_1(params: *mut c_void) -> NtStatus {
        LAST_SLOT_CALLED.store(1, Ordering::SeqCst);
        // SAFETY: `params` points to a readable `u64` handle.
        let v = unsafe { ptr::read_unaligned(params.cast::<u64>()) };
        LAST_OBJ_RELEASED.store(v as usize, Ordering::SeqCst);
        0
    }

    unsafe extern "C-unwind" fn mock_slot_14(params: *mut c_void) -> NtStatus {
        // SAFETY: `params` is `UnixcallGenericObjUint64Ret`.
        let st = unsafe { &mut *(params.cast::<UnixcallGenericObjUint64Ret>()) };
        st.ret = if st.handle == 0xdead {
            WMT_COMMAND_BUFFER_STATUS_COMMITTED
        } else {
            WMT_COMMAND_BUFFER_STATUS_ENQUEUED
        };
        0
    }

    unsafe extern "C-unwind" fn mock_slot_30(_params: *mut c_void) -> NtStatus {
        LAST_SLOT_CALLED.store(30, Ordering::SeqCst);
        0
    }

    unsafe extern "C-unwind" fn mock_slot_4(_params: *mut c_void) -> NtStatus {
        LAST_SLOT_CALLED.store(4, Ordering::SeqCst);
        0
    }

    #[test]
    fn metal_device_active_tracks_mark_and_slot_4() {
        let _guard = super::super::tests::test_lock();
        let prev_active = METAL_DEVICE_ACTIVE.swap(false, Ordering::AcqRel);
        let prev_funcs = super::super::loader::mn_wm_funcs.load(Ordering::Acquire);
        let prev_real = mn_wm_is_real.load(Ordering::Acquire);

        assert!(!is_metal_device_active());
        mark_metal_device_active();
        assert!(is_metal_device_active());

        METAL_DEVICE_ACTIVE.store(false, Ordering::Release);
        let mut table: [Option<WmUnixFn>; super::super::types::MN_WM_SLOTS] =
            [None; super::super::types::MN_WM_SLOTS];
        table[4] = Some(mock_slot_4);
        super::super::loader::mn_wm_funcs.store(table.as_mut_ptr(), Ordering::Release);
        mn_wm_is_real.store(1, Ordering::Release);

        let mut arg: u64 = 0;
        // SAFETY: `arg` is a valid non-null `u64` buffer for the mock slot 4 call.
        assert_eq!(
            unsafe { mn_wm_invoke(4, (&raw mut arg).cast::<c_void>()) },
            0
        );
        assert!(is_metal_device_active());

        super::super::loader::mn_wm_funcs.store(prev_funcs, Ordering::Release);
        mn_wm_is_real.store(prev_real, Ordering::Release);
        METAL_DEVICE_ACTIVE.store(prev_active, Ordering::Release);
    }

    #[test]
    fn slot_10_and_pool_release_and_cmdbuf_guard() {
        let _guard = super::super::tests::test_lock();
        let prev_funcs = super::super::loader::mn_wm_funcs.load(Ordering::Acquire);
        let prev_real = mn_wm_is_real.load(Ordering::Acquire);

        let mut table: [Option<WmUnixFn>; super::super::types::MN_WM_SLOTS] =
            [None; super::super::types::MN_WM_SLOTS];
        table[1] = Some(mock_slot_1);
        table[14] = Some(mock_slot_14);
        table[30] = Some(mock_slot_30);
        super::super::loader::mn_wm_funcs.store(table.as_mut_ptr(), Ordering::Release);
        mn_wm_is_real.store(1, Ordering::Release);

        // Slot 10 creates an NSObject stand-in, then MN_HK_POOL releases it cleanly.
        let mut pool_obj: u64 = 0;
        // SAFETY: `pool_obj` is a valid `u64` out buffer.
        assert_eq!(
            unsafe { mn_wm_invoke(10, (&raw mut pool_obj).cast::<c_void>()) },
            0
        );
        assert_ne!(pool_obj, 0);
        // SAFETY: `pool_obj` is a valid +1 retained NSObject stand-in.
        unsafe { mn_wm_release_object(MN_HK_POOL, pool_obj as usize as *mut c_void) };

        // Slot 30 rejects null cmdbuf and committed cmdbuf, allows enqueued cmdbuf.
        let mut cb: u64 = 0;
        // SAFETY: `cb` is a valid `u64`.
        assert_eq!(
            unsafe { mn_wm_invoke(30, (&raw mut cb).cast::<c_void>()) },
            MN_STATUS_INVALID_PARAMETER
        );
        cb = 0xdead;
        // SAFETY: `cb` is a valid `u64`.
        assert_eq!(
            unsafe { mn_wm_invoke(30, (&raw mut cb).cast::<c_void>()) },
            MN_STATUS_INVALID_PARAMETER
        );
        cb = 0x1234;
        LAST_SLOT_CALLED.store(0, Ordering::SeqCst);
        // SAFETY: `cb` is a valid `u64`.
        assert_eq!(
            unsafe { mn_wm_invoke(30, (&raw mut cb).cast::<c_void>()) },
            0
        );
        assert_eq!(LAST_SLOT_CALLED.load(Ordering::SeqCst), 30);

        // Autorelease pool push/pop smoke check.
        let p = mn_wm_autorelease_push();
        // SAFETY: `p` was just pushed on this thread.
        unsafe { mn_wm_autorelease_pop(p) };

        super::super::loader::mn_wm_funcs.store(prev_funcs, Ordering::Release);
        mn_wm_is_real.store(prev_real, Ordering::Release);
    }

    #[link(name = "Metal", kind = "framework")]
    extern "C" {
        fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
    }

    fn query_gpu_priority(obj: *mut AnyObject) -> usize {
        type GetGpuPriorityFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize;
        assert!(!obj.is_null());
        // SAFETY: `obj` is a live `MTLCommandQueue`.
        let any = unsafe { &*obj };
        let sel = Sel::register(c"getGPUPriority");
        let method = any
            .class()
            .instance_method(sel)
            .expect("MTLCommandQueue must expose getGPUPriority");
        let imp = method.implementation();
        assert_eq!(
            core::mem::size_of::<GetGpuPriorityFn>(),
            core::mem::size_of::<Imp>()
        );
        // SAFETY: `GetGpuPriorityFn` matches `-[MTLCommandQueue getGPUPriority]`.
        let func = unsafe { core::mem::transmute_copy::<Imp, GetGpuPriorityFn>(&imp) };
        // SAFETY: `obj` responds to `getGPUPriority`.
        unsafe { func(obj, sel) }
    }

    unsafe extern "C-unwind" fn mock_slot_9(params: *mut c_void) -> NtStatus {
        // SAFETY: `params` is `UnixcallGenericObjUint64ObjRet`.
        let p = unsafe { &mut *(params.cast::<UnixcallGenericObjUint64ObjRet>()) };
        let obj: *mut AnyObject = if p.arg == 0 {
            // SAFETY: Allocates and initializes a plain `NSObject` stand-in.
            unsafe {
                let alloc: *mut AnyObject = msg_send![class!(NSObject), alloc];
                msg_send![alloc, init]
            }
        } else {
            let dev = p.handle as usize as *mut AnyObject;
            // SAFETY: `dev` is a live `MTLDevice` and `queue_cmdbuf_count(p.arg)` is its count.
            unsafe {
                msg_send![dev, newCommandQueueWithMaxCommandBufferCount: queue_cmdbuf_count(p.arg) as usize]
            }
        };
        p.ret = obj as usize as u64;
        0
    }

    #[test]
    fn slot_9_promotes_real_command_queue_and_ignores_plain_nsobject() {
        let _guard = super::super::tests::test_lock();
        let prev_funcs = super::super::loader::mn_wm_funcs.load(Ordering::Acquire);
        let prev_real = mn_wm_is_real.load(Ordering::Acquire);

        let mut table: [Option<WmUnixFn>; super::super::types::MN_WM_SLOTS] =
            [None; super::super::types::MN_WM_SLOTS];
        table[9] = Some(mock_slot_9);
        super::super::loader::mn_wm_funcs.store(table.as_mut_ptr(), Ordering::Release);
        mn_wm_is_real.store(1, Ordering::Release);

        // Plain NSObject stand-in returned from slot 9 is safely ignored.
        let mut plain_params = UnixcallGenericObjUint64ObjRet {
            handle: 1,
            arg: 0,
            ret: 0,
        };
        // SAFETY: `plain_params` is a valid `UnixcallGenericObjUint64ObjRet`.
        let plain_res = unsafe { mn_wm_invoke(9, (&raw mut plain_params).cast::<c_void>()) };
        assert_eq!(plain_res, 0);
        assert_ne!(plain_params.ret, 0);
        let plain_ptr = plain_params.ret as usize as *mut AnyObject;
        // SAFETY: `plain_ptr` is a +1 retained `NSObject`.
        unsafe {
            let _: () = msg_send![plain_ptr, release];
        }

        // Real MTLCommandQueue returned from slot 9 is promoted to GPUPriority = 0.
        // SAFETY: `MTLCreateSystemDefaultDevice` returns a +1 retained `id<MTLDevice>` or null.
        let dev = unsafe { MTLCreateSystemDefaultDevice() };
        if !dev.is_null() {
            let mut q_params = UnixcallGenericObjUint64ObjRet {
                handle: dev as usize as u64,
                arg: 64,
                ret: 0,
            };
            // SAFETY: `q_params` is a valid `UnixcallGenericObjUint64ObjRet` with a live `MTLDevice`.
            let q_res = unsafe { mn_wm_invoke(9, (&raw mut q_params).cast::<c_void>()) };
            assert_eq!(q_res, 0);
            assert_ne!(q_params.ret, 0);
            let q_ptr = q_params.ret as usize as *mut AnyObject;
            let prio = query_gpu_priority(q_ptr);
            // SAFETY: `q_ptr` and `dev` are +1 retained Metal objects.
            unsafe {
                let _: () = msg_send![q_ptr, release];
                let _: () = msg_send![dev, release];
            }
            assert_eq!(prio, 0);
        }

        super::super::loader::mn_wm_funcs.store(prev_funcs, Ordering::Release);
        mn_wm_is_real.store(prev_real, Ordering::Release);
    }

    #[test]
    fn queue_keep_normal_reads_bit_63() {
        assert!(!queue_keep_normal(64));
        assert!(queue_keep_normal(64 | WMT_QUEUE_NORMAL_PRIORITY));
        assert_eq!(queue_cmdbuf_count(64 | WMT_QUEUE_NORMAL_PRIORITY), 64);
    }

    #[test]
    fn slot_9_normal_priority_bit_keeps_normal() {
        let _guard = super::super::tests::test_lock();
        let prev_funcs = super::super::loader::mn_wm_funcs.load(Ordering::Acquire);
        let prev_real = mn_wm_is_real.load(Ordering::Acquire);
        let mut table: [Option<WmUnixFn>; super::super::types::MN_WM_SLOTS] =
            [None; super::super::types::MN_WM_SLOTS];
        table[9] = Some(mock_slot_9);
        super::super::loader::mn_wm_funcs.store(table.as_mut_ptr(), Ordering::Release);
        mn_wm_is_real.store(1, Ordering::Release);
        let dev = unsafe { MTLCreateSystemDefaultDevice() };
        if !dev.is_null() {
            let mut q_params = UnixcallGenericObjUint64ObjRet {
                handle: dev as usize as u64,
                arg: 64 | WMT_QUEUE_NORMAL_PRIORITY,
                ret: 0,
            };
            // SAFETY: `q_params` is a valid slot 9 params block with a live `MTLDevice`.
            assert_eq!(
                unsafe { mn_wm_invoke(9, (&raw mut q_params).cast::<c_void>()) },
                0
            );
            assert_ne!(q_params.ret, 0);
            let q_ptr = q_params.ret as usize as *mut AnyObject;
            let prio = query_gpu_priority(q_ptr);
            // SAFETY: `q_ptr` and `dev` are +1 retained Metal objects.
            unsafe {
                let _: () = msg_send![q_ptr, release];
                let _: () = msg_send![dev, release];
            }
            assert_eq!(prio, 1);
        }
        super::super::loader::mn_wm_funcs.store(prev_funcs, Ordering::Release);
        mn_wm_is_real.store(prev_real, Ordering::Release);
    }
}
