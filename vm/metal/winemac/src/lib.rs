#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_int, c_void, OsStr};
use std::mem::size_of;
use std::os::unix::fs::OpenOptionsExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use block2::DynBlock;
use dispatch2::DispatchQueue;
use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{class, define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSAutoresizingMaskOptions, NSCursor, NSEvent,
    NSEventModifierFlags, NSImage, NSScreen, NSView, NSViewLayerContentsRedrawPolicy, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSInteger, NSNotification, NSRunLoop, NSRunLoopCommonModes,
    NSString, NSThread, NSUInteger,
};

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "Metal", kind = "framework")]
extern "C" {}

#[repr(C)]
struct CGColor([u8; 0]);

// SAFETY: Objective-C `@encode(CGColorRef)` is `^{CGColor=}`.
unsafe impl RefEncode for CGColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct CAFrameRateRange {
    minimum: f32,
    maximum: f32,
    preferred: f32,
}

// SAFETY: Objective-C `@encode(CAFrameRateRange)` is `{CAFrameRateRange=fff}`.
unsafe impl Encode for CAFrameRateRange {
    const ENCODING: Encoding = Encoding::Struct(
        "CAFrameRateRange",
        &[f32::ENCODING, f32::ENCODING, f32::ENCODING],
    );
}

// SAFETY: Pointer encoding to `CAFrameRateRange`.
unsafe impl RefEncode for CAFrameRateRange {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {
    static CAFrameRateRangeDefault: CAFrameRateRange;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorBlack: *const c_void;
    fn CGColorGetConstantColor(color_name: *const c_void) -> *const CGColor;
    fn CGAssociateMouseAndMouseCursorPosition(connected: libc::c_int) -> i32;
}

pub type DispatchBlock = *mut DynBlock<dyn Fn()>;

/// winemetal's `struct macdrv_win_data`: it reads `client_cocoa_view` only.
#[repr(C)]
pub struct MacDrvWinData {
    pub hwnd: *mut c_void,
    pub cocoa_window: *mut c_void,
    pub cocoa_view: *mut c_void,
    pub client_cocoa_view: *mut c_void,
}

#[repr(C)]
pub struct MacDrvFunctions {
    pub init_display_devices: *const c_void,
    pub get_win_data: Option<unsafe extern "C" fn(*mut c_void) -> *mut MacDrvWinData>,
    pub release_win_data: Option<unsafe extern "C" fn(*mut MacDrvWinData)>,
    pub get_cocoa_window: *const c_void,
    pub create_metal_device: *const c_void,
    pub release_metal_device: *const c_void,
    pub view_create_metal_view:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void>,
    pub view_get_metal_layer: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub view_release_metal_view: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_main_thread: Option<unsafe extern "C" fn(DispatchBlock)>,
}

// SAFETY: `MacDrvFunctions` holds only function pointers and immutable null pointers.
unsafe impl Sync for MacDrvFunctions {}

fn on_main_rs<R: Send, F: FnOnce() -> R + Send>(f: F) -> R {
    if NSThread::isMainThread_class() {
        f()
    } else {
        let mut out: Option<R> = None;
        let out_ref = &mut out;
        DispatchQueue::main().exec_sync(|| {
            *out_ref = Some(f());
        });
        let Some(val) = out else {
            std::process::abort();
        };
        val
    }
}

/// # Safety
/// `b` must be null or a valid Objective-C `dispatch_block_t` (`DynBlock<dyn Fn()>`).
unsafe extern "C" fn on_main_c(b: DispatchBlock) {
    if b.is_null() {
        return;
    }
    if NSThread::isMainThread_class() {
        // SAFETY: `b` is a valid non-null block invoked on the main thread.
        unsafe {
            (*b).call(());
        }
    } else {
        // SAFETY: `b` is a valid non-null `dispatch_block_t` passed for synchronous main-queue dispatch.
        unsafe {
            DispatchQueue::main().exec_sync_with_block(b);
        }
    }
}

/* evdev (linux/input-event-codes.h). */
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const ABS_MAX: f64 = 32767.0;

const fn build_keymap() -> [u16; 128] {
    let mut m = [0u16; 128];
    m[0x00] = 30;
    m[0x01] = 31;
    m[0x02] = 32;
    m[0x03] = 33;
    m[0x04] = 35;
    m[0x05] = 34;
    m[0x06] = 44;
    m[0x07] = 45;
    m[0x08] = 46;
    m[0x09] = 47;
    m[0x0A] = 86;
    m[0x0B] = 48;
    m[0x0C] = 16;
    m[0x0D] = 17;
    m[0x0E] = 18;
    m[0x0F] = 19;
    m[0x10] = 21;
    m[0x11] = 20;
    m[0x12] = 2;
    m[0x13] = 3;
    m[0x14] = 4;
    m[0x15] = 5;
    m[0x16] = 7;
    m[0x17] = 6;
    m[0x18] = 13;
    m[0x19] = 10;
    m[0x1A] = 8;
    m[0x1B] = 12;
    m[0x1C] = 9;
    m[0x1D] = 11;
    m[0x1E] = 27;
    m[0x1F] = 24;
    m[0x20] = 22;
    m[0x21] = 26;
    m[0x22] = 23;
    m[0x23] = 25;
    m[0x24] = 28;
    m[0x25] = 38;
    m[0x26] = 36;
    m[0x27] = 40;
    m[0x28] = 37;
    m[0x29] = 39;
    m[0x2A] = 43;
    m[0x2B] = 51;
    m[0x2C] = 53;
    m[0x2D] = 49;
    m[0x2E] = 50;
    m[0x2F] = 52;
    m[0x30] = 15;
    m[0x31] = 57;
    m[0x32] = 41;
    m[0x33] = 14;
    m[0x35] = 1;
    m[0x36] = 126;
    m[0x37] = 125;
    m[0x38] = 42;
    m[0x39] = 58;
    m[0x3A] = 56;
    m[0x3B] = 29;
    m[0x3C] = 54;
    m[0x3D] = 100;
    m[0x3E] = 97;
    m[0x40] = 187;
    m[0x41] = 83;
    m[0x43] = 55;
    m[0x45] = 78;
    m[0x47] = 69;
    m[0x4B] = 98;
    m[0x4C] = 96;
    m[0x4E] = 74;
    m[0x4F] = 188;
    m[0x50] = 189;
    m[0x51] = 117;
    m[0x52] = 82;
    m[0x53] = 79;
    m[0x54] = 80;
    m[0x55] = 81;
    m[0x56] = 75;
    m[0x57] = 76;
    m[0x58] = 77;
    m[0x59] = 71;
    m[0x5A] = 190;
    m[0x5B] = 72;
    m[0x5C] = 73;
    m[0x5D] = 124;
    m[0x5E] = 89;
    m[0x5F] = 95;
    m[0x60] = 63;
    m[0x61] = 64;
    m[0x62] = 65;
    m[0x63] = 61;
    m[0x64] = 66;
    m[0x65] = 67;
    m[0x66] = 94;
    m[0x67] = 87;
    m[0x68] = 92;
    m[0x69] = 183;
    m[0x6A] = 186;
    m[0x6B] = 184;
    m[0x6D] = 68;
    m[0x6E] = 127;
    m[0x6F] = 88;
    m[0x71] = 185;
    m[0x72] = 110;
    m[0x73] = 102;
    m[0x74] = 104;
    m[0x75] = 111;
    m[0x76] = 62;
    m[0x77] = 107;
    m[0x78] = 60;
    m[0x79] = 109;
    m[0x7A] = 59;
    m[0x7B] = 105;
    m[0x7C] = 106;
    m[0x7D] = 108;
    m[0x7E] = 103;
    m
}

static KEYMAP: [u16; 128] = build_keymap();

static INPUT_SINK: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Bumped each time a Metal view attaches ([create_metal_view]), so a queued [mn_window_hide] from a previous
/// context's teardown aborts instead of hiding a window a new context is about to render into (launcher -> game).
static SHOW_EPOCH: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn mn_window_set_input_sink(sink: Option<unsafe extern "C" fn(u16, u16, i32)>) {
    let ptr = match sink {
        Some(f) => f as *mut c_void,
        None => ptr::null_mut(),
    };
    INPUT_SINK.store(ptr, Ordering::SeqCst);
}

fn post(kind: u16, code: u16, value: i32) {
    let ptr = INPUT_SINK.load(Ordering::SeqCst);
    if !ptr.is_null() {
        // SAFETY: `ptr` was stored from a valid `unsafe extern "C" fn(u16, u16, i32)` in `mn_window_set_input_sink`.
        let sink: unsafe extern "C" fn(u16, u16, i32) = unsafe { std::mem::transmute(ptr) };
        // SAFETY: `sink` accepts `(u16, u16, i32)`.
        unsafe {
            sink(kind, code, value);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestPlacement {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    monitor_width: u32,
    monitor_height: u32,
}

impl GuestPlacement {
    fn new(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        monitor_width: u32,
        monitor_height: u32,
    ) -> Option<Self> {
        if width == 0 || height == 0 || monitor_width == 0 || monitor_height == 0 {
            return None;
        }
        Some(Self {
            x,
            y,
            width,
            height,
            monitor_width,
            monitor_height,
        })
    }
}

thread_local! {
    static GAME_WANTS_CAPTURE: Cell<bool> = const { Cell::new(false) };
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    static AREAS: RefCell<HashMap<u64, Retained<MNWindowArea>>> = RefCell::new(HashMap::new());
    static PLACES: RefCell<HashMap<u64, GuestPlacement>> = RefCell::new(HashMap::new());
    static AREA_ORDER: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static LAST_PLACED: Cell<Option<u64>> = const { Cell::new(None) };
    static APPLIED_RES: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
}

struct MNInputViewIvars {
    down: RefCell<[u8; 0x120]>,
    captured: Cell<bool>,
    chord: Cell<bool>,
    by_hand: Cell<bool>,
    wheel: Cell<f64>,
    hwheel: Cell<f64>,
}

impl MNInputViewIvars {
    fn new() -> Self {
        Self {
            down: RefCell::new([0u8; 0x120]),
            captured: Cell::new(false),
            chord: Cell::new(false),
            by_hand: Cell::new(false),
            wheel: Cell::new(0.0),
            hwheel: Cell::new(0.0),
        }
    }
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MNInputViewIvars]
    struct MNInputView;

    impl MNInputView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            true
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: `self` is an `NSView` responding to `trackingAreas` and `removeTrackingArea:`.
            let areas: Retained<NSArray<AnyObject>> = unsafe { msg_send![self, trackingAreas] };
            for a in areas.iter() {
                // SAFETY: Each element in `trackingAreas` is a valid `NSTrackingArea`.
                unsafe {
                    let _: () = msg_send![self, removeTrackingArea: &*a];
                }
            }
            // NSTrackingMouseMoved (0x02) | NSTrackingActiveInKeyWindow (0x20) | NSTrackingInVisibleRect (0x200)
            let options: NSUInteger = 0x02 | 0x20 | 0x200;
            let cls = class!(NSTrackingArea);
            // SAFETY: Allocate and initialize an `NSTrackingArea` owned by `self`.
            let area: Retained<AnyObject> = unsafe {
                let alloc: Allocated<AnyObject> = msg_send![cls, alloc];
                msg_send![
                    alloc,
                    initWithRect: CGRect::ZERO,
                    options: options,
                    owner: self,
                    userInfo: ptr::null::<AnyObject>()
                ]
            };
            // SAFETY: `addTrackingArea:` accepts the newly created `NSTrackingArea`, then call super.
            unsafe {
                let _: () = msg_send![self, addTrackingArea: &*area];
                let _: () = msg_send![super(self), updateTrackingAreas];
            }
        }

        #[unsafe(method(releaseAll))]
        fn release_all(&self) {
            self.release_all_impl();
        }

        #[unsafe(method(gameWants:))]
        fn game_wants(&self, on: bool) {
            self.game_wants_impl(on);
        }

        #[unsafe(method(becameKey))]
        fn became_key(&self) {
            self.became_key_impl();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, e: &NSEvent) {
            let flags = e.modifierFlags();
            let code = e.keyCode();
            if !e.isARepeat() && !flags.contains(NSEventModifierFlags::Command) && (code as usize) < 128 {
                self.set_key(KEYMAP[code as usize], true);
            }
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, e: &NSEvent) {
            let code = e.keyCode();
            if (code as usize) < 128 {
                self.set_key(KEYMAP[code as usize], false);
            }
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, e: &NSEvent) {
            const MODS: [(u16, NSUInteger); 8] = [
                (0x38, 0x02),
                (0x3C, 0x04),
                (0x3B, 0x01),
                (0x3E, 0x2000),
                (0x3A, 0x20),
                (0x3D, 0x40),
                (0x37, 0x08),
                (0x36, 0x10),
            ];
            let flags = e.modifierFlags();
            let f = flags.0;
            let kc = e.keyCode();
            if kc == 0x39 {
                self.set_key(58, true);
                self.set_key(58, false);
                return;
            }
            for (vk, mask) in MODS {
                if vk == kc && vk != 0x37 && vk != 0x36 {
                    self.set_key(KEYMAP[kc as usize], (f & mask) != 0);
                }
            }
            let both = flags.contains(NSEventModifierFlags::Control)
                && flags.contains(NSEventModifierFlags::Option);
            let ivars = self.ivars();
            if both && !ivars.chord.get() {
                self.set_capture(!ivars.captured.get());
                ivars.by_hand.set(true);
            }
            ivars.chord.set(both);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            self.moved(e);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            self.moved(e);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, e: &NSEvent) {
            self.moved(e);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, e: &NSEvent) {
            self.moved(e);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            self.button(BTN_LEFT, e, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            self.button(BTN_LEFT, e, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, e: &NSEvent) {
            self.button(BTN_RIGHT, e, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, e: &NSEvent) {
            self.button(BTN_RIGHT, e, false);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, e: &NSEvent) {
            let offset = (e.buttonNumber() - 2).clamp(0, 2) as u16;
            self.button(BTN_MIDDLE + offset, e, true);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, e: &NSEvent) {
            let offset = (e.buttonNumber() - 2).clamp(0, 2) as u16;
            self.button(BTN_MIDDLE + offset, e, false);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, e: &NSEvent) {
            let k = if e.hasPreciseScrollingDeltas() { 0.1 } else { 1.0 };
            let ivars = self.ivars();
            let w = ivars.wheel.get() + e.scrollingDeltaY() * k;
            let hw = ivars.hwheel.get() + e.scrollingDeltaX() * k;
            let v = w.trunc() as i32;
            let h = hw.trunc() as i32;
            ivars.wheel.set(w - f64::from(v));
            ivars.hwheel.set(hw - f64::from(h));
            if v != 0 {
                post(EV_REL, REL_WHEEL, v);
            }
            if h != 0 {
                post(EV_REL, REL_HWHEEL, -h);
            }
            if v != 0 || h != 0 {
                post(EV_SYN, SYN_REPORT, 0);
            }
        }
    }
);

impl MNInputView {
    fn new(frame: CGRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MNInputViewIvars::new());
        // SAFETY: `super(this)` invokes `-[NSView initWithFrame:]` on the allocated `MNInputView`.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn release_all_impl(&self) {
        for c in 1..0x120u16 {
            self.set_key(c, false);
        }
        self.set_capture(false);
    }

    fn game_wants_impl(&self, on: bool) {
        self.ivars().by_hand.set(false);
        if self.window().is_some_and(|w| w.isKeyWindow()) {
            self.set_capture(on);
        }
    }

    fn became_key_impl(&self) {
        if GAME_WANTS_CAPTURE.get() && !self.ivars().by_hand.get() {
            self.set_capture(true);
        }
    }

    fn set_key(&self, code: u16, down: bool) {
        let idx = code as usize;
        let d = u8::from(down);
        let mut arr = self.ivars().down.borrow_mut();
        if code == 0 || idx >= arr.len() || arr[idx] == d {
            return;
        }
        arr[idx] = d;
        drop(arr);
        post(EV_KEY, code, i32::from(d));
        post(EV_SYN, SYN_REPORT, 0);
    }

    fn set_capture(&self, on: bool) {
        let ivars = self.ivars();
        if ivars.captured.get() == on {
            return;
        }
        ivars.captured.set(on);
        // SAFETY: `CGAssociateMouseAndMouseCursorPosition` takes a `boolean_t` (`0` or `1`).
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(i32::from(!on));
        }
        if on {
            NSCursor::hide();
        } else {
            NSCursor::unhide();
        }
    }

    fn moved(&self, e: &NSEvent) {
        if self.ivars().captured.get() {
            let dx = e.deltaX();
            let dy = e.deltaY();
            if dx != 0.0 {
                post(EV_REL, REL_X, dx.round() as i32);
            }
            if dy != 0.0 {
                post(EV_REL, REL_Y, dy.round() as i32);
            }
        } else {
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let s = self.bounds().size;
            let u = if s.width > 0.0 {
                (p.x / s.width).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let v = if s.height > 0.0 {
                (1.0 - p.y / s.height).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (mx, my) = map_guest_abs(u, v, active_placement(), screen_dims());
            let ax = (mx.clamp(0.0, 1.0) * ABS_MAX).round() as i32;
            let ay = (my.clamp(0.0, 1.0) * ABS_MAX).round() as i32;
            post(EV_ABS, ABS_X, ax);
            post(EV_ABS, ABS_Y, ay);
        }
        post(EV_SYN, SYN_REPORT, 0);
    }

    fn button(&self, b: u16, e: &NSEvent, down: bool) {
        if down && !self.ivars().captured.get() {
            self.moved(e);
        }
        self.set_key(b, down);
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct MNAppDelegate;

    // SAFETY: `MNAppDelegate` inherits `NSObject` and delegates `NSObjectProtocol` to it.
    unsafe impl NSObjectProtocol for MNAppDelegate {}

    // SAFETY: `MNAppDelegate` implements `NSApplicationDelegate` callbacks with matching Objective-C ABI.
    unsafe impl NSApplicationDelegate for MNAppDelegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            eprintln!("mn-window: quit refused while the VM runs: quit the game instead");
            NSApplicationTerminateReply::TerminateCancel
        }
    }
);

impl MNAppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: `super(this)` invokes `-[NSObject init]` on the allocated `MNAppDelegate`.
        unsafe { msg_send![super(this), init] }
    }
}

struct MNWindowDelegateIvars {
    display_link: RefCell<Option<Retained<AnyObject>>>,
}

impl Drop for MNWindowDelegate {
    fn drop(&mut self) {
        if let Some(dl) = self.ivars().display_link.borrow_mut().take() {
            // SAFETY: `dl` is a valid `CADisplayLink` responding to `-invalidate`.
            unsafe {
                let _: () = msg_send![&*dl, invalidate];
            }
        }
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MNWindowDelegateIvars]
    struct MNWindowDelegate;

    // SAFETY: `MNWindowDelegate` inherits `NSObject` and delegates `NSObjectProtocol` to it.
    unsafe impl NSObjectProtocol for MNWindowDelegate {}

    // SAFETY: `MNWindowDelegate` implements `NSWindowDelegate` callbacks with matching Objective-C ABI.
    unsafe impl NSWindowDelegate for MNWindowDelegate {
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, n: &NSNotification) {
            if let Some(obj) = n.object() {
                if let Ok(w) = obj.downcast::<NSWindow>() {
                    if let Some(cv) = w.contentView() {
                        if let Some(iv) = cv.downcast_ref::<MNInputView>() {
                            iv.release_all_impl();
                        }
                    }
                }
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, n: &NSNotification) {
            if let Some(obj) = n.object() {
                if let Ok(w) = obj.downcast::<NSWindow>() {
                    if let Some(cv) = w.contentView() {
                        if let Some(iv) = cv.downcast_ref::<MNInputView>() {
                            iv.became_key_impl();
                        }
                    }
                }
            }
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn window_did_change_screen(&self, n: &NSNotification) {
            if let Some(obj) = n.object() {
                if let Ok(w) = obj.downcast::<NSWindow>() {
                    let mtm = MainThreadMarker::from(self);
                    update_display_link_rate(self, &w, mtm);
                }
            }
        }
    }

    impl MNWindowDelegate {
        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, _sender: &AnyObject) {}
    }
);

impl MNWindowDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MNWindowDelegateIvars {
            display_link: RefCell::new(None),
        });
        // SAFETY: `super(this)` invokes `-[NSObject init]` on the allocated `MNWindowDelegate`.
        unsafe { msg_send![super(this), init] }
    }
}

fn update_display_link_rate(del: &MNWindowDelegate, w: &NSWindow, mtm: MainThreadMarker) {
    let guard = del.ivars().display_link.borrow();
    let Some(dl) = guard.as_ref() else {
        return;
    };
    let scr = w.screen().or_else(|| NSScreen::mainScreen(mtm));
    let max_fps = scr.map_or(120, |s| s.maximumFramesPerSecond());
    let range = if max_fps > 60 {
        let hz = max_fps as f32;
        CAFrameRateRange {
            minimum: hz,
            maximum: hz,
            preferred: hz,
        }
    } else {
        // SAFETY: `CAFrameRateRangeDefault` is a constant global exported by QuartzCore.
        unsafe { CAFrameRateRangeDefault }
    };
    // SAFETY: `dl` is a `CADisplayLink` responding to `-setPreferredFrameRateRange:`.
    unsafe {
        let _: () = msg_send![&**dl, setPreferredFrameRateRange: range];
    }
}

static MAX_DRAWABLES_WARNED: AtomicBool = AtomicBool::new(false);

fn desired_max_drawables_from(v: Option<&OsStr>, warned: &AtomicBool) -> NSUInteger {
    let Some(v) = v else {
        return 3;
    };
    if v.is_empty() {
        return 3;
    }
    if v == "2" {
        return 2;
    }
    if v == "3" {
        return 3;
    }
    if !warned.swap(true, Ordering::SeqCst) {
        eprintln!(
            "mn-window: MN_MAX_DRAWABLES={} isn't 2 or 3, using 3",
            v.to_string_lossy()
        );
    }
    3
}

fn desired_max_drawables() -> NSUInteger {
    let v = std::env::var_os("MN_MAX_DRAWABLES");
    desired_max_drawables_from(v.as_deref(), &MAX_DRAWABLES_WARNED)
}

/// Direct-to-display backing layer properties: opaque, no transaction present, no display sync.
///
/// Returned as `(opaque, presents_with_transaction, display_sync_enabled)`.
const fn backing_layer_direct_to_display() -> (bool, bool, bool) {
    (true, false, false)
}

struct MNMetalViewIvars {
    device: Retained<AnyObject>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MNMetalViewIvars]
    struct MNMetalView;

    impl MNMetalView {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<AnyObject> {
            let cls = class!(CAMetalLayer);
            // SAFETY: `+[CAMetalLayer layer]` returns an autoreleased `CAMetalLayer`.
            let layer: Retained<AnyObject> = unsafe { msg_send![cls, layer] };
            // SAFETY: `CGColorGetConstantColor(kCGColorBlack)` returns an immortal constant `CGColorRef`.
            let black = unsafe { CGColorGetConstantColor(kCGColorBlack) };
            let max_d = desired_max_drawables();
            let (opaque, presents_with_transaction, display_sync) =
                backing_layer_direct_to_display();
            // SAFETY: `layer` is a `CAMetalLayer` accepting these property setters.
            unsafe {
                let _: () = msg_send![&*layer, setDevice: &*self.ivars().device];
                let _: () = msg_send![&*layer, setFramebufferOnly: true];
                let _: () = msg_send![&*layer, setBackgroundColor: black];
                let _: () = msg_send![&*layer, setMaximumDrawableCount: max_d];
                let _: () = msg_send![&*layer, setOpaque: opaque];
                let _: () = msg_send![&*layer, setPresentsWithTransaction: presents_with_transaction];
                let supports: Bool =
                    msg_send![&*layer, respondsToSelector: sel!(setDisplaySyncEnabled:)];
                if supports.as_bool() {
                    let _: () = msg_send![&*layer, setDisplaySyncEnabled: display_sync];
                }
            }
            layer
        }

        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            true
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: CGPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl MNMetalView {
    fn new(frame: CGRect, device: &AnyObject, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MNMetalViewIvars {
            device: device.retain(),
        });
        // SAFETY: `super(this)` invokes `-[NSView initWithFrame:]` on the allocated `MNMetalView`.
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setWantsLayer(true);
        view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        view
    }
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct MNWindowArea;

    impl MNWindowArea {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: CGPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl MNWindowArea {
    fn new(frame: CGRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: `super(this)` invokes `-[NSView initWithFrame:]` on the allocated `MNWindowArea`.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

fn screen_dims() -> Option<(u32, u32)> {
    std::env::var("MN_SCREEN").ok().and_then(|s| parse_wxh(&s))
}

fn active_placement() -> Option<GuestPlacement> {
    AREA_ORDER.with(|order| {
        let order = order.borrow();
        AREAS.with(|areas| {
            let areas = areas.borrow();
            PLACES.with(|places| {
                let places = places.borrow();
                for &hwnd in order.iter().rev() {
                    if let Some(area) = areas.get(&hwnd) {
                        if !area.subviews().is_empty() {
                            if let Some(&p) = places.get(&hwnd) {
                                return Some(p);
                            }
                        }
                    }
                }
                LAST_PLACED.get().and_then(|hwnd| places.get(&hwnd).copied())
            })
        })
    })
}

fn map_guest_abs(
    u: f64,
    v: f64,
    place: Option<GuestPlacement>,
    screen: Option<(u32, u32)>,
) -> (f64, f64) {
    let Some(p) = place else {
        return (u, v);
    };
    if p.monitor_width == 0 || p.monitor_height == 0 {
        return (u, v);
    }
    let mw = f64::from(p.monitor_width);
    let mh = f64::from(p.monitor_height);
    let vx = f64::from(p.x) + u * f64::from(p.width);
    let vy = f64::from(p.y) + v * f64::from(p.height);
    let (sw, sh) = match screen {
        Some((w, h)) if w > 0 && h > 0 => (f64::from(w), f64::from(h)),
        _ => (mw, mh),
    };
    let scale = (sw / mw).min(sh / mh);
    let rx = (vx - mw * 0.5) * scale + sw * 0.5;
    let ry = (vy - mh * 0.5) * scale + sh * 0.5;
    (rx / sw, ry / sh)
}

fn compute_content_size_for_resolution(
    gw: u32,
    gh: u32,
    size_env: Option<(u32, u32)>,
    max_content: CGSize,
    backing_scale: f64,
) -> CGSize {
    if gw == 0 || gh == 0 {
        return CGSize::new(64.0, 64.0);
    }
    let aspect = f64::from(gw) / f64::from(gh);
    let (want_w, want_h) = if let Some((_ew, eh)) = size_env {
        let h = f64::from(eh);
        (h * aspect, h)
    } else {
        let scale = if backing_scale > 0.0 {
            backing_scale
        } else {
            1.0
        };
        (f64::from(gw) / scale, f64::from(gh) / scale)
    };
    let max_w = max_content.width.max(64.0);
    let max_h = max_content.height.max(64.0);
    if want_w <= max_w && want_h <= max_h {
        CGSize::new(want_w.round().max(1.0), want_h.round().max(1.0))
    } else if max_w / want_w <= max_h / want_h {
        let w = max_w.floor().max(1.0);
        let h = (w / aspect).round().clamp(1.0, max_h.floor().max(1.0));
        CGSize::new(w, h)
    } else {
        let h = max_h.floor().max(1.0);
        let w = (h * aspect).round().clamp(1.0, max_w.floor().max(1.0));
        CGSize::new(w, h)
    }
}

fn apply_resolution_to_window(
    win: &NSWindow,
    gw: u32,
    gh: u32,
    center_on_screen: bool,
    mtm: MainThreadMarker,
) {
    if gw < 64 || gh < 64 {
        return;
    }
    let screen = win.screen().or_else(|| NSScreen::mainScreen(mtm));
    let backing_scale = screen.as_ref().map_or(1.0, |s| s.backingScaleFactor());
    let visible = screen.as_ref().map_or(
        CGRect::new(CGPoint::ZERO, CGSize::new(1920.0, 1080.0)),
        |s| s.visibleFrame(),
    );
    let max_content = win.contentRectForFrameRect(visible).size;
    let size_env = std::env::var("MN_VM_WINDOW")
        .ok()
        .and_then(|s| parse_wxh(&s));
    let content_size =
        compute_content_size_for_resolution(gw, gh, size_env, max_content, backing_scale);
    win.setContentAspectRatio(CGSize::new(f64::from(gw), f64::from(gh)));
    let new_frame_size = win
        .frameRectForContentRect(CGRect::new(CGPoint::ZERO, content_size))
        .size;
    if center_on_screen {
        win.setContentSize(content_size);
        win.center();
    } else {
        let cur = win.frame();
        let cx = cur.origin.x + cur.size.width * 0.5;
        let cy = cur.origin.y + cur.size.height * 0.5;
        let max_x = (visible.origin.x + visible.size.width - new_frame_size.width)
            .max(visible.origin.x);
        let max_y = (visible.origin.y + visible.size.height - new_frame_size.height)
            .max(visible.origin.y);
        let x = (cx - new_frame_size.width * 0.5)
            .round()
            .clamp(visible.origin.x, max_x);
        let y = (cy - new_frame_size.height * 0.5)
            .round()
            .clamp(visible.origin.y, max_y);
        win.setFrame_display(CGRect::new(CGPoint::new(x, y), new_frame_size), true);
    }
    if let Some(cv) = win.contentView() {
        let bounds = cv.bounds();
        AREAS.with(|areas| {
            for area in areas.borrow().values() {
                area.setFrame(bounds);
            }
        });
    }
}

fn sync_window_to_active(mtm: MainThreadMarker) {
    let win = WINDOW.with(|w| w.borrow().clone());
    let Some(win) = win else {
        return;
    };
    let Some(p) = active_placement() else {
        return;
    };
    if p.width >= 64 && p.height >= 64 && APPLIED_RES.get() != Some((p.width, p.height)) {
        APPLIED_RES.set(Some((p.width, p.height)));
        apply_resolution_to_window(&win, p.width, p.height, false, mtm);
    }
}

fn area_of(hwnd: u64, mtm: MainThreadMarker) -> Retained<MNWindowArea> {
    let win = the_window(mtm);
    if let Some(a) = AREAS.with(|areas| areas.borrow().get(&hwnd).cloned()) {
        return a;
    }
    let Some(content) = win.contentView() else {
        std::process::abort();
    };
    let a = MNWindowArea::new(content.bounds(), mtm);
    a.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    AREAS.with(|areas| {
        areas.borrow_mut().insert(hwnd, a.clone());
    });
    AREA_ORDER.with(|order| {
        let mut o = order.borrow_mut();
        if !o.contains(&hwnd) {
            o.push(hwnd);
        }
    });
    content.addSubview(&a);
    a
}

#[unsafe(no_mangle)]
pub extern "C" fn mn_window_place(
    hwnd: u64,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    monitor_width: u32,
    monitor_height: u32,
) {
    let Some(p) = GuestPlacement::new(x, y, width, height, monitor_width, monitor_height) else {
        return;
    };
    DispatchQueue::main().exec_async(move || {
        PLACES.with(|places| {
            places.borrow_mut().insert(hwnd, p);
        });
        LAST_PLACED.set(Some(hwnd));
        if let Some(mtm) = MainThreadMarker::new() {
            sync_window_to_active(mtm);
        }
    });
}

fn parse_wxh(s: &str) -> Option<(u32, u32)> {
    let (w_str, h_str) = s.split_once('x')?;
    let w: u32 = w_str.parse().ok()?;
    let h: u32 = h_str.parse().ok()?;
    if (1..=16384).contains(&w) && (1..=16384).contains(&h) {
        Some((w, h))
    } else {
        None
    }
}

fn the_window(mtm: MainThreadMarker) -> Retained<NSWindow> {
    if let Some(existing) = WINDOW.with(|w| w.borrow().clone()) {
        return existing;
    }

    let mut w: u32 = 1280;
    let mut h: u32 = 720;
    let size_env = std::env::var("MN_VM_WINDOW").ok();
    if let Some(ref size) = size_env {
        if let Some((pw, ph)) = parse_wxh(size) {
            w = pw;
            h = ph;
        } else {
            eprintln!("mn-window: MN_VM_WINDOW={size} isn't WxH, 1280x720 instead");
            w = 1280;
            h = 720;
        }
    }

    let screen_dims = std::env::var("MN_SCREEN").ok().and_then(|s| parse_wxh(&s));
    let app = NSApplication::sharedApplication(mtm);
    if let Some((sw, sh)) = screen_dims {
        if size_env.is_none() {
            let room = NSScreen::mainScreen(mtm)
                .map_or(CGSize::new(1920.0, 1080.0), |s| s.visibleFrame().size);
            let k = (room.width / f64::from(sw)).min(room.height / f64::from(sh)) * 2.0 / 3.0;
            w = (f64::from(sw) * k).round() as u32;
            h = (f64::from(sh) * k).round() as u32;
        }
    }

    let rect = CGRect::new(CGPoint::ZERO, CGSize::new(f64::from(w), f64::from(h)));
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    // SAFETY: Initializing `NSWindow` on the main thread with valid rect, style mask, and NSBackingStoreBuffered (2).
    let win: Retained<NSWindow> = unsafe {
        let backing: NSUInteger = 2;
        msg_send![
            NSWindow::alloc(mtm),
            initWithContentRect: rect,
            styleMask: style,
            backing: backing,
            defer: false
        ]
    };
    // SAFETY: `setReleasedWhenClosed(false)` keeps `win` valid while held in `WINDOW`.
    unsafe {
        win.setReleasedWhenClosed(false);
    }

    let title_str = std::env::var("MN_APP_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "MacNeutron VM".to_string());
    win.setTitle(&NSString::from_str(&title_str));

    if let Some((sw, sh)) = screen_dims {
        win.setContentAspectRatio(CGSize::new(f64::from(sw), f64::from(sh)));
    }

    let input_view = MNInputView::new(rect, mtm);
    win.setContentView(Some(&input_view));
    input_view.setWantsLayer(true);
    win.setAcceptsMouseMovedEvents(true);

    let del = MNWindowDelegate::new(mtm);
    win.setDelegate(Some(ProtocolObject::from_ref(&*del)));

    win.makeFirstResponder(Some(&input_view));
    win.center();

    if app.delegate().is_none() {
        let app_del = MNAppDelegate::new(mtm);
        app.setDelegate(Some(ProtocolObject::from_ref(&*app_del)));
        // `NSApplication::delegate` is an unowned reference; keep alive for the process lifetime.
        std::mem::forget(app_del);
    }

    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    if let Ok(icon_path) = std::env::var("MN_APP_ICON") {
        if let Some(img) =
            NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(&icon_path))
        {
            // SAFETY: `setApplicationIconImage:` accepts `Some(&img)`.
            unsafe {
                app.setApplicationIconImage(Some(&img));
            }
        }
    }

    WINDOW.with(|slot| {
        *slot.borrow_mut() = Some(win.clone());
    });

    if let Some(p) = active_placement() {
        if p.width >= 64 && p.height >= 64 {
            APPLIED_RES.set(Some((p.width, p.height)));
            apply_resolution_to_window(&win, p.width, p.height, true, mtm);
        }
    }

    win.makeKeyAndOrderFront(None);
    app.activate();

    let pl = std::env::var_os("MN_PROMOTION_LOCK");
    if pl.as_deref() != Some(OsStr::new("0"))
        && win.respondsToSelector(sel!(displayLinkWithTarget:selector:))
    {
        // SAFETY: Checked `respondsToSelector:` for `displayLinkWithTarget:selector:` on `NSWindow` (macOS 14+).
        let dl: Option<Retained<AnyObject>> = unsafe {
            msg_send![&*win, displayLinkWithTarget: &*del, selector: sel!(onDisplayLink:)]
        };
        if let Some(dl) = dl {
            *del.ivars().display_link.borrow_mut() = Some(dl.clone());
            update_display_link_rate(&del, &win, mtm);
            let run_loop = NSRunLoop::mainRunLoop();
            // SAFETY: `dl` is a valid `CADisplayLink` and `NSRunLoopCommonModes` is a valid `NSRunLoopMode`.
            unsafe {
                let _: () =
                    msg_send![&*dl, addToRunLoop: &*run_loop, forMode: NSRunLoopCommonModes];
            }
        }
    }

    // `NSWindow::delegate` is an unowned reference; keep `del` alive for the window/process lifetime.
    std::mem::forget(del);

    if let Some(shown) = std::env::var_os("MN_WINDOW_SHOWN") {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644)
            .open(&shown);
    }

    win
}

#[unsafe(no_mangle)]
pub extern "C" fn mn_window_set_wanted_capture(on: c_int) {
    let want = on != 0;
    DispatchQueue::main().exec_async(move || {
        GAME_WANTS_CAPTURE.set(want);
        let win = WINDOW.with(|w| w.borrow().clone());
        if let Some(w) = win {
            if let Some(cv) = w.contentView() {
                if let Some(iv) = cv.downcast_ref::<MNInputView>() {
                    iv.game_wants_impl(want);
                }
            }
        }
    });
}

/// Whether [mn_window_hide] should hide the window when the guest's last GPU context ends: ON unless
/// MN_WINDOW_HIDE_ON_EXIT=0. Read per call (not cached) so tests and window-test.m can toggle it.
fn hide_on_exit_enabled_from(v: Option<&OsStr>) -> bool {
    v != Some(OsStr::new("0"))
}

/// Hides the VM window once the guest's last GPU context ends (the game exited or crashed), so it does not linger
/// showing a frozen frame through the power-off tail. wm/dispatch.rs calls it via dlsym when its context table
/// empties. Releases any captured mouse/keyboard, then orders the window out; a no-op with no window or the
/// kill-switch off. Runs on the caller's thread (libkrun's virtio-gpu worker), so the AppKit work is dispatched
/// to the main thread. A [SHOW_EPOCH] bumped by a newer [create_metal_view] aborts a hide already in flight, so a
/// launcher -> game handoff never blanks the window the game is attaching to.
#[unsafe(no_mangle)]
pub extern "C" fn mn_window_hide() {
    if !hide_on_exit_enabled_from(std::env::var_os("MN_WINDOW_HIDE_ON_EXIT").as_deref()) {
        return;
    }
    let epoch = SHOW_EPOCH.load(Ordering::Acquire);
    DispatchQueue::main().exec_async(move || {
        if SHOW_EPOCH.load(Ordering::Acquire) != epoch {
            return;
        }
        let win = WINDOW.with(|w| w.borrow().clone());
        let Some(win) = win else {
            return;
        };
        GAME_WANTS_CAPTURE.set(false);
        // SAFETY: main thread; downcast the content view to release any keys/capture the game held.
        if let Some(cv) = win.contentView() {
            if let Some(iv) = cv.downcast_ref::<MNInputView>() {
                iv.release_all_impl();
            }
        }
        win.orderOut(None);
    });
}

/// # Safety
/// `hwnd` is an opaque guest window handle passed through to `MacDrvWinData`.
unsafe extern "C" fn get_win_data(hwnd: *mut c_void) -> *mut MacDrvWinData {
    // SAFETY: Allocate zero-initialized `MacDrvWinData` via `libc::calloc`.
    let d = unsafe { libc::calloc(1, size_of::<MacDrvWinData>()) }.cast::<MacDrvWinData>();
    if d.is_null() {
        std::process::abort();
    }
    // SAFETY: `d` is non-null and uniquely owned here.
    unsafe {
        (*d).hwnd = hwnd;
    }
    let hwnd_key = hwnd as usize as u64;
    let (win_addr, area_addr) = on_main_rs(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            std::process::abort();
        };
        let win = the_window(mtm);
        let area = area_of(hwnd_key, mtm);
        (
            Retained::as_ptr(&win) as usize,
            Retained::as_ptr(&area) as usize,
        )
    });
    // SAFETY: `d` is valid and writable; `win_addr` and `area_addr` remain retained in `WINDOW` and `AREAS`.
    unsafe {
        (*d).cocoa_window = win_addr as *mut c_void;
        (*d).client_cocoa_view = area_addr as *mut c_void;
    }
    d
}

/// # Safety
/// `d` must be null or a pointer returned by `get_win_data`.
unsafe extern "C" fn release_win_data(d: *mut MacDrvWinData) {
    // SAFETY: `d` was allocated by `libc::calloc` in `get_win_data`.
    unsafe {
        libc::free(d.cast());
    }
}

/// # Safety
/// `v` must be a valid `MNWindowArea` pointer and `device` a valid `id<MTLDevice>`.
unsafe extern "C" fn create_metal_view(v: *mut c_void, device: *mut c_void) -> *mut c_void {
    let area_addr = v as usize;
    let dev_addr = device as usize;
    // A new view is attaching: bump the epoch so any mn_window_hide() queued from a previous context's teardown
    // aborts instead of hiding the window this view is about to render into (launcher -> game handoff).
    SHOW_EPOCH.fetch_add(1, Ordering::AcqRel);
    let view_addr = on_main_rs(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            std::process::abort();
        };
        // SAFETY: `area_addr` is a valid `NSView` (`MNWindowArea`) and `dev_addr` is a valid `id<MTLDevice>`.
        let area = unsafe { &*(area_addr as *const NSView) };
        // SAFETY: `dev_addr` is a valid Objective-C `MTLDevice` object.
        let dev = unsafe { &*(dev_addr as *const AnyObject) };
        // SAFETY: Main-thread AppKit view hierarchy query.
        if let Some(superview) = unsafe { area.superview() } {
            area.setFrame(superview.bounds());
        }
        let view = MNMetalView::new(area.bounds(), dev, mtm);
        let above: NSInteger = 1; // NSWindowAbove
                                  // SAFETY: Main-thread AppKit view hierarchy insertion above siblings.
        unsafe {
            let _: () = msg_send![area, addSubview: &*view, positioned: above, relativeTo: ptr::null::<NSView>()];
            if let Some(superview) = area.superview() {
                let _: () = msg_send![&*superview, addSubview: area, positioned: above, relativeTo: ptr::null::<NSView>()];
            }
        }
        let hwnd = AREAS.with(|areas| {
            areas
                .borrow()
                .iter()
                .find(|(_, a)| Retained::as_ptr(a) as usize == area_addr)
                .map(|(&k, _)| k)
        });
        if let Some(hwnd) = hwnd {
            AREA_ORDER.with(|order| {
                let mut o = order.borrow_mut();
                if let Some(pos) = o.iter().position(|&k| k == hwnd) {
                    o.remove(pos);
                }
                o.push(hwnd);
            });
        }
        sync_window_to_active(mtm);
        view.setFrame(area.bounds());
        // Re-show a window a previous context's mn_window_hide() ordered out (launcher -> game handoff).
        if let Some(win) = WINDOW.with(|w| w.borrow().clone()) {
            if !win.isVisible() {
                win.makeKeyAndOrderFront(None);
                NSApplication::sharedApplication(mtm).activate();
            }
        }
        // Return +1 retained pointer owned by `release_metal_view`.
        Retained::into_raw(view) as usize
    });
    view_addr as *mut c_void
}

/// # Safety
/// `v` must be null or a valid `NSView` pointer (`MNMetalView`).
unsafe extern "C" fn get_metal_layer(v: *mut c_void) -> *mut c_void {
    if v.is_null() {
        return ptr::null_mut();
    }
    let view_addr = v as usize;
    let layer_addr = on_main_rs(move || {
        // SAFETY: `view_addr` is a valid `NSView` responding to `-layer`.
        let view = unsafe { &*(view_addr as *const NSView) };
        // SAFETY: Calling `-[NSView layer]` on main thread returns an unretained `CALayer *`.
        let layer: *mut AnyObject = unsafe { msg_send![view, layer] };
        layer as usize
    });
    layer_addr as *mut c_void
}

/// # Safety
/// `v` must be null or a +1 retained `MNMetalView` pointer returned by `create_metal_view`.
unsafe extern "C" fn release_metal_view(v: *mut c_void) {
    if v.is_null() {
        return;
    }
    let view_addr = v as usize;
    on_main_rs(move || {
        let ptr = view_addr as *mut NSView;
        // SAFETY: `ptr` carries the +1 retain count from `create_metal_view` (`Retained::into_raw`).
        let view = unsafe { Retained::from_raw(ptr) };
        if let Some(view) = view {
            view.removeFromSuperview();
        }
        if let Some(mtm) = MainThreadMarker::new() {
            sync_window_to_active(mtm);
        }
    });
}

#[unsafe(no_mangle)]
pub static macdrv_functions: MacDrvFunctions = MacDrvFunctions {
    init_display_devices: ptr::null(),
    get_win_data: Some(get_win_data),
    release_win_data: Some(release_win_data),
    get_cocoa_window: ptr::null(),
    create_metal_device: ptr::null(),
    release_metal_device: ptr::null(),
    view_create_metal_view: Some(create_metal_view),
    view_get_metal_layer: Some(get_metal_layer),
    view_release_metal_view: Some(release_metal_view),
    on_main_thread: Some(on_main_c),
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use std::sync::atomic::AtomicI32;
    use std::sync::Mutex;

    static SINK_LOCK: Mutex<()> = Mutex::new(());
    static LAST_EV_TYPE: AtomicI32 = AtomicI32::new(-1);
    static LAST_EV_CODE: AtomicI32 = AtomicI32::new(-1);
    static LAST_EV_VAL: AtomicI32 = AtomicI32::new(0);
    static EV_COUNT: AtomicI32 = AtomicI32::new(0);

    unsafe extern "C" fn test_sink(kind: u16, code: u16, value: i32) {
        LAST_EV_TYPE.store(i32::from(kind), Ordering::SeqCst);
        LAST_EV_CODE.store(i32::from(code), Ordering::SeqCst);
        LAST_EV_VAL.store(value, Ordering::SeqCst);
        EV_COUNT.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn desired_max_drawables_parsing() {
        let warned = AtomicBool::new(false);
        assert_eq!(desired_max_drawables_from(None, &warned), 3);
        assert!(!warned.load(Ordering::SeqCst));

        assert_eq!(desired_max_drawables_from(Some(OsStr::new("")), &warned), 3);
        assert_eq!(
            desired_max_drawables_from(Some(OsStr::new("2")), &warned),
            2
        );
        assert_eq!(
            desired_max_drawables_from(Some(OsStr::new("3")), &warned),
            3
        );
        assert!(!warned.load(Ordering::SeqCst));

        assert_eq!(
            desired_max_drawables_from(Some(OsStr::new("99")), &warned),
            3
        );
        assert!(warned.load(Ordering::SeqCst));
    }

    #[test]
    fn hide_on_exit_env_parsing() {
        // ON unless MN_WINDOW_HIDE_ON_EXIT=0, the repo's default-ON kill-switch convention.
        assert!(hide_on_exit_enabled_from(None));
        assert!(hide_on_exit_enabled_from(Some(OsStr::new(""))));
        assert!(hide_on_exit_enabled_from(Some(OsStr::new("1"))));
        assert!(!hide_on_exit_enabled_from(Some(OsStr::new("0"))));
    }

    #[test]
    fn window_hide_without_a_window_is_a_noop() {
        // WINDOW is None on this thread (no NSWindow was created): mn_window_hide dispatches onto the main queue
        // and must return without blocking or panicking. The kill-switch itself is hide_on_exit_env_parsing.
        mn_window_hide();
    }

    #[test]
    fn keymap_spot_checks() {
        assert_eq!(KEYMAP[0x00], 30); // A
        assert_eq!(KEYMAP[0x0D], 17); // W
        assert_eq!(KEYMAP[0x35], 1); // Escape
        assert_eq!(KEYMAP[0x31], 57); // Space
        assert_eq!(KEYMAP[0x36], 126); // Right Command
        assert_eq!(KEYMAP[0x37], 125); // Left Command
        assert_eq!(KEYMAP[0x3B], 29); // Left Control
        assert_eq!(KEYMAP[0x3A], 56); // Left Option
        assert_eq!(KEYMAP[0x7E], 103); // Up Arrow
        assert_eq!(KEYMAP[0x7F], 0); // Unmapped
        assert_eq!(KEYMAP[0x34], 0); // Unmapped
    }

    #[test]
    fn input_sink_forwarding() {
        let _guard = SINK_LOCK.lock().unwrap();
        LAST_EV_TYPE.store(-1, Ordering::SeqCst);
        LAST_EV_CODE.store(-1, Ordering::SeqCst);
        LAST_EV_VAL.store(0, Ordering::SeqCst);
        EV_COUNT.store(0, Ordering::SeqCst);

        mn_window_set_input_sink(Some(test_sink));
        post(EV_REL, REL_X, 7);
        assert_eq!(EV_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_EV_TYPE.load(Ordering::SeqCst), i32::from(EV_REL));
        assert_eq!(LAST_EV_CODE.load(Ordering::SeqCst), i32::from(REL_X));
        assert_eq!(LAST_EV_VAL.load(Ordering::SeqCst), 7);

        mn_window_set_input_sink(None);
        post(EV_KEY, BTN_LEFT, 1);
        assert_eq!(EV_COUNT.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn macdrv_abi_layout() {
        assert_eq!(size_of::<MacDrvWinData>(), 32);
        assert_eq!(offset_of!(MacDrvWinData, hwnd), 0);
        assert_eq!(offset_of!(MacDrvWinData, cocoa_window), 8);
        assert_eq!(offset_of!(MacDrvWinData, cocoa_view), 16);
        assert_eq!(offset_of!(MacDrvWinData, client_cocoa_view), 24);

        assert_eq!(size_of::<MacDrvFunctions>(), 80);
        assert_eq!(offset_of!(MacDrvFunctions, init_display_devices), 0);
        assert_eq!(offset_of!(MacDrvFunctions, get_win_data), 8);
        assert_eq!(offset_of!(MacDrvFunctions, release_win_data), 16);
        assert_eq!(offset_of!(MacDrvFunctions, get_cocoa_window), 24);
        assert_eq!(offset_of!(MacDrvFunctions, create_metal_device), 32);
        assert_eq!(offset_of!(MacDrvFunctions, release_metal_device), 40);
        assert_eq!(offset_of!(MacDrvFunctions, view_create_metal_view), 48);
        assert_eq!(offset_of!(MacDrvFunctions, view_get_metal_layer), 56);
        assert_eq!(offset_of!(MacDrvFunctions, view_release_metal_view), 64);
        assert_eq!(offset_of!(MacDrvFunctions, on_main_thread), 72);

        assert!(macdrv_functions.init_display_devices.is_null());
        assert!(macdrv_functions.get_win_data.is_some());
        assert!(macdrv_functions.release_win_data.is_some());
        assert!(macdrv_functions.get_cocoa_window.is_null());
        assert!(macdrv_functions.create_metal_device.is_null());
        assert!(macdrv_functions.release_metal_device.is_null());
        assert!(macdrv_functions.view_create_metal_view.is_some());
        assert!(macdrv_functions.view_get_metal_layer.is_some());
        assert!(macdrv_functions.view_release_metal_view.is_some());
        assert!(macdrv_functions.on_main_thread.is_some());
    }

    #[test]
    fn guest_placement_validation() {
        assert!(GuestPlacement::new(0, 0, 0, 100, 1920, 1080).is_none());
        assert!(GuestPlacement::new(0, 0, 100, 0, 1920, 1080).is_none());
        assert!(GuestPlacement::new(0, 0, 100, 100, 0, 1080).is_none());
        assert!(GuestPlacement::new(0, 0, 100, 100, 1920, 0).is_none());
        assert!(GuestPlacement::new(-100, 20, 1280, 720, 2560, 1440).is_some());
    }

    #[test]
    fn content_size_for_resolution_cases() {
        let s1 = compute_content_size_for_resolution(
            2560,
            1440,
            None,
            CGSize::new(5120.0, 1387.0),
            1.0,
        );
        assert_eq!((s1.width, s1.height), (2466.0, 1387.0));

        let s2 = compute_content_size_for_resolution(
            1920,
            1080,
            None,
            CGSize::new(5120.0, 1387.0),
            1.0,
        );
        assert_eq!((s2.width, s2.height), (1920.0, 1080.0));

        let s3 = compute_content_size_for_resolution(
            2560,
            1440,
            None,
            CGSize::new(1728.0, 1050.0),
            2.0,
        );
        assert_eq!((s3.width, s3.height), (1280.0, 720.0));

        let s4 = compute_content_size_for_resolution(
            1024,
            768,
            Some((1280, 720)),
            CGSize::new(1728.0, 1050.0),
            2.0,
        );
        assert_eq!((s4.width, s4.height), (960.0, 720.0));
    }

    #[test]
    fn map_guest_abs_cases() {
        let p1 = GuestPlacement::new(1280, 0, 2560, 1440, 5120, 1440);
        let a0 = map_guest_abs(0.0, 0.5, p1, Some((5120, 1440)));
        let am = map_guest_abs(0.5, 0.5, p1, Some((5120, 1440)));
        let a1 = map_guest_abs(1.0, 0.5, p1, Some((5120, 1440)));
        assert!((a0.0 - 0.25).abs() < 1e-9 && (a0.1 - 0.5).abs() < 1e-9);
        assert!((am.0 - 0.5).abs() < 1e-9 && (am.1 - 0.5).abs() < 1e-9);
        assert!((a1.0 - 0.75).abs() < 1e-9 && (a1.1 - 0.5).abs() < 1e-9);

        let p2 = GuestPlacement::new(400, 195, 1920, 1080, 5120, 1440);
        let b0 = map_guest_abs(0.0, 0.0, p2, Some((5120, 1440)));
        let b1 = map_guest_abs(1.0, 1.0, p2, Some((5120, 1440)));
        assert!((b0.0 - 400.0 / 5120.0).abs() < 1e-9 && (b0.1 - 195.0 / 1440.0).abs() < 1e-9);
        assert!((b1.0 - 2320.0 / 5120.0).abs() < 1e-9 && (b1.1 - 1275.0 / 1440.0).abs() < 1e-9);

        let p3 = GuestPlacement::new(0, 0, 1920, 1080, 1920, 1080);
        let c0 = map_guest_abs(0.0, 0.0, p3, Some((5120, 1440)));
        let c1 = map_guest_abs(1.0, 1.0, p3, Some((5120, 1440)));
        assert!((c0.0 - 0.25).abs() < 1e-9 && (c0.1 - 0.0).abs() < 1e-9);
        assert!((c1.0 - 0.75).abs() < 1e-9 && (c1.1 - 1.0).abs() < 1e-9);

        let f = map_guest_abs(0.3, 0.7, None, Some((5120, 1440)));
        assert!((f.0 - 0.3).abs() < 1e-9 && (f.1 - 0.7).abs() < 1e-9);
    }
    #[test]
    fn backing_layer_direct_to_display_properties() {
        assert_eq!(backing_layer_direct_to_display(), (true, false, false));
        let cls = class!(CAMetalLayer);
        // SAFETY: `CAMetalLayer` responds to these property setters.
        unsafe {
            let opaque: Bool = msg_send![cls, instancesRespondToSelector: sel!(setOpaque:)];
            assert!(opaque.as_bool());
            let presents: Bool = msg_send![cls, instancesRespondToSelector: sel!(setPresentsWithTransaction:)];
            assert!(presents.as_bool());
            let sync: Bool = msg_send![cls, instancesRespondToSelector: sel!(setDisplaySyncEnabled:)];
            assert!(sync.as_bool());
        }
    }

}
