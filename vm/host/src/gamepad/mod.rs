// Clean-room MIT GameController + IOHIDManager + CoreHaptics virtio-console gamepad host bridge.

pub mod gc;
pub mod hid;
pub mod mapping;
pub mod protocol;
pub mod rumble;
pub mod txq;

use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use block2::RcBlock;
use dispatch2::{
    DispatchObject, DispatchQueue, DispatchRetained, DispatchSemaphore, DispatchSource,
    DispatchTime,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;

use self::gc::GcObservers;
use self::hid::{HidCallbacks, HidDevInfo, HidDevice, HidKind};
use self::mapping::{PadEvState, PadProfile, DEADZONE};
use self::protocol::{
    encode_create, encode_ev_diff, encode_hid_create, encode_hid_get_reply, encode_hid_input,
    encode_hid_set_reply, encode_remove, parse_guest_line, GuestCommand, HID_MAX_REP,
};
use self::txq::PadTxQueue;

pub const MAX_SLOTS: usize = 4;
const MAX_AVAIL_HID: usize = 16;
const RX_BUF_CAP: usize = 16384;
const SHUTDOWN_WAIT_NS: i64 = 300 * 1_000_000;

// Minimal valid HID gamepad report descriptor (Report ID 1: 8 buttons, X/Y axes, 2B output, 4B feature).
const SELFTEST_HID_DESC: [u8; 65] = [
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xa1, 0x01, // Collection (Application)
    0x85, 0x01, //   Report ID (1)
    0x05, 0x09, //   Usage Page (Button)
    0x19, 0x01, //   Usage Minimum (1)
    0x29, 0x08, //   Usage Maximum (8)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x08, //   Report Count (8)
    0x81, 0x02, //   Input (Data,Var,Abs)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x30, //   Usage (X)
    0x09, 0x31, //   Usage (Y)
    0x15, 0x81, //   Logical Minimum (-127)
    0x25, 0x7f, //   Logical Maximum (127)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data,Var,Abs)
    0x06, 0x00, 0xff, //   Usage Page (Vendor Defined 0xFF00)
    0x09, 0x01, //   Usage (1)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xff, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x02, //   Report Count (2)
    0x91, 0x02, //   Output (Data,Var,Abs)
    0x09, 0x02, //   Usage (2)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x04, //   Report Count (4)
    0xb1, 0x02, //   Feature (Data,Var,Abs)
    0xc0, // End Collection
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SelftestPhase {
    #[default]
    Idle = 0,
    UinputWaitRumble = 1,
    UinputRumbling = 2,
    UhidActive = 3,
}

struct PadSlot {
    wr_fd: c_int,
    rd_fd: c_int,
    rd_src: Option<DispatchRetained<DispatchSource>>,
    wr_src: Option<DispatchRetained<DispatchSource>>,
    write_resumed: bool,
    txq: PadTxQueue,
    rx_buf: Vec<u8>,
    rx_discard: bool,

    hello_seen: bool,
    caps_hid: bool,
    uinput_active: bool,

    controller: Option<Retained<AnyObject>>,
    profile: PadProfile,
    prev_ev: PadEvState,

    hid_dev: *mut HidDevice,

    st_phase: SelftestPhase,
    st_seen_nonzero_rumble: bool,
    st_pulse_high: bool,
    st_got_hid_output: bool,
    st_got_hid_get: bool,
    st_got_hid_set: bool,
    st_timer: Option<DispatchRetained<DispatchSource>>,
}

impl Default for PadSlot {
    fn default() -> Self {
        Self {
            wr_fd: -1,
            rd_fd: -1,
            rd_src: None,
            wr_src: None,
            write_resumed: false,
            txq: PadTxQueue::new(),
            rx_buf: Vec::new(),
            rx_discard: false,
            hello_seen: false,
            caps_hid: false,
            uinput_active: false,
            controller: None,
            profile: PadProfile::Xbox360,
            prev_ev: PadEvState::default(),
            hid_dev: std::ptr::null_mut(),
            st_phase: SelftestPhase::Idle,
            st_seen_nonzero_rumble: false,
            st_pulse_high: false,
            st_got_hid_output: false,
            st_got_hid_get: false,
            st_got_hid_set: false,
            st_timer: None,
        }
    }
}

struct AvailHid {
    dev: *mut HidDevice,
    info: HidDevInfo,
    assigned_slot: Option<usize>,
}

impl Default for AvailHid {
    fn default() -> Self {
        Self {
            dev: std::ptr::null_mut(),
            info: HidDevInfo::default(),
            assigned_slot: None,
        }
    }
}

struct PadState {
    initialized: bool,
    paused: bool,
    selftest: bool,
    gen: u64,
    nslots: usize,
    slots: [PadSlot; MAX_SLOTS],
    avail_hid: [AvailHid; MAX_AVAIL_HID],
    gc_obs: Option<GcObservers>,
}

// SAFETY: All `PadState` mutations occur on the target serial queue (main queue in prod).
unsafe impl Send for PadState {}

impl PadState {
    fn new() -> Self {
        Self {
            initialized: false,
            paused: false,
            selftest: false,
            gen: 0,
            nslots: 0,
            slots: std::array::from_fn(|_| PadSlot::default()),
            avail_hid: std::array::from_fn(|_| AvailHid::default()),
            gc_obs: None,
        }
    }
}

static PAD_STATE: OnceLock<Mutex<PadState>> = OnceLock::new();
static PAD_INITIALIZED: AtomicBool = AtomicBool::new(false);

fn pad_state() -> &'static Mutex<PadState> {
    PAD_STATE.get_or_init(|| Mutex::new(PadState::new()))
}

fn lock_pad() -> std::sync::MutexGuard<'static, PadState> {
    match pad_state().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn target_queue() -> DispatchRetained<DispatchQueue> {
    #[cfg(test)]
    {
        static TEST_QUEUE: OnceLock<DispatchRetained<DispatchQueue>> = OnceLock::new();
        TEST_QUEUE
            .get_or_init(|| DispatchQueue::new("io.macneutron.gamepad.test", None))
            .clone()
    }
    #[cfg(not(test))]
    {
        DispatchQueue::main().retain()
    }
}

// --- Runtime slot TX / dispatch helpers ---

fn slot_flush_or_arm_locked(st: &mut PadState, slot_idx: usize) {
    if slot_idx >= st.nslots {
        return;
    }
    let s = &mut st.slots[slot_idx];
    if s.wr_fd < 0 || s.wr_src.is_none() {
        return;
    }
    if s.txq.flush_fd(s.wr_fd).is_err() {
        s.txq.clear();
        if s.write_resumed {
            s.write_resumed = false;
            if let Some(ref wr_src) = s.wr_src {
                wr_src.suspend();
            }
        }
        return;
    }
    let need_write = s.txq.has_pending();
    if let Some(ref wr_src) = s.wr_src {
        if need_write && !s.write_resumed {
            s.write_resumed = true;
            wr_src.resume();
        } else if !need_write && s.write_resumed {
            s.write_resumed = false;
            wr_src.suspend();
        }
    }
}

fn slot_send_control_locked(st: &mut PadState, slot_idx: usize, line: &[u8]) {
    if slot_idx >= st.nslots || line.is_empty() {
        return;
    }
    if st.slots[slot_idx].txq.push_control(line).is_ok() {
        slot_flush_or_arm_locked(st, slot_idx);
    }
}

fn slot_send_control(slot_idx: usize, line: &[u8]) {
    let mut st = lock_pad();
    slot_send_control_locked(&mut st, slot_idx, line);
}

fn slot_send_remove_locked(st: &mut PadState, slot_idx: usize) {
    slot_send_control_locked(st, slot_idx, encode_remove().as_bytes());
}

// --- GCController profile & input helpers ---

fn slot_emit_gc_update(slot_idx: usize) {
    let mut st = lock_pad();
    if !st.initialized || slot_idx >= st.nslots {
        return;
    }
    let (profile, prev_ev, line_opt) = {
        let s = &st.slots[slot_idx];
        if !s.hello_seen || !s.hid_dev.is_null() || !s.uinput_active {
            return;
        }
        let Some(ref c) = s.controller else {
            return;
        };
        let Some(gp) = gc::extended_gamepad(c) else {
            return;
        };
        let input = gc::read_gc_snapshot(&gp);
        let next = mapping::map_input(s.profile, &input, DEADZONE);
        let line = encode_ev_diff(s.profile, &s.prev_ev, &next);
        (s.profile, next, line)
    };
    let _ = profile;
    if let Some(line) = line_opt {
        st.slots[slot_idx].prev_ev = prev_ev;
        slot_send_control_locked(&mut st, slot_idx, line.as_bytes());
    }
}

fn slot_activate_uinput_locked(st: &mut PadState, slot_idx: usize) {
    let (create_line, can_activate) = {
        let s = &st.slots[slot_idx];
        if !s.hello_seen || s.controller.is_none() || !s.hid_dev.is_null() {
            (None, false)
        } else {
            (Some(encode_create(s.profile)), true)
        }
    };
    if !can_activate {
        return;
    }
    if let Some(line) = create_line {
        st.slots[slot_idx].prev_ev = PadEvState::default();
        st.slots[slot_idx].uinput_active = true;
        slot_send_control_locked(st, slot_idx, line.as_bytes());
    }
}

fn slot_activate_uinput(slot_idx: usize) {
    {
        let mut st = lock_pad();
        slot_activate_uinput_locked(&mut st, slot_idx);
    }
    slot_emit_gc_update(slot_idx);
}

// --- HID callbacks & slot pairing ---

fn on_hid_input_for_slot(slot_idx: usize, report: &[u8]) {
    let mut st = lock_pad();
    if !st.initialized || slot_idx >= st.nslots {
        return;
    }
    if report.is_empty() || report.len() > HID_MAX_REP {
        return;
    }
    let hid_dev = {
        let s = &st.slots[slot_idx];
        if !s.hello_seen || !s.caps_hid || s.hid_dev.is_null() {
            return;
        }
        s.hid_dev
    };
    let Some(line) = encode_hid_input(report) else {
        return;
    };
    // SAFETY: `hid_dev` is non-null and owned by this slot until `on_hid_gone_cb`.
    let uses_ids = unsafe { (*hid_dev).info().uses_report_ids };
    let report_id = if uses_ids { report[0] } else { 0 };
    if st.slots[slot_idx]
        .txq
        .push_hid_input(report_id, line.as_bytes())
        .is_ok()
    {
        slot_flush_or_arm_locked(&mut st, slot_idx);
    }
}

fn assign_available_hid_to_slots() {
    let activations: Vec<(usize, *mut HidDevice, Option<*mut HidDevice>, String)> = {
        let mut st = lock_pad();
        if st.selftest {
            return;
        }
        let mut out = Vec::new();
        for i in 0..MAX_AVAIL_HID {
            if st.avail_hid[i].dev.is_null() || st.avail_hid[i].assigned_slot.is_some() {
                continue;
            }
            let kind = st.avail_hid[i].info.kind;
            let mut target: Option<usize> = None;

            // Prefer pairing DualSense HID with a slot holding a DualSense GCController.
            if kind == HidKind::DualSense {
                for (s, sl) in st.slots.iter().enumerate().take(st.nslots) {
                    if sl.hello_seen
                        && sl.caps_hid
                        && sl.hid_dev.is_null()
                        && sl.controller.is_some()
                        && sl.profile == PadProfile::DualSense
                    {
                        target = Some(s);
                        break;
                    }
                }
            }
            if target.is_none() {
                for (s, sl) in st.slots.iter().enumerate().take(st.nslots) {
                    if sl.hello_seen
                        && sl.caps_hid
                        && sl.hid_dev.is_null()
                        && sl.controller.is_none()
                    {
                        target = Some(s);
                        break;
                    }
                }
            }
            if target.is_none() && kind == HidKind::DualSense {
                for (s, sl) in st.slots.iter().enumerate().take(st.nslots) {
                    if sl.hello_seen && sl.caps_hid && sl.hid_dev.is_null() {
                        target = Some(s);
                        break;
                    }
                }
            }

            let Some(slot_idx) = target else {
                continue;
            };
            let info = &st.avail_hid[i].info;
            let Some(line) = encode_hid_create(
                info.bus,
                info.vid,
                info.pid,
                info.ver,
                info.country,
                &info.desc,
                &info.name,
            ) else {
                continue;
            };

            let dev = st.avail_hid[i].dev;
            let prev_dev =
                if !st.slots[slot_idx].hid_dev.is_null() && st.slots[slot_idx].hid_dev != dev {
                    Some(st.slots[slot_idx].hid_dev)
                } else {
                    None
                };
            st.slots[slot_idx].uinput_active = false;
            st.slots[slot_idx].hid_dev = dev;
            st.avail_hid[i].assigned_slot = Some(slot_idx);
            out.push((slot_idx, dev, prev_dev, line));
        }
        out
    };

    for (slot_idx, dev, prev_dev, line) in activations {
        if let Some(old) = prev_dev {
            // SAFETY: `old` is a valid main-thread `HidDevice` pointer.
            unsafe { (*old).set_active(None) };
        }
        rumble::stop(slot_idx);
        // SAFETY: `dev` is a valid main-thread `HidDevice` pointer.
        unsafe { (*dev).set_active(Some((slot_idx, on_hid_input_for_slot))) };
        slot_send_control(slot_idx, line.as_bytes());
    }
}

fn on_hid_ready_cb(dev: *mut HidDevice, info: &HidDevInfo) {
    if dev.is_null() {
        return;
    }
    {
        let mut st = lock_pad();
        if !st.initialized {
            return;
        }
        let already = st.avail_hid.iter().any(|a| a.dev == dev);
        if !already {
            if let Some(entry) = st.avail_hid.iter_mut().find(|a| a.dev.is_null()) {
                entry.dev = dev;
                entry.info = info.clone();
                entry.assigned_slot = None;
            }
        }
    }
    assign_available_hid_to_slots();
}

fn on_hid_gone_cb(dev: *mut HidDevice, _info: &HidDevInfo) {
    if dev.is_null() {
        return;
    }
    // SAFETY: `dev` is a valid main-thread `HidDevice` until `on_hid_gone_cb` returns.
    unsafe { (*dev).set_active(None) };

    let action = {
        let mut st = lock_pad();
        let mut was_slot: Option<usize> = None;
        for a in &mut st.avail_hid {
            if a.dev == dev {
                was_slot = a.assigned_slot;
                *a = AvailHid::default();
                break;
            }
        }
        if let Some(slot_idx) = was_slot {
            if slot_idx < st.nslots && st.slots[slot_idx].hid_dev == dev {
                st.slots[slot_idx].hid_dev = std::ptr::null_mut();
                if st.slots[slot_idx].hello_seen {
                    if st.slots[slot_idx].controller.is_some() {
                        Some((slot_idx, true))
                    } else {
                        slot_send_remove_locked(&mut st, slot_idx);
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some((slot_idx, true)) = action {
        slot_activate_uinput(slot_idx);
    }
}

fn on_hid_get_reply_cb(slot_idx: usize, req_id: u32, err: u16, data: Option<&[u8]>) {
    let mut st = lock_pad();
    if !st.initialized || slot_idx >= st.nslots {
        return;
    }
    if let Some(line) = encode_hid_get_reply(req_id, err, data) {
        slot_send_control_locked(&mut st, slot_idx, line.as_bytes());
    }
}

fn on_hid_set_reply_cb(slot_idx: usize, req_id: u32, err: u16) {
    let mut st = lock_pad();
    if !st.initialized || slot_idx >= st.nslots {
        return;
    }
    let line = encode_hid_set_reply(req_id, err);
    slot_send_control_locked(&mut st, slot_idx, line.as_bytes());
}

fn attach_gccontroller(c: &AnyObject) {
    if gc::extended_gamepad(c).is_none() {
        return;
    }
    let c_ptr = c as *const AnyObject;
    let attached = {
        let mut st = lock_pad();
        if !st.initialized || st.selftest {
            return;
        }
        let already = st.slots[..st.nslots].iter().any(|s| {
            s.controller
                .as_ref()
                .is_some_and(|existing| std::ptr::eq(&**existing, c_ptr))
        });
        if already {
            return;
        }

        let mut slot_idx = st.slots[..st.nslots]
            .iter()
            .position(|s| s.controller.is_none() && s.hid_dev.is_null());
        if slot_idx.is_none() {
            slot_idx = st.slots[..st.nslots]
                .iter()
                .position(|s| s.controller.is_none());
        }
        let Some(slot_idx) = slot_idx else {
            return;
        };

        // SAFETY: `c` is a valid GCController ObjC object.
        let retained = unsafe { Retained::retain(c_ptr as *mut AnyObject) };
        let Some(retained) = retained else {
            return;
        };
        let profile = gc::detect_profile(c);
        let s = &mut st.slots[slot_idx];
        s.controller = Some(retained);
        s.profile = profile;
        (slot_idx, s.hello_seen, s.hid_dev.is_null(), s.caps_hid)
    };

    let (slot_idx, hello_seen, no_hid, caps_hid) = attached;
    rumble::attach(slot_idx, Some(c));
    gc::attach_controller_handlers(c, slot_idx, slot_emit_gc_update);

    if hello_seen && no_hid {
        slot_activate_uinput(slot_idx);
    }
    if hello_seen && caps_hid {
        assign_available_hid_to_slots();
    }
    hid::on_gccontroller_changed();
}

fn detach_gccontroller(c: &AnyObject) {
    let c_ptr = c as *const AnyObject;
    let found_slot = {
        let mut st = lock_pad();
        let mut found: Option<(usize, bool)> = None;
        for i in 0..st.nslots {
            let matches = st.slots[i]
                .controller
                .as_ref()
                .is_some_and(|existing| std::ptr::eq(&**existing, c_ptr));
            if !matches {
                continue;
            }
            let send_remove = st.slots[i].uinput_active
                && st.slots[i].hello_seen
                && st.slots[i].hid_dev.is_null();
            st.slots[i].uinput_active = false;
            st.slots[i].controller = None;
            found = Some((i, send_remove));
            break;
        }
        found
    };

    if let Some((slot_idx, send_remove)) = found_slot {
        gc::clear_controller_handlers(c);
        rumble::detach(slot_idx);
        if send_remove {
            let mut st = lock_pad();
            slot_send_remove_locked(&mut st, slot_idx);
        }
    }
    hid::on_gccontroller_changed();
}

// --- Selftest mode (MN_PAD_SELFTEST=1) ---

fn format_selftest_hid_output(rtype: hid::HidReportType, data: &[u8]) -> String {
    format!(
        "mn-pad-selftest: hid-output {} {}",
        rtype.as_str(),
        protocol::encode_hex(data)
    )
}

fn format_selftest_hid_get(req_id: u32, rtype: hid::HidReportType, rnum: u8) -> String {
    format!(
        "mn-pad-selftest: hid-get {} {} {}",
        req_id,
        rtype.as_str(),
        rnum
    )
}

fn format_selftest_hid_set(req_id: u32, rtype: hid::HidReportType, data: &[u8]) -> String {
    format!(
        "mn-pad-selftest: hid-set {} {} {}",
        req_id,
        rtype.as_str(),
        protocol::encode_hex(data)
    )
}

fn stop_selftest_timer_locked(s: &mut PadSlot) {
    if let Some(t) = s.st_timer.take() {
        t.cancel();
    }
}

fn start_selftest_timer_locked(st: &mut PadState, slot_idx: usize) {
    stop_selftest_timer_locked(&mut st.slots[slot_idx]);
    let q = target_queue();
    // SAFETY: Creating a periodic timer dispatch source on `q`.
    let timer = unsafe {
        DispatchSource::new(
            (&raw const dispatch2::_dispatch_source_type_timer).cast_mut(),
            0,
            0,
            Some(&q),
        )
    };
    timer.set_timer(DispatchTime::NOW.time(150_000_000), 200_000_000, 20_000_000);
    let gen = st.gen;
    let blk = RcBlock::new(move || {
        let mut st = lock_pad();
        if !st.initialized || !st.selftest || st.gen != gen {
            return;
        }
        let s = &mut st.slots[slot_idx];
        match s.st_phase {
            SelftestPhase::UinputWaitRumble => {
                s.st_pulse_high = !s.st_pulse_high;
                let ev = if s.st_pulse_high {
                    b"ev 1:304:1 3:0:16384\n".as_slice()
                } else {
                    b"ev 1:304:0 3:0:0\n".as_slice()
                };
                slot_send_control_locked(&mut st, slot_idx, ev);
            }
            SelftestPhase::UhidActive
                if !s.st_got_hid_output || !s.st_got_hid_get || !s.st_got_hid_set =>
            {
                let rep = [0x01u8, 0x05, 0x40, 0x80];
                if let Some(line) = encode_hid_input(&rep) {
                    slot_send_control_locked(&mut st, slot_idx, line.as_bytes());
                }
            }
            _ => {
                stop_selftest_timer_locked(s);
            }
        }
    });
    // SAFETY: Setting event handler block on `timer` before resuming.
    unsafe { timer.set_event_handler_with_block(RcBlock::as_ptr(&blk)) };
    timer.resume();
    st.slots[slot_idx].st_timer = Some(timer);
}

// --- Guest -> Host line handler ---

fn slot_handle_line(slot_idx: usize, raw_line: &str) {
    let Some(cmd) = parse_guest_line(raw_line) else {
        return;
    };

    match cmd {
        GuestCommand::Hello => {
            let (old_hid, activate_uinput, has_controller) = {
                let mut st = lock_pad();
                let selftest = st.selftest;
                let old_hid = {
                    let s = &mut st.slots[slot_idx];
                    s.hello_seen = true;
                    s.caps_hid = false;
                    s.uinput_active = false;
                    s.prev_ev = PadEvState::default();
                    if !s.hid_dev.is_null() {
                        let d = s.hid_dev;
                        s.hid_dev = std::ptr::null_mut();
                        Some(d)
                    } else {
                        None
                    }
                };
                if let Some(d) = old_hid {
                    for a in &mut st.avail_hid {
                        if a.dev == d {
                            a.assigned_slot = None;
                        }
                    }
                }

                if selftest && slot_idx == 0 {
                    {
                        let s = &mut st.slots[slot_idx];
                        s.st_phase = SelftestPhase::UinputWaitRumble;
                        s.st_seen_nonzero_rumble = false;
                        s.st_pulse_high = true;
                        s.st_got_hid_output = false;
                        s.st_got_hid_get = false;
                        s.st_got_hid_set = false;
                    }
                    let create_line = encode_create(PadProfile::Xbox360);
                    slot_send_control_locked(&mut st, slot_idx, create_line.as_bytes());
                    slot_send_control_locked(&mut st, slot_idx, b"ev 1:304:1 3:0:16384\n");
                    start_selftest_timer_locked(&mut st, slot_idx);
                    (old_hid, false, false)
                } else {
                    let has_ctrl = st.slots[slot_idx].controller.is_some();
                    (old_hid, true, has_ctrl)
                }
            };
            if let Some(d) = old_hid {
                // SAFETY: `d` is a valid main-thread `HidDevice` pointer.
                unsafe { (*d).set_active(None) };
            }
            if activate_uinput && has_controller {
                slot_activate_uinput(slot_idx);
            }
        }
        GuestCommand::CapsHid => {
            let run_assign = {
                let mut st = lock_pad();
                st.slots[slot_idx].caps_hid = true;
                !st.selftest
            };
            if run_assign {
                assign_available_hid_to_slots();
            }
        }
        GuestCommand::Rumble { strong, weak } => {
            let paused = {
                let mut st = lock_pad();
                if st.selftest && slot_idx == 0 {
                    eprintln!("mn-pad-selftest: rumble {} {}", strong, weak);
                    let s = &mut st.slots[slot_idx];
                    if strong > 0 || weak > 0 {
                        s.st_seen_nonzero_rumble = true;
                        s.st_phase = SelftestPhase::UinputRumbling;
                    } else if s.st_seen_nonzero_rumble
                        && s.st_phase == SelftestPhase::UinputRumbling
                    {
                        s.st_phase = SelftestPhase::UhidActive;
                        if let Some(hline) = encode_hid_create(
                            0x0003,
                            0x045e,
                            0x028e,
                            0x0114,
                            0x00,
                            &SELFTEST_HID_DESC,
                            "MacNeutron Selftest HID",
                        ) {
                            slot_send_control_locked(&mut st, slot_idx, hline.as_bytes());
                        }
                        let rep = [0x01u8, 0x05, 0x40, 0x80];
                        if let Some(iline) = encode_hid_input(&rep) {
                            slot_send_control_locked(&mut st, slot_idx, iline.as_bytes());
                        }
                        start_selftest_timer_locked(&mut st, slot_idx);
                    }
                    return;
                }
                st.paused
            };
            if !paused {
                rumble::set(slot_idx, strong, weak);
            }
        }
        GuestCommand::HidOutput { rtype, data } => {
            let hid_dev = {
                let mut st = lock_pad();
                if st.selftest && slot_idx == 0 {
                    eprintln!("{}", format_selftest_hid_output(rtype, &data));
                    st.slots[slot_idx].st_got_hid_output = true;
                    return;
                }
                let d = st.slots[slot_idx].hid_dev;
                if d.is_null() {
                    return;
                }
                d
            };
            // SAFETY: `hid_dev` is a valid main-thread `HidDevice` pointer.
            unsafe { hid::output_report(hid_dev, rtype, &data) };
        }
        GuestCommand::HidGet {
            req_id,
            rtype,
            rnum,
        } => {
            let hid_dev = {
                let mut st = lock_pad();
                if st.selftest && slot_idx == 0 {
                    eprintln!("{}", format_selftest_hid_get(req_id, rtype, rnum));
                    st.slots[slot_idx].st_got_hid_get = true;
                    drop(st);
                    let reply_data = [rnum, 0xca, 0xfe, 0x12, 0x34];
                    on_hid_get_reply_cb(slot_idx, req_id, 0, Some(&reply_data));
                    return;
                }
                st.slots[slot_idx].hid_dev
            };
            if !hid_dev.is_null() {
                // SAFETY: `hid_dev` is a valid main-thread `HidDevice` pointer.
                unsafe { hid::get_report(hid_dev, slot_idx, req_id, rtype, rnum) };
            } else {
                on_hid_get_reply_cb(slot_idx, req_id, libc::ENODEV as u16, None);
            }
        }
        GuestCommand::HidGetInvalid { req_id } => {
            on_hid_get_reply_cb(slot_idx, req_id, libc::EINVAL as u16, None);
        }
        GuestCommand::HidSet {
            req_id,
            rtype,
            data,
        } => {
            let hid_dev = {
                let mut st = lock_pad();
                if st.selftest && slot_idx == 0 {
                    eprintln!("{}", format_selftest_hid_set(req_id, rtype, &data));
                    st.slots[slot_idx].st_got_hid_set = true;
                    drop(st);
                    on_hid_set_reply_cb(slot_idx, req_id, 0);
                    return;
                }
                st.slots[slot_idx].hid_dev
            };
            if !hid_dev.is_null() {
                // SAFETY: `hid_dev` is a valid main-thread `HidDevice` pointer.
                unsafe { hid::set_report(hid_dev, slot_idx, req_id, rtype, &data) };
            } else {
                on_hid_set_reply_cb(slot_idx, req_id, libc::ENODEV as u16);
            }
        }
        GuestCommand::HidSetInvalid { req_id } => {
            on_hid_set_reply_cb(slot_idx, req_id, libc::EINVAL as u16);
        }
    }
}

fn slot_on_readable(slot_idx: usize) {
    let mut lines = Vec::new();
    {
        let mut st = lock_pad();
        let s = &mut st.slots[slot_idx];
        if s.rd_fd < 0 {
            return;
        }
        let mut tmp = [0u8; RX_BUF_CAP];
        loop {
            if s.rx_buf.len() >= RX_BUF_CAP - 1 {
                s.rx_buf.clear();
                s.rx_discard = true;
            }
            let max_read = (RX_BUF_CAP - 1) - s.rx_buf.len();
            // SAFETY: `s.rd_fd` is valid and `tmp[..max_read]` is writable.
            let n = unsafe { libc::read(s.rd_fd, tmp.as_mut_ptr().cast(), max_read) };
            if n > 0 {
                s.rx_buf.extend_from_slice(&tmp[..n as usize]);
                let mut start = 0usize;
                if s.rx_discard {
                    if let Some(pos) = s.rx_buf.iter().position(|&b| b == b'\n') {
                        start = pos + 1;
                        s.rx_discard = false;
                    } else {
                        s.rx_buf.clear();
                        continue;
                    }
                }
                while let Some(rel) = s.rx_buf[start..].iter().position(|&b| b == b'\n') {
                    let end = start + rel;
                    lines.push(String::from_utf8_lossy(&s.rx_buf[start..end]).into_owned());
                    start = end + 1;
                }
                let rem = s.rx_buf.len() - start;
                if rem >= RX_BUF_CAP - 1 {
                    s.rx_buf.clear();
                    s.rx_discard = true;
                } else if start > 0 {
                    s.rx_buf.drain(..start);
                }
                continue;
            }
            if n < 0 {
                // SAFETY: `__error()` returns the thread-local errno pointer on macOS.
                let err = unsafe { *libc::__error() };
                if err == libc::EINTR {
                    continue;
                }
                if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                    break;
                }
            }
            if let Some(ref rd_src) = s.rd_src {
                s.rd_fd = -1;
                rd_src.cancel();
            }
            break;
        }
    }

    for line in lines {
        slot_handle_line(slot_idx, &line);
    }
}

fn setup_fd_flags(fd: c_int, set_nosigpipe: bool) -> bool {
    // SAFETY: `fd` is checked `>= 0` before calling `setup_fd_flags`.
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD, 0);
        if fd_flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
        }
        let fl = libc::fcntl(fd, libc::F_GETFL, 0);
        if fl < 0 || libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) < 0 {
            return false;
        }
        if set_nosigpipe {
            let _ = libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1);
        }
    }
    true
}

fn close_fd_slice(fds: &[c_int]) {
    for &fd in fds {
        if fd >= 0 {
            // SAFETY: Closing caller-transferred valid file descriptor on init failure.
            unsafe { libc::close(fd) };
        }
    }
}

/// Public VM lifecycle API.
///
/// On valid arguments (`1 <= wr_fds.len() <= MAX_SLOTS` and `wr_fds.len() == rd_fds.len()`),
/// `init` takes ownership of all `wr_fds` and `rd_fds`, closing them on failure or on `shutdown()`.
pub fn init(wr_fds: &[c_int], rd_fds: &[c_int]) -> i32 {
    if wr_fds.is_empty() || wr_fds.len() > MAX_SLOTS || wr_fds.len() != rd_fds.len() {
        return -1;
    }
    if PAD_INITIALIZED.load(Ordering::Acquire) {
        shutdown();
    }

    let nslots = wr_fds.len();
    let st_env = std::env::var("MN_PAD_SELFTEST").unwrap_or_default();
    let selftest = !st_env.is_empty() && st_env != "0";

    let gen = {
        let mut st = lock_pad();
        st.initialized = false;
        st.paused = false;
        st.selftest = selftest;
        st.nslots = nslots;
        st.gc_obs = None;
        for a in &mut st.avail_hid {
            *a = AvailHid::default();
        }
        st.gen = st.gen.wrapping_add(1);
        for s in &mut st.slots {
            *s = PadSlot::default();
        }
        st.gen
    };

    let q = target_queue();

    for i in 0..nslots {
        let wfd = wr_fds[i];
        let rfd = rd_fds[i];
        if wfd < 0 || rfd < 0 || !setup_fd_flags(wfd, true) || !setup_fd_flags(rfd, false) {
            close_fd_slice(&wr_fds[i..]);
            close_fd_slice(&rd_fds[i..]);
            shutdown();
            return -1;
        }

        // SAFETY: Creating read and write dispatch sources for `rfd` and `wfd` on `q`.
        let (rsrc, wsrc) = unsafe {
            (
                DispatchSource::new(
                    (&raw const dispatch2::_dispatch_source_type_read).cast_mut(),
                    rfd as usize,
                    0,
                    Some(&q),
                ),
                DispatchSource::new(
                    (&raw const dispatch2::_dispatch_source_type_write).cast_mut(),
                    wfd as usize,
                    0,
                    Some(&q),
                ),
            )
        };

        let r_evt = RcBlock::new(move || {
            let active = {
                let st = lock_pad();
                st.initialized && st.gen == gen
            };
            if active {
                slot_on_readable(i);
            }
        });
        let r_cancel = RcBlock::new(move || {
            // SAFETY: `rfd` is owned exclusively by `rsrc` and closed on cancellation.
            unsafe { libc::close(rfd) };
        });
        let w_evt = RcBlock::new(move || {
            let mut st = lock_pad();
            if st.initialized && st.gen == gen {
                slot_flush_or_arm_locked(&mut st, i);
            }
        });
        let w_cancel = RcBlock::new(move || {
            // SAFETY: `wfd` is owned exclusively by `wsrc` and closed on cancellation.
            unsafe { libc::close(wfd) };
        });

        // SAFETY: Setting event and cancel handlers before resuming/storing sources.
        unsafe {
            rsrc.set_event_handler_with_block(RcBlock::as_ptr(&r_evt));
            rsrc.set_cancel_handler_with_block(RcBlock::as_ptr(&r_cancel));
            wsrc.set_event_handler_with_block(RcBlock::as_ptr(&w_evt));
            wsrc.set_cancel_handler_with_block(RcBlock::as_ptr(&w_cancel));
        }

        {
            let mut st = lock_pad();
            let s = &mut st.slots[i];
            s.wr_fd = wfd;
            s.rd_fd = rfd;
            s.rd_src = Some(rsrc.clone());
            s.wr_src = Some(wsrc);
            s.write_resumed = false;
        }
        rsrc.resume();
    }

    {
        let mut st = lock_pad();
        st.initialized = true;
        PAD_INITIALIZED.store(true, Ordering::Release);
    }

    if !selftest {
        let obs = GcObservers::start(attach_gccontroller, detach_gccontroller);
        {
            let mut st = lock_pad();
            st.gc_obs = Some(obs);
        }
        let _ = hid::init(HidCallbacks {
            on_ready: Some(on_hid_ready_cb),
            on_gone: Some(on_hid_gone_cb),
            on_get_reply: Some(on_hid_get_reply_cb),
            on_set_reply: Some(on_hid_set_reply_cb),
        });
    }

    0
}

fn shutdown_on_queue() {
    let (should_run, gc_obs, ctrls) = {
        let mut st = lock_pad();
        if !st.initialized && st.nslots == 0 {
            return;
        }
        st.initialized = false;
        PAD_INITIALIZED.store(false, Ordering::Release);
        let obs = st.gc_obs.take();
        let mut ctrls = Vec::new();
        for (i, s) in st.slots.iter_mut().enumerate() {
            stop_selftest_timer_locked(s);
            if let Some(c) = s.controller.take() {
                ctrls.push((i, c));
            }
            s.hid_dev = std::ptr::null_mut();
            if let Some(rd_src) = s.rd_src.take() {
                s.rd_fd = -1;
                rd_src.cancel();
            } else if s.rd_fd >= 0 {
                // SAFETY: Closing orphaned read descriptor.
                unsafe { libc::close(s.rd_fd) };
                s.rd_fd = -1;
            }
            if let Some(wr_src) = s.wr_src.take() {
                s.wr_fd = -1;
                wr_src.cancel();
                // libdispatch crashes if a suspended dispatch_source is released without resuming.
                if !s.write_resumed {
                    s.write_resumed = true;
                    wr_src.resume();
                }
            } else if s.wr_fd >= 0 {
                // SAFETY: Closing orphaned write descriptor.
                unsafe { libc::close(s.wr_fd) };
                s.wr_fd = -1;
            }
            s.txq.clear();
            s.rx_buf.clear();
            s.rx_discard = false;
            s.hello_seen = false;
            s.caps_hid = false;
            s.uinput_active = false;
            s.profile = PadProfile::Xbox360;
            s.prev_ev = PadEvState::default();
            s.st_phase = SelftestPhase::Idle;
            s.st_seen_nonzero_rumble = false;
            s.st_pulse_high = false;
            s.st_got_hid_output = false;
            s.st_got_hid_get = false;
            s.st_got_hid_set = false;
        }
        st.paused = false;
        st.selftest = false;
        st.nslots = 0;
        for a in &mut st.avail_hid {
            *a = AvailHid::default();
        }
        (true, obs, ctrls)
    };

    if !should_run {
        return;
    }

    rumble::stop_all();
    hid::shutdown();
    if let Some(mut obs) = gc_obs {
        obs.stop();
    }
    for (i, c) in ctrls {
        gc::clear_controller_handlers(&c);
        rumble::detach(i);
    }
}

pub fn shutdown() {
    #[cfg(not(test))]
    // SAFETY: `pthread_main_np()` is a standard macOS libSystem query.
    if unsafe { libc::pthread_main_np() } != 0 {
        shutdown_on_queue();
        return;
    }

    let done = DispatchSemaphore::new(0);
    let done_sig = done.clone();
    target_queue().exec_async(move || {
        shutdown_on_queue();
        done_sig.signal();
    });
    let _ = done.try_acquire(DispatchTime::NOW.time(SHUTDOWN_WAIT_NS));
}

pub fn set_paused(paused: bool) {
    let apply = move || {
        {
            let mut st = lock_pad();
            st.paused = paused;
        }
        if paused {
            rumble::stop_all();
        }
    };

    #[cfg(not(test))]
    // SAFETY: `pthread_main_np()` is a standard macOS libSystem query.
    if unsafe { libc::pthread_main_np() } != 0 {
        apply();
        return;
    }

    target_queue().exec_async(apply);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::thread;
    use std::time::{Duration, Instant};

    static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
        match TEST_LOCK.get_or_init(|| Mutex::new(())).lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn last_errno() -> i32 {
        // SAFETY: `__error()` returns thread-local errno pointer on macOS.
        unsafe { *libc::__error() }
    }

    fn read_line_timeout(fd: c_int, timeout_ms: u64) -> Option<String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut line = Vec::new();
        while Instant::now() < deadline {
            let mut c = 0u8;
            // SAFETY: `fd` is a valid non-blocking pipe fd; `c` is a 1-byte buffer.
            let n = unsafe { libc::read(fd, (&mut c as *mut u8).cast::<c_void>(), 1) };
            if n == 1 {
                if c == b'\n' {
                    return Some(String::from_utf8_lossy(&line).into_owned());
                }
                if line.len() < 2047 {
                    line.push(c);
                }
                continue;
            }
            let err = last_errno();
            if n < 0 && (err == libc::EAGAIN || err == libc::EWOULDBLOCK || err == libc::EINTR) {
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            return None;
        }
        None
    }

    fn write_all(fd: c_int, s: &[u8]) {
        let mut off = 0usize;
        while off < s.len() {
            // SAFETY: `fd` is a valid pipe fd and `&s[off..]` is valid.
            let n = unsafe { libc::write(fd, s[off..].as_ptr().cast(), s.len() - off) };
            if n > 0 {
                off += n as usize;
            } else {
                let err = last_errno();
                if err == libc::EAGAIN || err == libc::EINTR {
                    thread::sleep(Duration::from_millis(1));
                } else {
                    break;
                }
            }
        }
    }

    fn drain_test_queue() {
        target_queue().exec_sync(|| {});
    }

    #[test]
    fn test_live_mock_pipe_roundtrip() {
        let _guard = lock_tests();

        let mut to_guest = [-1 as c_int; 2];
        let mut from_guest = [-1 as c_int; 2];
        // SAFETY: Creating test pipes.
        unsafe {
            assert_eq!(libc::pipe(to_guest.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(from_guest.as_mut_ptr()), 0);
            assert_eq!(libc::fcntl(to_guest[0], libc::F_SETFL, libc::O_NONBLOCK), 0);
        }

        std::env::set_var("MN_PAD_SELFTEST", "1");
        assert_eq!(init(&[to_guest[1]], &[from_guest[0]]), 0);

        let rd_fd = to_guest[0];
        let wr_fd = from_guest[1];
        let guest = thread::spawn(move || -> bool {
            write_all(wr_fd, b"hello\ncaps hid\n");

            let Some(line) = read_line_timeout(rd_fd, 2000) else {
                return false;
            };
            if !line.starts_with("create 0003 045e 028e 0114 ") {
                return false;
            }

            let mut got_ev = false;
            for _ in 0..10 {
                let Some(l) = read_line_timeout(rd_fd, 1000) else {
                    break;
                };
                if l == "ev 1:304:1 3:0:16384" {
                    got_ev = true;
                    break;
                }
            }
            if !got_ev {
                return false;
            }

            write_all(wr_fd, b"rumble 49152 16384\n");
            thread::sleep(Duration::from_millis(30));
            write_all(wr_fd, b"rumble 0 0\n");

            let mut got_hid_create = false;
            let mut got_hid_input = false;
            for _ in 0..20 {
                let Some(l) = read_line_timeout(rd_fd, 1500) else {
                    break;
                };
                if l.starts_with("hid-create ") {
                    got_hid_create = true;
                } else if l == "hid-input 01054080" {
                    got_hid_input = true;
                    break;
                }
            }
            if !got_hid_create || !got_hid_input {
                return false;
            }

            write_all(
                wr_fd,
                b"hid-output output 01aabb\nhid-get 42 feature 1\nhid-set 43 feature 011234\n",
            );

            let mut got_get_reply = false;
            let mut got_set_reply = false;
            for _ in 0..20 {
                if got_get_reply && got_set_reply {
                    break;
                }
                let Some(l) = read_line_timeout(rd_fd, 1500) else {
                    break;
                };
                if l == "hid-get-reply 42 0 01cafe1234" {
                    got_get_reply = true;
                } else if l == "hid-set-reply 43 0" {
                    got_set_reply = true;
                }
            }
            got_get_reply && got_set_reply
        });

        let ok = guest.join().expect("guest_sim thread panicked");
        assert!(ok);

        set_paused(true);
        set_paused(false);
        shutdown();
        drain_test_queue();

        // SAFETY: Closing guest-side pipe ends owned by the test.
        unsafe {
            libc::close(to_guest[0]);
            libc::close(from_guest[1]);
        }
        std::env::remove_var("MN_PAD_SELFTEST");
    }

    #[test]
    fn test_multi_slot_and_validation() {
        let _guard = lock_tests();

        assert_eq!(init(&[], &[]), -1);
        assert_eq!(init(&[0], &[0, 1]), -1);
        assert_eq!(init(&[0; 5], &[0; 5]), -1);

        let mut to_g = [[-1 as c_int; 2]; MAX_SLOTS];
        let mut from_g = [[-1 as c_int; 2]; MAX_SLOTS];
        let mut wr_fds = [-1 as c_int; MAX_SLOTS];
        let mut rd_fds = [-1 as c_int; MAX_SLOTS];
        for i in 0..MAX_SLOTS {
            // SAFETY: Creating test pipes for all 4 slots.
            unsafe {
                assert_eq!(libc::pipe(to_g[i].as_mut_ptr()), 0);
                assert_eq!(libc::pipe(from_g[i].as_mut_ptr()), 0);
                assert_eq!(libc::fcntl(to_g[i][0], libc::F_SETFL, libc::O_NONBLOCK), 0);
            }
            wr_fds[i] = to_g[i][1];
            rd_fds[i] = from_g[i][0];
        }

        std::env::set_var("MN_PAD_SELFTEST", "1");
        assert_eq!(init(&wr_fds, &rd_fds), 0);
        for slot in &from_g {
            write_all(slot[1], b"hello\ncaps hid\nmalformed_ignored_line\n");
        }
        thread::sleep(Duration::from_millis(50));
        drain_test_queue();

        let line = read_line_timeout(to_g[0][0], 500).expect("missing create on slot 0");
        assert!(line.starts_with("create 0003 045e 028e 0114 "));
        // Slots 1..3 should ignore selftest and stay quiet when no physical controller is attached.
        shutdown();
        drain_test_queue();
        for i in 0..MAX_SLOTS {
            // SAFETY: Closing guest-side pipe ends owned by the test.
            unsafe {
                libc::close(to_g[i][0]);
                libc::close(from_g[i][1]);
            }
        }
        std::env::remove_var("MN_PAD_SELFTEST");

        // Partial failure in init must close all remaining fds cleanly without leaking.
        let mut p0_w = [-1 as c_int; 2];
        let mut p0_r = [-1 as c_int; 2];
        let mut p2_w = [-1 as c_int; 2];
        let mut p2_r = [-1 as c_int; 2];
        // SAFETY: Creating test pipes for partial-init failure check.
        unsafe {
            assert_eq!(libc::pipe(p0_w.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(p0_r.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(p2_w.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(p2_r.as_mut_ptr()), 0);
        }
        let fail_wr = [p0_w[1], -1, p2_w[1]];
        let fail_rd = [p0_r[0], -1, p2_r[0]];
        assert_eq!(init(&fail_wr, &fail_rd), -1);
        drain_test_queue();
        // SAFETY: Verifying closed fds return -1 with EBADF, then closing remaining test ends.
        unsafe {
            assert_eq!(libc::fcntl(p0_w[1], libc::F_GETFD), -1);
            assert_eq!(last_errno(), libc::EBADF);
            assert_eq!(libc::fcntl(p0_r[0], libc::F_GETFD), -1);
            assert_eq!(last_errno(), libc::EBADF);
            assert_eq!(libc::fcntl(p2_w[1], libc::F_GETFD), -1);
            assert_eq!(last_errno(), libc::EBADF);
            assert_eq!(libc::fcntl(p2_r[0], libc::F_GETFD), -1);
            assert_eq!(last_errno(), libc::EBADF);
            libc::close(p0_w[0]);
            libc::close(p0_r[1]);
            libc::close(p2_w[0]);
            libc::close(p2_r[1]);
        }

        // Overlong incoming line must discard its tail up to '\n' rather than parsing the tail.
        let mut ov_to_g = [-1 as c_int; 2];
        let mut ov_from_g = [-1 as c_int; 2];
        // SAFETY: Creating test pipes for overlong-line test.
        unsafe {
            assert_eq!(libc::pipe(ov_to_g.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(ov_from_g.as_mut_ptr()), 0);
            assert_eq!(libc::fcntl(ov_to_g[0], libc::F_SETFL, libc::O_NONBLOCK), 0);
        }
        std::env::set_var("MN_PAD_SELFTEST", "1");
        assert_eq!(init(&[ov_to_g[1]], &[ov_from_g[0]]), 0);
        write_all(ov_from_g[1], b"hello\n");
        let mut overlong = vec![b'X'; 20000];
        overlong.extend_from_slice(b" hid-get 88 feature 1\n");
        write_all(ov_from_g[1], &overlong);
        write_all(
            ov_from_g[1],
            b"hid-get 77 feature 1\nhid-get 78 invalid 999\n",
        );

        let mut saw_77 = false;
        let mut saw_88 = false;
        let mut saw_78_err = false;
        let deadline = Instant::now() + Duration::from_millis(1000);
        while Instant::now() < deadline && !(saw_77 && saw_78_err) {
            if let Some(l) = read_line_timeout(ov_to_g[0], 100) {
                if l == "hid-get-reply 77 0 01cafe1234" {
                    saw_77 = true;
                }
                if l.starts_with("hid-get-reply 88 ") {
                    saw_88 = true;
                }
                if l == "hid-get-reply 78 22" {
                    saw_78_err = true;
                }
            }
        }
        assert!(saw_77);
        assert!(!saw_88);
        assert!(saw_78_err);

        shutdown();
        drain_test_queue();
        // SAFETY: Closing remaining test pipe ends.
        unsafe {
            libc::close(ov_to_g[0]);
            libc::close(ov_from_g[1]);
        }
        std::env::remove_var("MN_PAD_SELFTEST");
    }

    #[test]
    fn selftest_hid_log_lines_match_contract() {
        assert_eq!(
            format_selftest_hid_output(hid::HidReportType::Output, &[0x01, 0xaa, 0x55]),
            "mn-pad-selftest: hid-output output 01aa55"
        );
        assert_eq!(
            format_selftest_hid_get(1, hid::HidReportType::Feature, 1),
            "mn-pad-selftest: hid-get 1 feature 1"
        );
        assert_eq!(
            format_selftest_hid_set(
                2,
                hid::HidReportType::Feature,
                &[0x01, 0x12, 0x34, 0x56, 0x78]
            ),
            "mn-pad-selftest: hid-set 2 feature 0112345678"
        );
    }
}
