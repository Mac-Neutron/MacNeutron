use std::ffi::{c_int, c_void};
use std::mem::{size_of, MaybeUninit};
use std::ptr::{self, NonNull};
use std::sync::{Mutex, MutexGuard, OnceLock};

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSApplicationDidBecomeActiveNotification,
    NSApplicationDidResignActiveNotification, NSWindowDidDeminiaturizeNotification,
    NSWindowDidMiniaturizeNotification, NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{
    ns_string, NSActivityOptions, NSArray, NSNotification, NSNotificationCenter,
    NSNotificationName, NSProcessInfo, NSString,
};

pub type WakeCallback = unsafe extern "C" fn(*mut c_void);
pub type FocusCallback = unsafe extern "C" fn(c_int, *mut c_void);

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSApp: *const AnyObject;
}

#[link(name = "Metal", kind = "framework")]
extern "C" {
    fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
}

extern "C" {
    static mach_task_self_: libc::mach_port_t;
}

const TASK_VM_INFO: libc::task_flavor_t = 22;
const TASK_VM_INFO_COUNT: libc::mach_msg_type_number_t =
    (size_of::<TaskVmInfo>() / size_of::<libc::natural_t>()) as libc::mach_msg_type_number_t;

/// Mirrors `<mach/task_info.h>` `task_vm_info_data_t` (`#pragma pack(push, 4)` on macOS).
#[repr(C, packed(4))]
struct TaskVmInfo {
    virtual_size: u64,
    region_count: i32,
    page_size: i32,
    resident_size: u64,
    resident_size_peak: u64,
    device: u64,
    device_peak: u64,
    internal: u64,
    internal_peak: u64,
    external: u64,
    external_peak: u64,
    reusable: u64,
    reusable_peak: u64,
    purgeable_volatile_pmap: u64,
    purgeable_volatile_resident: u64,
    purgeable_volatile_virtual: u64,
    compressed: u64,
    compressed_peak: u64,
    compressed_lifetime: u64,
    phys_footprint: u64,
    min_address: u64,
    max_address: u64,
    ledger_phys_footprint_peak: i64,
    ledger_purgeable_nonvolatile: i64,
    ledger_purgeable_novolatile_compressed: i64,
    ledger_purgeable_volatile: i64,
    ledger_purgeable_volatile_compressed: i64,
    ledger_tag_network_nonvolatile: i64,
    ledger_tag_network_nonvolatile_compressed: i64,
    ledger_tag_network_volatile: i64,
    ledger_tag_network_volatile_compressed: i64,
    ledger_tag_media_footprint: i64,
    ledger_tag_media_footprint_compressed: i64,
    ledger_tag_media_nofootprint: i64,
    ledger_tag_media_nofootprint_compressed: i64,
    ledger_tag_graphics_footprint: i64,
    ledger_tag_graphics_footprint_compressed: i64,
    ledger_tag_graphics_nofootprint: i64,
    ledger_tag_graphics_nofootprint_compressed: i64,
    ledger_tag_neural_footprint: i64,
    ledger_tag_neural_footprint_compressed: i64,
    ledger_tag_neural_nofootprint: i64,
    ledger_tag_neural_nofootprint_compressed: i64,
    limit_bytes_remaining: u64,
    decompressions: i32,
    ledger_swapins: i64,
    ledger_tag_neural_nofootprint_total: i64,
    ledger_tag_neural_nofootprint_peak: i64,
}

#[derive(Clone, Copy)]
struct RawCtx(*mut c_void);

// SAFETY: The caller-supplied callback context pointer is synchronized by the callback mutex
// and passed unchanged to the C-ABI callback, matching `appkit_shim.m`.
unsafe impl Send for RawCtx {}

#[derive(Clone, Copy)]
struct CallbackSlot<F> {
    cb: Option<F>,
    ctx: RawCtx,
}

impl<F> CallbackSlot<F> {
    const fn empty() -> Self {
        Self {
            cb: None,
            ctx: RawCtx(ptr::null_mut()),
        }
    }
}

struct ActivityToken(#[allow(dead_code)] Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: `NSProcessInfo` activity tokens are retained for the process lifetime and never mutated.
unsafe impl Send for ActivityToken {}
// SAFETY: `NSProcessInfo` activity tokens are retained for the process lifetime and never mutated.
unsafe impl Sync for ActivityToken {}

struct SendObserver(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: Notification observer tokens are only stored/removed under `OBSERVERS` synchronization.
unsafe impl Send for SendObserver {}

struct ObserverState {
    wake: Option<SendObserver>,
    focus: Vec<SendObserver>,
}

impl ObserverState {
    const fn new() -> Self {
        Self {
            wake: None,
            focus: Vec::new(),
        }
    }
}

static ACTIVITY_TOKEN: OnceLock<ActivityToken> = OnceLock::new();
static WAKE_LOCK: Mutex<CallbackSlot<WakeCallback>> = Mutex::new(CallbackSlot::empty());
static FOCUS_LOCK: Mutex<CallbackSlot<FocusCallback>> = Mutex::new(CallbackSlot::empty());
static OBSERVERS: Mutex<ObserverState> = Mutex::new(ObserverState::new());

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Registers (or replaces/clears) the wake callback and opaque context pointer.
pub fn register_wake_callback(cb: Option<WakeCallback>, ctx: *mut c_void) {
    let mut slot = lock_unpoisoned(&WAKE_LOCK);
    slot.cb = cb;
    slot.ctx = RawCtx(ctx);
}

/// Registers (or replaces/clears) the focus callback and opaque context pointer.
pub fn register_focus_callback(cb: Option<FocusCallback>, ctx: *mut c_void) {
    let mut slot = lock_unpoisoned(&FOCUS_LOCK);
    slot.cb = cb;
    slot.ctx = RawCtx(ctx);
}

fn dispatch_wake() {
    let slot = { *lock_unpoisoned(&WAKE_LOCK) };
    if let Some(cb) = slot.cb {
        // SAFETY: `cb` and `slot.ctx.0` were atomically captured together under `WAKE_LOCK`
        // and the lock was released prior to invocation.
        unsafe { cb(slot.ctx.0) };
    }
}

fn dispatch_focus(active: c_int) {
    let slot = { *lock_unpoisoned(&FOCUS_LOCK) };
    if let Some(cb) = slot.cb {
        // SAFETY: `cb` and `slot.ctx.0` were atomically captured together under `FOCUS_LOCK`
        // and the lock was released prior to invocation.
        unsafe { cb(active, slot.ctx.0) };
    }
}

fn compute_effective_focus(note: &NSNotification) -> c_int {
    // SAFETY: `NSApp` is an AppKit global pointer set once `[NSApplication sharedApplication]` runs.
    let app_ptr = unsafe { NSApp };
    if app_ptr.is_null() {
        return 0;
    }
    // SAFETY: `app_ptr` is non-null and points to the process-wide `NSApplication` singleton.
    let app: &AnyObject = unsafe { &*app_ptr };
    // SAFETY: `NSApplication` responds to `-isActive` returning `BOOL`.
    let is_active: bool = unsafe { msg_send![app, isActive] };
    let name = note.name();
    // SAFETY: `NSApplicationDidResignActiveNotification` is an AppKit extern notification name.
    let is_resign = name.isEqualToString(unsafe { NSApplicationDidResignActiveNotification });
    if !is_active || is_resign {
        return 0;
    }

    // SAFETY: `NSApplication` responds to `-windows` returning `NSArray<NSWindow *> *`.
    let windows: Retained<NSArray<AnyObject>> = unsafe { msg_send![app, windows] };
    if windows.count() == 0 {
        return 1;
    }

    // SAFETY: `NSWindowDidMiniaturizeNotification` is an AppKit extern notification name.
    let miniaturizing = if name.isEqualToString(unsafe { NSWindowDidMiniaturizeNotification }) {
        note.object()
    } else {
        None
    };
    let mini_ptr = miniaturizing
        .as_deref()
        .map_or(ptr::null(), |obj| obj as *const AnyObject);

    for win in windows.iter() {
        if Retained::as_ptr(&win) == mini_ptr {
            continue;
        }
        // SAFETY: Elements of `-[NSApplication windows]` are `NSWindow` instances responding to
        // `-isVisible` and `-isMiniaturized`.
        let visible: bool = unsafe { msg_send![&*win, isVisible] };
        // SAFETY: Same as above (`NSWindow -isMiniaturized`).
        let miniaturized: bool = unsafe { msg_send![&*win, isMiniaturized] };
        if visible && !miniaturized {
            return 1;
        }
    }
    0
}

/// Begins a process-lifetime power-assertion activity to prevent App Nap and idle display sleep.
pub fn begin_activity() {
    let _ = ACTIVITY_TOKEN.get_or_init(|| {
        autoreleasepool(|_| {
            // App Nap would slow the guest once the window is covered, and an idle Mac would sleep
            // under a running game; the activity lasts as long as the process.
            let options = NSActivityOptions::UserInitiated
                | NSActivityOptions::LatencyCritical
                | NSActivityOptions::IdleDisplaySleepDisabled;
            let token = NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(options, ns_string!("MacNeutron game VM"));
            ActivityToken(token)
        })
    });
}

/// Runs the Cocoa main event loop with accessory activation policy and wake/focus observers.
pub fn run_appkit_main_loop() {
    autoreleasepool(|_| {
        // On macOS 27 `.app` bundles, initializing `NSApplication` before
        // `NSActivityLatencyCritical` enables ~100 ms process-wide timer coalescing that later
        // `beginActivityWithOptions` calls do not clear.
        begin_activity();

        let Some(app_cls) = AnyClass::get(c"NSApplication") else {
            return;
        };
        // SAFETY: `+[NSApplication sharedApplication]` returns the singleton `NSApplication`
        // (caller must invoke `run_appkit_main_loop` on the main thread).
        let app: Retained<AnyObject> = unsafe { msg_send![app_cls, sharedApplication] };
        // No Dock icon until the game window shows (accessory, not regular).
        // SAFETY: `NSApplication` responds to `-setActivationPolicy:` with `NSApplicationActivationPolicy`.
        let _: bool = unsafe {
            msg_send![&app, setActivationPolicy: NSApplicationActivationPolicy::Accessory]
        };

        let needs_wake = lock_unpoisoned(&OBSERVERS).wake.is_none();
        if needs_wake {
            let ws_nc = NSWorkspace::sharedWorkspace().notificationCenter();
            let wake_block = RcBlock::new(|_note: NonNull<NSNotification>| {
                dispatch_wake();
            });
            // SAFETY: `NSWorkspaceDidWakeNotification` is a valid AppKit notification name,
            // `obj` and `queue` are `None`, and `wake_block` only accesses synchronized statics.
            let obs = unsafe {
                ws_nc.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidWakeNotification),
                    None,
                    None,
                    &wake_block,
                )
            };
            let mut state = lock_unpoisoned(&OBSERVERS);
            if state.wake.is_none() {
                state.wake = Some(SendObserver(obs));
            } else {
                // SAFETY: `obs` was just returned by `ws_nc.addObserverForName_object_queue_usingBlock`.
                unsafe { ws_nc.removeObserver(obs.as_ref()) };
            }
        }

        let nc = NSNotificationCenter::defaultCenter();
        let needs_focus = lock_unpoisoned(&OBSERVERS).focus.is_empty();
        if needs_focus {
            // SAFETY: These four statics are AppKit extern `NSNotificationName` constants.
            let names: [&NSNotificationName; 4] = unsafe {
                [
                    NSApplicationDidResignActiveNotification,
                    NSApplicationDidBecomeActiveNotification,
                    NSWindowDidMiniaturizeNotification,
                    NSWindowDidDeminiaturizeNotification,
                ]
            };
            let mut new_observers = Vec::with_capacity(names.len());
            for name in names {
                let focus_block = RcBlock::new(|note: NonNull<NSNotification>| {
                    // SAFETY: Notification center passes a valid non-null `NSNotification` pointer.
                    let note_ref = unsafe { note.as_ref() };
                    dispatch_focus(compute_effective_focus(note_ref));
                });
                // SAFETY: `name` is a valid `NSNotificationName`, `obj` and `queue` are `None`,
                // and `focus_block` only uses main-thread AppKit state and synchronized statics.
                let obs = unsafe {
                    nc.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        None,
                        None,
                        &focus_block,
                    )
                };
                new_observers.push(SendObserver(obs));
            }
            let mut state = lock_unpoisoned(&OBSERVERS);
            if state.focus.is_empty() {
                state.focus = new_observers;
            } else {
                for obs in new_observers {
                    // SAFETY: `obs` was just returned by `nc.addObserverForName_object_queue_usingBlock`.
                    unsafe { nc.removeObserver(obs.0.as_ref()) };
                }
            }
        }

        // SAFETY: `app` is the singleton `NSApplication` and `-run` runs the main event loop.
        let _: () = unsafe { msg_send![&app, run] };

        let (wake_observer, focus_observers) = {
            let mut state = lock_unpoisoned(&OBSERVERS);
            (state.wake.take(), std::mem::take(&mut state.focus))
        };
        for obs in focus_observers {
            // SAFETY: `obs` was registered on `nc` via `addObserverForName_object_queue_usingBlock`.
            unsafe { nc.removeObserver(obs.0.as_ref()) };
        }
        if let Some(obs) = wake_observer {
            let ws_nc = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: `obs` was registered on `ws_nc` via `addObserverForName_object_queue_usingBlock`.
            unsafe { ws_nc.removeObserver(obs.0.as_ref()) };
        }
    });
}

/// Returns `true` when the default Metal device's name contains `"paravirtual"` (case-insensitive).
pub fn gpu_is_paravirtual() -> bool {
    autoreleasepool(|_| {
        // SAFETY: `MTLCreateSystemDefaultDevice()` returns a +1 retained `id<MTLDevice>` or NULL.
        let Some(dev) = (unsafe { Retained::from_raw(MTLCreateSystemDefaultDevice()) }) else {
            return false;
        };
        // SAFETY: `MTLDevice` responds to `-name` returning `NSString *` (or nil).
        let name: Option<Retained<NSString>> = unsafe { msg_send![&dev, name] };
        name.map(|s| s.to_string().to_ascii_lowercase().contains("paravirtual"))
            .unwrap_or(false)
    })
}

/// Returns `(device_name, current_allocated_size, recommended_max_working_set_size)` for the default Metal device.
pub fn metal_memory_info() -> Option<(String, u64, u64)> {
    autoreleasepool(|_| {
        // SAFETY: `MTLCreateSystemDefaultDevice()` returns a +1 retained `id<MTLDevice>` or NULL.
        let dev = unsafe { Retained::from_raw(MTLCreateSystemDefaultDevice()) }?;
        // SAFETY: `MTLDevice` responds to `-name` returning `NSString *` (or nil).
        let name: Option<Retained<NSString>> = unsafe { msg_send![&dev, name] };
        let device_name = name.map(|s| s.to_string()).unwrap_or_default();
        // SAFETY: `MTLDevice` responds to `-currentAllocatedSize` returning `NSUInteger`.
        let allocated: usize = unsafe { msg_send![&dev, currentAllocatedSize] };
        // SAFETY: `MTLDevice` responds to `-recommendedMaxWorkingSetSize` returning `uint64_t`.
        let recommended: u64 = unsafe { msg_send![&dev, recommendedMaxWorkingSetSize] };
        Some((device_name, allocated as u64, recommended))
    })
}

/// Returns `(phys_footprint, resident_size, compressed)` in bytes for the current Mach task.
pub fn task_memory_info() -> Option<(u64, u64, u64)> {
    let mut info = MaybeUninit::<TaskVmInfo>::zeroed();
    let mut count = TASK_VM_INFO_COUNT;
    // SAFETY: `mach_task_self_` is the current task's Mach port, `info` is sized for
    // `TASK_VM_INFO_COUNT` (`task_vm_info_data_t`), and `task_info` fills it on `KERN_SUCCESS`.
    let kr = unsafe {
        libc::task_info(
            mach_task_self_,
            TASK_VM_INFO,
            info.as_mut_ptr().cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return None;
    }
    // SAFETY: `task_info` returned `KERN_SUCCESS`, so `info` is initialized.
    let info = unsafe { info.assume_init() };
    Some((info.phys_footprint, info.resident_size, info.compressed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    #[test]
    fn task_vm_info_layout_matches_macos_sdk() {
        assert_eq!(size_of::<TaskVmInfo>(), 372);
        assert_eq!(align_of::<TaskVmInfo>(), 4);
        assert_eq!(TASK_VM_INFO, 22);
        assert_eq!(TASK_VM_INFO_COUNT, 93);
        assert_eq!(offset_of!(TaskVmInfo, resident_size), 16);
        assert_eq!(offset_of!(TaskVmInfo, compressed), 120);
        assert_eq!(offset_of!(TaskVmInfo, phys_footprint), 144);
    }

    #[test]
    fn task_memory_info_returns_nonzero_footprint_and_rss() {
        let info = task_memory_info();
        assert!(
            info.is_some(),
            "task_memory_info should succeed for current process"
        );
        if let Some((footprint, rss, _compressed)) = info {
            assert!(
                footprint > 0,
                "expected phys_footprint > 0, got {footprint}"
            );
            assert!(rss > 0, "expected resident_size > 0, got {rss}");
        }
    }

    #[test]
    fn begin_activity_is_idempotent() {
        begin_activity();
        begin_activity();
        assert!(ACTIVITY_TOKEN.get().is_some());
    }

    #[test]
    fn begin_activity_preserves_short_sleep_latency() {
        begin_activity();
        let start = std::time::Instant::now();
        for _ in 0..4 {
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "expected 4x 4ms sleeps under LatencyCritical to take <100ms, took {elapsed:?}"
        );
    }

    #[test]
    fn metal_queries_succeed_without_panicking() {
        let _is_pv = gpu_is_paravirtual();
        if let Some((name, _allocated, recommended)) = metal_memory_info() {
            assert!(!name.is_empty(), "Metal device name should be non-empty");
            assert!(
                recommended > 0,
                "recommendedMaxWorkingSetSize should be > 0, got {recommended}"
            );
        }
    }

    #[test]
    fn wake_callback_registration_and_thread_safety() {
        unsafe extern "C" fn wake_a(ctx: *mut c_void) {
            if let Some(counter) = unsafe { (ctx as *const AtomicUsize).as_ref() } {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
        unsafe extern "C" fn wake_b(ctx: *mut c_void) {
            if let Some(counter) = unsafe { (ctx as *const AtomicUsize).as_ref() } {
                counter.fetch_add(10, Ordering::Relaxed);
            }
        }

        let count_a = AtomicUsize::new(0);
        let count_b = AtomicUsize::new(0);
        let ptr_a = (&count_a as *const AtomicUsize).cast_mut().cast::<c_void>();
        let ptr_b = (&count_b as *const AtomicUsize).cast_mut().cast::<c_void>();

        register_wake_callback(Some(wake_a), ptr_a);
        dispatch_wake();
        assert_eq!(count_a.load(Ordering::Relaxed), 1);

        register_wake_callback(Some(wake_b), ptr_b);
        dispatch_wake();
        assert_eq!(count_b.load(Ordering::Relaxed), 10);

        let done = AtomicBool::new(false);
        thread::scope(|s| {
            s.spawn(|| {
                let p_a = (&count_a as *const AtomicUsize).cast_mut().cast::<c_void>();
                let p_b = (&count_b as *const AtomicUsize).cast_mut().cast::<c_void>();
                for i in 0..500 {
                    if i % 2 == 0 {
                        register_wake_callback(Some(wake_a), p_a);
                    } else {
                        register_wake_callback(Some(wake_b), p_b);
                    }
                }
                done.store(true, Ordering::Release);
            });
            s.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    dispatch_wake();
                }
            });
        });

        register_wake_callback(None, ptr::null_mut());
        let final_a = count_a.load(Ordering::Relaxed);
        let final_b = count_b.load(Ordering::Relaxed);
        dispatch_wake();
        assert_eq!(count_a.load(Ordering::Relaxed), final_a);
        assert_eq!(count_b.load(Ordering::Relaxed), final_b);
    }

    #[test]
    fn focus_callback_registration_and_thread_safety() {
        const MAGIC_A: usize = 0xAA11_BB22;
        const MAGIC_B: usize = 0xCC33_DD44;

        struct FocusTarget {
            magic: usize,
            active_sum: AtomicUsize,
            mismatch: AtomicUsize,
        }

        unsafe extern "C" fn focus_a(active: c_int, ctx: *mut c_void) {
            if let Some(target) = unsafe { (ctx as *const FocusTarget).as_ref() } {
                if target.magic != MAGIC_A {
                    target.mismatch.fetch_add(1, Ordering::Relaxed);
                }
                target
                    .active_sum
                    .fetch_add(active as usize, Ordering::Relaxed);
            }
        }
        unsafe extern "C" fn focus_b(active: c_int, ctx: *mut c_void) {
            if let Some(target) = unsafe { (ctx as *const FocusTarget).as_ref() } {
                if target.magic != MAGIC_B {
                    target.mismatch.fetch_add(1, Ordering::Relaxed);
                }
                target
                    .active_sum
                    .fetch_add(active as usize, Ordering::Relaxed);
            }
        }

        let target_a = FocusTarget {
            magic: MAGIC_A,
            active_sum: AtomicUsize::new(0),
            mismatch: AtomicUsize::new(0),
        };
        let target_b = FocusTarget {
            magic: MAGIC_B,
            active_sum: AtomicUsize::new(0),
            mismatch: AtomicUsize::new(0),
        };
        let ptr_a = (&target_a as *const FocusTarget)
            .cast_mut()
            .cast::<c_void>();
        let ptr_b = (&target_b as *const FocusTarget)
            .cast_mut()
            .cast::<c_void>();

        register_focus_callback(Some(focus_a), ptr_a);
        dispatch_focus(1);
        assert_eq!(target_a.active_sum.load(Ordering::Relaxed), 1);

        register_focus_callback(Some(focus_b), ptr_b);
        dispatch_focus(2);
        assert_eq!(target_b.active_sum.load(Ordering::Relaxed), 2);

        let done = AtomicBool::new(false);
        thread::scope(|s| {
            s.spawn(|| {
                let p_a = (&target_a as *const FocusTarget)
                    .cast_mut()
                    .cast::<c_void>();
                let p_b = (&target_b as *const FocusTarget)
                    .cast_mut()
                    .cast::<c_void>();
                for i in 0..500 {
                    if i % 2 == 0 {
                        register_focus_callback(Some(focus_a), p_a);
                    } else {
                        register_focus_callback(Some(focus_b), p_b);
                    }
                }
                done.store(true, Ordering::Release);
            });
            s.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    dispatch_focus(1);
                }
            });
        });

        assert_eq!(target_a.mismatch.load(Ordering::Relaxed), 0);
        assert_eq!(target_b.mismatch.load(Ordering::Relaxed), 0);

        register_focus_callback(None, ptr::null_mut());
        let final_a = target_a.active_sum.load(Ordering::Relaxed);
        let final_b = target_b.active_sum.load(Ordering::Relaxed);
        dispatch_focus(1);
        assert_eq!(target_a.active_sum.load(Ordering::Relaxed), final_a);
        assert_eq!(target_b.active_sum.load(Ordering::Relaxed), final_b);
    }
}
