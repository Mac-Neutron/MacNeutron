// Clean-room MIT GCController discovery, input snapshot, and HID device arbitration helpers.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{class, msg_send};
use objc2_foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSNotificationName, NSObjectProtocol,
    NSOperationQueue, NSString,
};

use super::hid::{normalize_name, HidDevInfo};
use super::mapping::{PadInput, PadProfile};

#[link(name = "GameController", kind = "framework")]
extern "C" {
    static GCControllerDidConnectNotification: *const NSNotificationName;
    static GCControllerDidDisconnectNotification: *const NSNotificationName;
}

pub struct GcObservers {
    connect_obs: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    disconnect_obs: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

// SAFETY: Notification observers are created and removed strictly on the main queue/thread.
unsafe impl Send for GcObservers {}

impl GcObservers {
    pub fn start(on_connect: fn(&AnyObject), on_disconnect: fn(&AnyObject)) -> Self {
        let mut obs = Self {
            connect_obs: None,
            disconnect_obs: None,
        };
        autoreleasepool(|_| {
            let nc = NSNotificationCenter::defaultCenter();
            let main_q = NSOperationQueue::mainQueue();

            // SAFETY: `GCControllerDidConnectNotification` is a valid GameController constant.
            if let Some(conn_name) = unsafe { GCControllerDidConnectNotification.as_ref() } {
                let conn_blk = RcBlock::new(move |note: NonNull<NSNotification>| {
                    // SAFETY: `note` is a valid NSNotification delivered by NSNotificationCenter.
                    let obj: Option<Retained<AnyObject>> =
                        unsafe { msg_send![note.as_ref(), object] };
                    if let Some(c) = obj {
                        on_connect(&c);
                    }
                });
                // SAFETY: Observing GCControllerDidConnectNotification on main NSOperationQueue.
                let token = unsafe {
                    nc.addObserverForName_object_queue_usingBlock(
                        Some(conn_name),
                        None,
                        Some(&main_q),
                        &conn_blk,
                    )
                };
                obs.connect_obs = Some(token);
            }

            // SAFETY: `GCControllerDidDisconnectNotification` is a valid GameController constant.
            if let Some(disc_name) = unsafe { GCControllerDidDisconnectNotification.as_ref() } {
                let disc_blk = RcBlock::new(move |note: NonNull<NSNotification>| {
                    // SAFETY: `note` is a valid NSNotification delivered by NSNotificationCenter.
                    let obj: Option<Retained<AnyObject>> =
                        unsafe { msg_send![note.as_ref(), object] };
                    if let Some(c) = obj {
                        on_disconnect(&c);
                    }
                });
                // SAFETY: Observing GCControllerDidDisconnectNotification on main NSOperationQueue.
                let token = unsafe {
                    nc.addObserverForName_object_queue_usingBlock(
                        Some(disc_name),
                        None,
                        Some(&main_q),
                        &disc_blk,
                    )
                };
                obs.disconnect_obs = Some(token);
            }

            // SAFETY: `[GCController controllers]` returns NSArray<GCController *>.
            let ctrls: Retained<NSArray<AnyObject>> =
                unsafe { msg_send![class!(GCController), controllers] };
            for c in ctrls {
                on_connect(&c);
            }
        });
        obs
    }

    pub fn stop(&mut self) {
        autoreleasepool(|_| {
            let nc = NSNotificationCenter::defaultCenter();
            if let Some(token) = self.connect_obs.take() {
                let obj: &AnyObject =
                    // SAFETY: Every `ProtocolObject<dyn NSObjectProtocol>` is an Objective-C `NSObject`/`AnyObject`.
                    unsafe { &*Retained::as_ptr(&token).cast::<AnyObject>() };
                // SAFETY: `token` was returned by `addObserverForName:object:queue:usingBlock:`.
                unsafe { nc.removeObserver(obj) };
            }
            if let Some(token) = self.disconnect_obs.take() {
                let obj: &AnyObject =
                    // SAFETY: Every `ProtocolObject<dyn NSObjectProtocol>` is an Objective-C `NSObject`/`AnyObject`.
                    unsafe { &*Retained::as_ptr(&token).cast::<AnyObject>() };
                // SAFETY: `token` was returned by `addObserverForName:object:queue:usingBlock:`.
                unsafe { nc.removeObserver(obj) };
            }
        });
    }
}

pub fn detect_profile(controller: &AnyObject) -> PadProfile {
    // SAFETY: `controller` is a valid GCController; `productCategory` and `vendorName` return NSString?.
    let (pc, vn): (Option<Retained<NSString>>, Option<Retained<NSString>>) = unsafe {
        (
            msg_send![controller, productCategory],
            msg_send![controller, vendorName],
        )
    };
    let pc_lower = pc.map(|s| s.to_string().to_ascii_lowercase());
    let vn_lower = vn.map(|s| s.to_string().to_ascii_lowercase());
    if pc_lower.as_deref().is_some_and(|s| s.contains("dualsense"))
        || vn_lower.as_deref().is_some_and(|s| s.contains("dualsense"))
    {
        return PadProfile::DualSense;
    }
    if pc_lower.as_deref().is_some_and(|s| s.contains("dualshock"))
        || vn_lower.as_deref().is_some_and(|s| s.contains("dualshock"))
    {
        return PadProfile::DualShock4;
    }
    PadProfile::Xbox360
}

fn axis_value(pad_or_stick: &AnyObject, sel: objc2::runtime::Sel) -> f32 {
    // SAFETY: `pad_or_stick` is a GCControllerDirectionPad; `xAxis`/`yAxis` returns GCControllerAxisInput.
    let axis: Option<Retained<AnyObject>> =
        unsafe { msg_send![pad_or_stick, performSelector: sel] };
    match axis {
        Some(ax) => {
            // SAFETY: `ax` is a GCControllerAxisInput; `value` returns float.
            unsafe { msg_send![&*ax, value] }
        }
        None => 0.0,
    }
}

fn button_pressed(btn: Option<&AnyObject>) -> u8 {
    match btn {
        Some(b) => {
            // SAFETY: `b` is a GCControllerButtonInput; `isPressed` returns BOOL.
            let pressed: bool = unsafe { msg_send![b, isPressed] };
            u8::from(pressed)
        }
        None => 0,
    }
}

pub fn read_gc_snapshot(gp: &AnyObject) -> PadInput {
    // SAFETY: `gp` is a valid GCExtendedGamepad. All selectors are standard Apple GameController APIs.
    unsafe {
        let lstick: Option<Retained<AnyObject>> = msg_send![gp, leftThumbstick];
        let rstick: Option<Retained<AnyObject>> = msg_send![gp, rightThumbstick];
        let dpad: Option<Retained<AnyObject>> = msg_send![gp, dpad];
        let lt: Option<Retained<AnyObject>> = msg_send![gp, leftTrigger];
        let rt: Option<Retained<AnyObject>> = msg_send![gp, rightTrigger];

        let btn_a: Option<Retained<AnyObject>> = msg_send![gp, buttonA];
        let btn_b: Option<Retained<AnyObject>> = msg_send![gp, buttonB];
        let btn_x: Option<Retained<AnyObject>> = msg_send![gp, buttonX];
        let btn_y: Option<Retained<AnyObject>> = msg_send![gp, buttonY];
        let lb: Option<Retained<AnyObject>> = msg_send![gp, leftShoulder];
        let rb: Option<Retained<AnyObject>> = msg_send![gp, rightShoulder];
        let opt: Option<Retained<AnyObject>> = msg_send![gp, buttonOptions];
        let menu: Option<Retained<AnyObject>> = msg_send![gp, buttonMenu];
        let home: Option<Retained<AnyObject>> = msg_send![gp, buttonHome];
        let l3: Option<Retained<AnyObject>> = msg_send![gp, leftThumbstickButton];
        let r3: Option<Retained<AnyObject>> = msg_send![gp, rightThumbstickButton];

        let (lx, ly) = match lstick {
            Some(ref s) => (
                axis_value(s, objc2::sel!(xAxis)),
                axis_value(s, objc2::sel!(yAxis)),
            ),
            None => (0.0, 0.0),
        };
        let (rx, ry) = match rstick {
            Some(ref s) => (
                axis_value(s, objc2::sel!(xAxis)),
                axis_value(s, objc2::sel!(yAxis)),
            ),
            None => (0.0, 0.0),
        };
        let (dpad_x, dpad_y) = match dpad {
            Some(ref s) => (
                axis_value(s, objc2::sel!(xAxis)),
                axis_value(s, objc2::sel!(yAxis)),
            ),
            None => (0.0, 0.0),
        };
        let lt_val: f32 = match lt {
            Some(ref b) => msg_send![&**b, value],
            None => 0.0,
        };
        let rt_val: f32 = match rt {
            Some(ref b) => msg_send![&**b, value],
            None => 0.0,
        };

        PadInput {
            lx,
            ly,
            rx,
            ry,
            lt: lt_val,
            rt: rt_val,
            dpad_x,
            dpad_y,
            a: button_pressed(btn_a.as_deref()),
            b: button_pressed(btn_b.as_deref()),
            x: button_pressed(btn_x.as_deref()),
            y: button_pressed(btn_y.as_deref()),
            lb: button_pressed(lb.as_deref()),
            rb: button_pressed(rb.as_deref()),
            lt_btn: button_pressed(lt.as_deref()),
            rt_btn: button_pressed(rt.as_deref()),
            options: button_pressed(opt.as_deref()),
            menu: button_pressed(menu.as_deref()),
            home: button_pressed(home.as_deref()),
            l3: button_pressed(l3.as_deref()),
            r3: button_pressed(r3.as_deref()),
        }
    }
}

pub fn extended_gamepad(controller: &AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: `controller` is a valid GCController.
    unsafe { msg_send![controller, extendedGamepad] }
}

pub fn attach_controller_handlers(
    controller: &AnyObject,
    slot_idx: usize,
    on_value_changed: fn(usize),
) {
    let main_q = DispatchQueue::main();
    // SAFETY: `controller` is a valid GCController; `handlerQueue` and `playerIndex` are standard properties.
    unsafe {
        let _: () = msg_send![controller, setHandlerQueue: main_q];
        let _: () = msg_send![controller, setPlayerIndex: slot_idx as isize];
    }
    if let Some(gp) = extended_gamepad(controller) {
        let blk = RcBlock::new(move |_gp: *mut AnyObject, _elem: *mut AnyObject| {
            on_value_changed(slot_idx);
        });
        // SAFETY: `gp` is a valid GCExtendedGamepad; `setValueChangedHandler:` copies the block.
        unsafe {
            let _: () = msg_send![&*gp, setValueChangedHandler: &*blk];
        }
    }
}

pub fn clear_controller_handlers(controller: &AnyObject) {
    if let Some(gp) = extended_gamepad(controller) {
        let null_blk: *const AnyObject = ptr::null();
        // SAFETY: `gp` is a valid GCExtendedGamepad; passing nil clears `valueChangedHandler`.
        unsafe {
            let _: () = msg_send![&*gp, setValueChangedHandler: null_blk];
        }
    }
}

pub fn supports_hid_device(hid_ref: *mut c_void) -> bool {
    if hid_ref.is_null() {
        return false;
    }
    // SAFETY: `hid_ref` is a valid IOHIDDeviceRef; `+[GCController supportsHIDDevice:]` takes IOHIDDeviceRef.
    unsafe { msg_send![class!(GCController), supportsHIDDevice: hid_ref] }
}

pub fn gccontroller_claims_hid(hid_ref: *mut c_void, info: &HidDevInfo) -> bool {
    if !supports_hid_device(hid_ref) {
        return false;
    }
    let hid_norm = normalize_name(&info.name);
    if hid_norm.is_empty() {
        return false;
    }
    autoreleasepool(|_| {
        // SAFETY: `[GCController controllers]` returns NSArray<GCController *>.
        let ctrls: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![class!(GCController), controllers] };
        for c in ctrls {
            // SAFETY: `c` is a GCController; `vendorName` and `productCategory` return NSString?.
            let (vn, pc): (Option<Retained<NSString>>, Option<Retained<NSString>>) =
                unsafe { (msg_send![&*c, vendorName], msg_send![&*c, productCategory]) };
            if let Some(vn) = vn {
                let vn_norm = normalize_name(&vn.to_string());
                if !vn_norm.is_empty()
                    && (vn_norm.contains(&hid_norm) || hid_norm.contains(&vn_norm))
                {
                    return true;
                }
            }
            if let Some(pc) = pc {
                let pc_norm = normalize_name(&pc.to_string());
                if !pc_norm.is_empty()
                    && (pc_norm.contains(&hid_norm) || hid_norm.contains(&pc_norm))
                {
                    return true;
                }
            }
        }
        false
    })
}
