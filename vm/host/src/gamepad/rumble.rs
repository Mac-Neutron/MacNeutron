// Clean-room MIT main-thread owned CoreHaptics dual-motor rumble implementation.

use std::ptr;
use std::sync::{Mutex, OnceLock};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSError, NSSet, NSString};

pub const RUMBLE_MAX_SLOTS: usize = 4;
const RUMBLE_LOOP_SECONDS: f64 = 30.0;
const CH_HAPTIC_TIME_IMMEDIATE: f64 = 0.0;

#[link(name = "CoreHaptics", kind = "framework")]
extern "C" {
    static CHHapticEventParameterIDHapticIntensity: *const NSString;
    static CHHapticEventParameterIDHapticSharpness: *const NSString;
    static CHHapticEventTypeHapticContinuous: *const NSString;
    static CHHapticDynamicParameterIDHapticIntensityControl: *const NSString;
}

#[link(name = "GameController", kind = "framework")]
extern "C" {
    static GCHapticsLocalityDefault: *const NSString;
    static GCHapticsLocalityLeftHandle: *const NSString;
    static GCHapticsLocalityRightHandle: *const NSString;
}

#[derive(Clone)]
struct MainObj(Retained<AnyObject>);

// SAFETY: All `RUMBLE` accesses and mutations occur exclusively on the main queue/thread.
unsafe impl Send for MainObj {}

#[derive(Clone)]
struct MainLocality(*const NSString);

// SAFETY: `GCHapticsLocality*` constants are immutable global NSString pointers.
unsafe impl Send for MainLocality {}

struct RumbleMotor {
    engine: Option<MainObj>,
    player: Option<MainObj>,
    locality: Option<MainLocality>,
    sharpness: f32,
    engine_running: bool,
    playing: bool,
    gen: u64,
}

impl Default for RumbleMotor {
    fn default() -> Self {
        Self {
            engine: None,
            player: None,
            locality: None,
            sharpness: 0.0,
            engine_running: false,
            playing: false,
            gen: 0,
        }
    }
}

#[derive(Default)]
struct RumbleSlot {
    controller: Option<MainObj>,
    initialized: bool,
    dual: bool,
    left: RumbleMotor,
    right: RumbleMotor,
}

struct RumbleState {
    slots: [RumbleSlot; RUMBLE_MAX_SLOTS],
}

impl RumbleState {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| RumbleSlot::default()),
        }
    }
}

static RUMBLE: OnceLock<Mutex<RumbleState>> = OnceLock::new();

fn state() -> &'static Mutex<RumbleState> {
    RUMBLE.get_or_init(|| Mutex::new(RumbleState::new()))
}

fn lock_state() -> std::sync::MutexGuard<'static, RumbleState> {
    match state().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn motor_release_player(m: &mut RumbleMotor) {
    if let Some(ref player) = m.player {
        let null_err: *mut *mut NSError = ptr::null_mut();
        // SAFETY: `player.0` is a valid CHHapticAdvancedPatternPlayer; passing null error out-pointer is allowed.
        let _: Bool =
            unsafe { msg_send![&*player.0, stopAtTime: CH_HAPTIC_TIME_IMMEDIATE, error: null_err] };
    }
    m.player = None;
    m.playing = false;
}

fn motor_stop_engine(m: &mut RumbleMotor, release_engine: bool) {
    m.gen = m.gen.wrapping_add(1);
    motor_release_player(m);
    if let Some(ref engine) = m.engine {
        if m.engine_running {
            let null_handler: *const AnyObject = ptr::null();
            // SAFETY: `engine.0` is a valid CHHapticEngine; nil completionHandler is documented and allowed.
            let _: () = unsafe { msg_send![&*engine.0, stopWithCompletionHandler: null_handler] };
        }
        m.engine_running = false;
        if release_engine {
            m.engine = None;
        }
    }
}

fn handle_engine_stopped_or_reset(slot_idx: usize, motor_idx: usize, gen: u64) {
    if slot_idx >= RUMBLE_MAX_SLOTS {
        return;
    }
    let mut st = lock_state();
    let s = &mut st.slots[slot_idx];
    let m = if motor_idx == 0 {
        &mut s.left
    } else {
        &mut s.right
    };
    if m.gen != gen {
        return;
    }
    m.engine_running = false;
    m.playing = false;
    m.player = None;
}

fn motor_ensure_engine(
    slot_idx: usize,
    motor_idx: usize,
    m: &mut RumbleMotor,
    controller: &AnyObject,
) -> bool {
    // SAFETY: `controller` is a valid GCController; `haptics` returns `GCDeviceHaptics?`.
    let haptics: Option<Retained<AnyObject>> = unsafe { msg_send![controller, haptics] };
    let Some(haptics) = haptics else {
        return false;
    };

    if m.engine.is_none() {
        let Some(ref loc) = m.locality else {
            return false;
        };
        // SAFETY: `loc.0` is a valid `GCHapticsLocality` global NSString pointer.
        let Some(loc_ref) = (unsafe { loc.0.as_ref() }) else {
            return false;
        };
        // SAFETY: `haptics` is a valid GCDeviceHaptics; `createEngineWithLocality:` takes an NSString locality.
        let eng: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*haptics, createEngineWithLocality: loc_ref] };
        let Some(eng) = eng else {
            return false;
        };
        m.engine = Some(MainObj(eng));
    }

    let Some(ref engine) = m.engine else {
        return false;
    };

    if !m.engine_running {
        // Re-install handlers with current m.gen before starting so stop() cannot leave stale gen blocks.
        let gen = m.gen;
        let stopped_blk = RcBlock::new(move |_reason: isize| {
            DispatchQueue::main().exec_async(move || {
                handle_engine_stopped_or_reset(slot_idx, motor_idx, gen);
            });
        });
        let reset_blk = RcBlock::new(move || {
            DispatchQueue::main().exec_async(move || {
                handle_engine_stopped_or_reset(slot_idx, motor_idx, gen);
            });
        });
        // SAFETY: `engine.0` is a valid CHHapticEngine; `stoppedHandler` and `resetHandler` copy the blocks.
        unsafe {
            let _: () = msg_send![&*engine.0, setStoppedHandler: &*stopped_blk];
            let _: () = msg_send![&*engine.0, setResetHandler: &*reset_blk];
        }

        // SAFETY: `engine.0` is a valid CHHapticEngine; `startAndReturnError:` returns BOOL with out NSError**.
        let start_res: Result<(), Retained<NSError>> =
            unsafe { msg_send![&*engine.0, startAndReturnError: _] };
        if start_res.is_err() {
            m.player = None;
            m.playing = false;
            return false;
        }
        m.engine_running = true;
    }

    if m.player.is_none() {
        // SAFETY: CoreHaptics global parameter/type NSString pointers are valid when framework is linked.
        let (param_int_id, param_sharp_id, evt_type_cont) = unsafe {
            (
                CHHapticEventParameterIDHapticIntensity.as_ref(),
                CHHapticEventParameterIDHapticSharpness.as_ref(),
                CHHapticEventTypeHapticContinuous.as_ref(),
            )
        };
        let (Some(param_int_id), Some(param_sharp_id), Some(evt_type_cont)) =
            (param_int_id, param_sharp_id, evt_type_cont)
        else {
            return false;
        };

        // SAFETY: Allocating and initializing CoreHaptics parameter/event/pattern objects per Foundation/CoreHaptics ABI.
        let player: Option<Retained<AnyObject>> = unsafe {
            let p_int_alloc: Allocated<AnyObject> =
                msg_send![class!(CHHapticEventParameter), alloc];
            let p_int: Option<Retained<AnyObject>> = msg_send![
                p_int_alloc,
                initWithParameterID: param_int_id,
                value: 1.0_f32
            ];

            let p_sharp_alloc: Allocated<AnyObject> =
                msg_send![class!(CHHapticEventParameter), alloc];
            let p_sharp: Option<Retained<AnyObject>> = msg_send![
                p_sharp_alloc,
                initWithParameterID: param_sharp_id,
                value: m.sharpness
            ];

            let (Some(p_int), Some(p_sharp)) = (p_int, p_sharp) else {
                return false;
            };
            let params_arr = NSArray::from_slice(&[&*p_int, &*p_sharp]);

            let evt_alloc: Allocated<AnyObject> = msg_send![class!(CHHapticEvent), alloc];
            let evt: Option<Retained<AnyObject>> = msg_send![
                evt_alloc,
                initWithEventType: evt_type_cont,
                parameters: &*params_arr,
                relativeTime: 0.0_f64,
                duration: RUMBLE_LOOP_SECONDS
            ];
            let Some(evt) = evt else {
                return false;
            };

            let evts_arr = NSArray::from_slice(&[&*evt]);
            let empty_params: Retained<NSArray<AnyObject>> = NSArray::new();
            let pat_alloc: Allocated<AnyObject> = msg_send![class!(CHHapticPattern), alloc];
            let pat_res: Result<Retained<AnyObject>, Retained<NSError>> = msg_send![
                pat_alloc,
                initWithEvents: &*evts_arr,
                parameters: &*empty_params,
                error: _
            ];
            let Ok(pat) = pat_res else {
                return false;
            };

            let player_res: Result<Retained<AnyObject>, Retained<NSError>> = msg_send![
                &*engine.0,
                createAdvancedPlayerWithPattern: &*pat,
                error: _
            ];
            player_res.ok()
        };

        let Some(player) = player else {
            return false;
        };

        // SAFETY: `player` is a valid CHHapticAdvancedPatternPlayer.
        unsafe {
            let _: () = msg_send![&*player, setLoopEnabled: true];
            let _: () = msg_send![&*player, setLoopEnd: RUMBLE_LOOP_SECONDS];
        }
        m.player = Some(MainObj(player));
        m.playing = false;
    }

    true
}

fn motor_start_with_retry(
    slot_idx: usize,
    motor_idx: usize,
    m: &mut RumbleMotor,
    controller: &AnyObject,
    dyn_param: &AnyObject,
) {
    let dyn_arr = NSArray::from_slice(&[dyn_param]);
    if let Some(ref player) = m.player {
        // SAFETY: `player.0` is a valid CHHapticAdvancedPatternPlayer.
        let started: Result<(), Retained<NSError>> =
            unsafe { msg_send![&*player.0, startAtTime: CH_HAPTIC_TIME_IMMEDIATE, error: _] };
        if started.is_ok() {
            m.playing = true;
            let null_err: *mut *mut NSError = ptr::null_mut();
            // SAFETY: `player.0` is valid and `dyn_arr` is a valid NSArray of CHHapticDynamicParameter.
            let _: Bool = unsafe {
                msg_send![
                    &*player.0,
                    sendParameters: &*dyn_arr,
                    atTime: CH_HAPTIC_TIME_IMMEDIATE,
                    error: null_err
                ]
            };
            return;
        }
    }

    m.engine_running = false;
    motor_release_player(m);
    if motor_ensure_engine(slot_idx, motor_idx, m, controller) {
        if let Some(ref player) = m.player {
            let null_err: *mut *mut NSError = ptr::null_mut();
            // SAFETY: `player.0` was just recreated and is a valid CHHapticAdvancedPatternPlayer.
            let ok: bool = unsafe {
                msg_send![&*player.0, startAtTime: CH_HAPTIC_TIME_IMMEDIATE, error: null_err]
            };
            if ok {
                m.playing = true;
                // SAFETY: `player.0` and `dyn_arr` are valid.
                let _: Bool = unsafe {
                    msg_send![
                        &*player.0,
                        sendParameters: &*dyn_arr,
                        atTime: CH_HAPTIC_TIME_IMMEDIATE,
                        error: null_err
                    ]
                };
            }
        }
    }
}

fn motor_apply(
    slot_idx: usize,
    motor_idx: usize,
    m: &mut RumbleMotor,
    controller: &AnyObject,
    intensity: f32,
) {
    if intensity <= 0.0 {
        if m.playing {
            if let Some(ref player) = m.player {
                let null_err: *mut *mut NSError = ptr::null_mut();
                // SAFETY: `player.0` is a valid CHHapticAdvancedPatternPlayer.
                let _: Bool = unsafe {
                    msg_send![&*player.0, stopAtTime: CH_HAPTIC_TIME_IMMEDIATE, error: null_err]
                };
            }
            m.playing = false;
        }
        return;
    }
    let intensity = intensity.min(1.0);
    if !motor_ensure_engine(slot_idx, motor_idx, m, controller) {
        return;
    }

    // SAFETY: `CHHapticDynamicParameterIDHapticIntensityControl` is a valid CoreHaptics global NSString.
    let Some(param_id) = (unsafe { CHHapticDynamicParameterIDHapticIntensityControl.as_ref() })
    else {
        return;
    };
    // SAFETY: Allocating and initializing `CHHapticDynamicParameter`.
    let dyn_param: Option<Retained<AnyObject>> = unsafe {
        let alloc: Allocated<AnyObject> = msg_send![class!(CHHapticDynamicParameter), alloc];
        msg_send![
            alloc,
            initWithParameterID: param_id,
            value: intensity,
            relativeTime: 0.0_f64
        ]
    };
    let Some(dyn_param) = dyn_param else {
        return;
    };

    if !m.playing {
        motor_start_with_retry(slot_idx, motor_idx, m, controller, &dyn_param);
    } else {
        let dyn_arr = NSArray::from_slice(&[&*dyn_param]);
        let send_ok = if let Some(ref player) = m.player {
            // SAFETY: `player.0` and `dyn_arr` are valid.
            let res: Result<(), Retained<NSError>> = unsafe {
                msg_send![
                    &*player.0,
                    sendParameters: &*dyn_arr,
                    atTime: CH_HAPTIC_TIME_IMMEDIATE,
                    error: _
                ]
            };
            res.is_ok()
        } else {
            false
        };
        if !send_ok {
            m.playing = false;
            motor_start_with_retry(slot_idx, motor_idx, m, controller, &dyn_param);
        }
    }
}

fn slot_configure_localities(s: &mut RumbleSlot) {
    if s.initialized {
        return;
    }
    let Some(ref controller) = s.controller else {
        return;
    };
    // SAFETY: `controller.0` is a valid GCController.
    let haptics: Option<Retained<AnyObject>> = unsafe { msg_send![&*controller.0, haptics] };
    let Some(haptics) = haptics else {
        return;
    };
    // SAFETY: `haptics` is a valid GCDeviceHaptics; `supportedLocalities` returns `NSSet<GCHapticsLocality>`.
    let locs: Option<Retained<NSSet<NSString>>> =
        unsafe { msg_send![&*haptics, supportedLocalities] };
    let Some(locs) = locs else {
        return;
    };

    // SAFETY: `GCHapticsLocality*` symbols are valid global NSString pointers from GameController.framework.
    let (left_ptr, right_ptr, default_ptr) = unsafe {
        (
            GCHapticsLocalityLeftHandle,
            GCHapticsLocalityRightHandle,
            GCHapticsLocalityDefault,
        )
    };
    let has_dual = if let (Some(l), Some(r)) = (
        // SAFETY: Checking non-null pointers from GameController.framework.
        unsafe { left_ptr.as_ref() },
        // SAFETY: Checking non-null pointers from GameController.framework.
        unsafe { right_ptr.as_ref() },
    ) {
        // SAFETY: `locs` is an NSSet<NSString>; `l` and `r` are valid NSString references.
        unsafe {
            let has_l: bool = msg_send![&*locs, containsObject: l];
            let has_r: bool = msg_send![&*locs, containsObject: r];
            has_l && has_r
        }
    } else {
        false
    };

    if has_dual {
        s.dual = true;
        s.left.locality = Some(MainLocality(left_ptr));
        s.left.sharpness = 0.2;
        s.right.locality = Some(MainLocality(right_ptr));
        s.right.sharpness = 0.8;
    } else {
        s.dual = false;
        s.left.locality = Some(MainLocality(default_ptr));
        s.left.sharpness = 0.5;
        s.right.locality = None;
        s.right.sharpness = 0.0;
    }
    s.initialized = true;
}

pub fn attach(slot: usize, controller: Option<&AnyObject>) {
    if slot >= RUMBLE_MAX_SLOTS {
        return;
    }
    detach(slot);
    let Some(controller) = controller else {
        return;
    };
    autoreleasepool(|_| {
        // SAFETY: `controller` is a valid GCController Objective-C object.
        let retained =
            unsafe { Retained::retain(controller as *const AnyObject as *mut AnyObject) };
        if let Some(retained) = retained {
            let mut st = lock_state();
            let s = &mut st.slots[slot];
            s.controller = Some(MainObj(retained));
            s.initialized = false;
            s.dual = false;
        }
    });
}

pub fn detach(slot: usize) {
    if slot >= RUMBLE_MAX_SLOTS {
        return;
    }
    autoreleasepool(|_| {
        let mut st = lock_state();
        let s = &mut st.slots[slot];
        motor_stop_engine(&mut s.left, true);
        motor_stop_engine(&mut s.right, true);
        s.controller = None;
        s.initialized = false;
        s.dual = false;
    });
}

pub fn set(slot: usize, strong_mag: u16, weak_mag: u16) {
    if slot >= RUMBLE_MAX_SLOTS {
        return;
    }
    autoreleasepool(|_| {
        let mut st = lock_state();
        let s = &mut st.slots[slot];
        let Some(controller) = s.controller.clone() else {
            return;
        };
        // SAFETY: `controller.0` is a valid GCController.
        let haptics: Option<Retained<AnyObject>> = unsafe { msg_send![&*controller.0, haptics] };
        if haptics.is_none() {
            return;
        }

        let strong = f32::from(strong_mag) / 65535.0;
        let weak = f32::from(weak_mag) / 65535.0;
        if strong_mag == 0 && weak_mag == 0 {
            if !s.initialized {
                return;
            }
            let dual = s.dual;
            motor_apply(slot, 0, &mut s.left, &controller.0, 0.0);
            if dual {
                motor_apply(slot, 1, &mut s.right, &controller.0, 0.0);
            }
            return;
        }

        slot_configure_localities(s);
        if !s.initialized {
            return;
        }
        if s.dual {
            motor_apply(slot, 0, &mut s.left, &controller.0, strong);
            motor_apply(slot, 1, &mut s.right, &controller.0, weak);
        } else {
            motor_apply(slot, 0, &mut s.left, &controller.0, strong.max(weak));
        }
    });
}

pub fn stop(slot: usize) {
    if slot >= RUMBLE_MAX_SLOTS {
        return;
    }
    autoreleasepool(|_| {
        let mut st = lock_state();
        let s = &mut st.slots[slot];
        motor_stop_engine(&mut s.left, false);
        motor_stop_engine(&mut s.right, false);
    });
}

pub fn stop_all() {
    for i in 0..RUMBLE_MAX_SLOTS {
        stop(i);
    }
}
