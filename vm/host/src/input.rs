//! The guest's keyboard and mouse (spec §5.7): one virtio-input device, "MacNeutron VM input",
//! whose events come from the game window (metal-host's winemac.so through
//! `mn_window_set_input_sink`). Keys and buttons, relative motion and wheels, and an absolute
//! position (0..32767 on both axes, the window's whole client area). The guest's agent
//! (`vm/guest/mn-input.c`) turns them into XTEST input for Xvfb.

use std::ffi::{c_int, c_void, CStr, CString};
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

pub const MN_INPUT_ABS_MAX: u32 = 32767;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;

/// Number of queued input events; a full queue drops new ones (the guest isn't reading).
pub const QUEUE: usize = 4096;

pub const KRUN_INPUT_ERR_INVALID_PARAM: i32 = -4;
pub const KRUN_INPUT_CONFIG_FEATURE_QUERY: u64 = 1;
pub const KRUN_INPUT_EVENT_PROVIDER_FEATURE_QUEUE: u64 = 1;

const DEVICE_NAME: &[u8] = b"MacNeutron VM input";

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KrunInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KrunInputDeviceIds {
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KrunInputAbsInfo {
    pub min: u32,
    pub max: u32,
    pub fuzz: u32,
    pub flat: u32,
    pub res: u32,
}

pub type KrunInputCreateFn = unsafe extern "C" fn(
    instance: *mut *mut c_void,
    userdata: *const c_void,
    reserved: *const c_void,
) -> i32;
pub type KrunInputDestroyFn = unsafe extern "C" fn(instance: *mut c_void) -> i32;
pub type KrunInputGetReadyEfdFn = unsafe extern "C" fn(instance: *mut c_void) -> c_int;
pub type KrunInputNextEventFn =
    unsafe extern "C" fn(instance: *mut c_void, out_event: *mut KrunInputEvent) -> i32;

pub type KrunInputQueryDeviceNameFn =
    unsafe extern "C" fn(instance: *mut c_void, name_buf: *mut u8, name_buf_len: usize) -> i32;
pub type KrunInputQuerySerialNameFn =
    unsafe extern "C" fn(instance: *mut c_void, name_buf: *mut u8, name_buf_len: usize) -> i32;
pub type KrunInputQueryDeviceIdsFn =
    unsafe extern "C" fn(instance: *mut c_void, ids: *mut KrunInputDeviceIds) -> i32;
pub type KrunInputQueryEventCapabilitiesFn = unsafe extern "C" fn(
    instance: *mut c_void,
    event_type: u8,
    bitmap_buf: *mut u8,
    bitmap_buf_len: usize,
) -> i32;
pub type KrunInputQueryAbsInfoFn = unsafe extern "C" fn(
    instance: *mut c_void,
    abs_axis: u8,
    abs_info: *mut KrunInputAbsInfo,
) -> i32;
pub type KrunInputQueryPropertiesFn =
    unsafe extern "C" fn(instance: *mut c_void, bitmap_buf: *mut u8, bitmap_buf_len: usize) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputConfigVtable {
    pub destroy: Option<KrunInputDestroyFn>,
    pub query_device_name: Option<KrunInputQueryDeviceNameFn>,
    pub query_serial_name: Option<KrunInputQuerySerialNameFn>,
    pub query_device_ids: Option<KrunInputQueryDeviceIdsFn>,
    pub query_event_capabilities: Option<KrunInputQueryEventCapabilitiesFn>,
    pub query_abs_info: Option<KrunInputQueryAbsInfoFn>,
    pub query_properties: Option<KrunInputQueryPropertiesFn>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputConfig {
    pub features: u64,
    pub create_userdata: *mut c_void,
    pub create: Option<KrunInputCreateFn>,
    pub vtable: KrunInputConfigVtable,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputEventProviderVtable {
    pub destroy: Option<KrunInputDestroyFn>,
    pub get_ready_efd: Option<KrunInputGetReadyEfdFn>,
    pub next_event: Option<KrunInputNextEventFn>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputEventProvider {
    pub features: u64,
    pub create_userdata: *mut c_void,
    pub create: Option<KrunInputCreateFn>,
    pub vtable: KrunInputEventProviderVtable,
}

struct RingQueue {
    entries: [KrunInputEvent; QUEUE],
    head: u32,
    tail: u32,
}

impl RingQueue {
    const fn new() -> Self {
        Self {
            entries: [KrunInputEvent {
                ev_type: 0,
                code: 0,
                value: 0,
            }; QUEUE],
            head: 0,
            tail: 0,
        }
    }

    fn push(&mut self, event: KrunInputEvent) -> bool {
        let len = self.tail.wrapping_sub(self.head) as usize;
        if len >= QUEUE {
            return false;
        }
        let idx = (self.tail as usize) % QUEUE;
        self.entries[idx] = event;
        self.tail = self.tail.wrapping_add(1);
        true
    }

    fn pop(&mut self) -> Option<KrunInputEvent> {
        if self.tail == self.head {
            return None;
        }
        let idx = (self.head as usize) % QUEUE;
        let event = self.entries[idx];
        self.head = self.head.wrapping_add(1);
        Some(event)
    }
}

static QUEUE_STATE: Mutex<RingQueue> = Mutex::new(RingQueue::new());
static WAKE_INIT: Mutex<()> = Mutex::new(());
static WAKE_RD: AtomicI32 = AtomicI32::new(-1);
static WAKE_WR: AtomicI32 = AtomicI32::new(-1);

fn lock_queue() -> MutexGuard<'static, RingQueue> {
    match QUEUE_STATE.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn pop(out: *mut KrunInputEvent) -> bool {
    if out.is_null() {
        return false;
    }
    let event = lock_queue().pop();
    match event {
        Some(ev) => {
            // SAFETY: `out` was checked non-null and points to caller-owned `KrunInputEvent`.
            unsafe { *out = ev };
            true
        }
        None => false,
    }
}

fn last_errno() -> c_int {
    // SAFETY: `__error()` returns a valid thread-local errno pointer on macOS.
    unsafe { *libc::__error() }
}

fn set_nonblock(fd: c_int) {
    // SAFETY: `fd` is an open pipe descriptor owned by this module.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: `fd` is valid and `flags | O_NONBLOCK` preserves existing open mode flags.
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    }
}

fn ensure_wake_pipe() -> bool {
    if WAKE_RD.load(Ordering::Acquire) >= 0 {
        return true;
    }
    let _guard = match WAKE_INIT.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if WAKE_RD.load(Ordering::Acquire) >= 0 {
        return true;
    }
    let mut fds: [c_int; 2] = [-1, -1];
    // SAFETY: `fds` points to a 2-element `c_int` array writable by `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return false;
    }
    set_nonblock(fds[0]);
    set_nonblock(fds[1]);
    WAKE_WR.store(fds[1], Ordering::Release);
    WAKE_RD.store(fds[0], Ordering::Release);
    true
}

/// Posts an evdev event (`ev_type`, `code`, `value`) for the guest; `EV_SYN`/`SYN_REPORT` ends
/// each batch. Safe to call from any thread.
#[no_mangle]
pub extern "C" fn mn_input_post(ev_type: u16, code: u16, value: i32) {
    let room = {
        let mut q = lock_queue();
        q.push(KrunInputEvent {
            ev_type,
            code,
            value: value as u32,
        })
    };
    if room {
        let wr = WAKE_WR.load(Ordering::Acquire);
        if wr >= 0 {
            let byte: u8 = 0;
            // SAFETY: `wr` is a valid nonblocking pipe write end and `&byte` has 1 readable byte.
            let _ = unsafe { libc::write(wr, (&byte as *const u8).cast::<c_void>(), 1) };
        }
    }
}

/// libkrun's worker polls the wake fd and then takes events until there are none; it never reads
/// the fd. So the last call drains it, and looks once more: an event posted meanwhile has its own
/// byte still in the pipe, or is found.
extern "C" fn input_next(_instance: *mut c_void, out: *mut KrunInputEvent) -> i32 {
    if out.is_null() {
        return KRUN_INPUT_ERR_INVALID_PARAM;
    }
    if pop(out) {
        return 1;
    }
    let rd = WAKE_RD.load(Ordering::Acquire);
    if rd >= 0 {
        let mut buf = [0u8; 256];
        loop {
            // SAFETY: `rd` is a valid nonblocking pipe read end and `buf` is 256 writable bytes.
            let n = unsafe { libc::read(rd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n > 0 {
                continue;
            }
            if n < 0 && last_errno() == libc::EINTR {
                continue;
            }
            break;
        }
    }
    i32::from(pop(out))
}

extern "C" fn create(
    instance: *mut *mut c_void,
    _userdata: *const c_void,
    _reserved: *const c_void,
) -> i32 {
    if instance.is_null() {
        return KRUN_INPUT_ERR_INVALID_PARAM;
    }
    // SAFETY: `instance` was checked non-null and points to caller-owned `*mut c_void`.
    unsafe { *instance = ptr::null_mut() };
    0
}

extern "C" fn ready_fd(_instance: *mut c_void) -> c_int {
    WAKE_RD.load(Ordering::Acquire)
}

extern "C" fn name(_instance: *mut c_void, buf: *mut u8, len: usize) -> i32 {
    if buf.is_null() || len == 0 {
        return 0;
    }
    let k = DEVICE_NAME.len().min(len);
    // SAFETY: `buf` is non-null with at least `len >= k` writable bytes and does not overlap static `DEVICE_NAME`.
    unsafe { ptr::copy_nonoverlapping(DEVICE_NAME.as_ptr(), buf, k) };
    k as i32
}

extern "C" fn serial(_instance: *mut c_void, buf: *mut u8, len: usize) -> i32 {
    if buf.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: `buf` is non-null and `len >= 1`, so byte 0 is writable.
    unsafe { *buf = b'0' };
    1
}

extern "C" fn ids(_instance: *mut c_void, out: *mut KrunInputDeviceIds) -> i32 {
    if out.is_null() {
        return KRUN_INPUT_ERR_INVALID_PARAM;
    }
    // SAFETY: `out` was checked non-null and points to caller-owned `KrunInputDeviceIds`.
    unsafe {
        *out = KrunInputDeviceIds {
            bustype: 0x06, // BUS_VIRTUAL
            vendor: 0x4d4e,
            product: 1,
            version: 1,
        };
    }
    0
}

fn set_bit(bits: &mut [u8], bit: usize, used: &mut usize) {
    let byte = bit / 8;
    if byte >= bits.len() {
        return;
    }
    bits[byte] |= 1u8 << (bit % 8);
    if byte + 1 > *used {
        *used = byte + 1;
    }
}

extern "C" fn capabilities(_instance: *mut c_void, ev_type: u8, bits: *mut u8, len: usize) -> i32 {
    if bits.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: caller provides writable `bits` slice of `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(bits, len) };
    slice.fill(0);
    let mut used = 0usize;
    match u16::from(ev_type) {
        EV_KEY => {
            // KEY_ESC to KEY_MICMUTE's block
            for k in 1..0xf8 {
                set_bit(slice, k, &mut used);
            }
            // BTN_LEFT to BTN_EXTRA
            for b in 0x110..=0x114 {
                set_bit(slice, b, &mut used);
            }
        }
        EV_REL => {
            // REL_X, REL_Y
            for r in 0..=1 {
                set_bit(slice, r, &mut used);
            }
            // REL_HWHEEL, REL_WHEEL
            set_bit(slice, 6, &mut used);
            set_bit(slice, 8, &mut used);
        }
        EV_ABS => {
            // ABS_X, ABS_Y
            set_bit(slice, 0, &mut used);
            set_bit(slice, 1, &mut used);
        }
        _ => {}
    }
    used as i32
}

extern "C" fn abs_info(_instance: *mut c_void, axis: u8, out: *mut KrunInputAbsInfo) -> i32 {
    if axis > 1 || out.is_null() {
        return KRUN_INPUT_ERR_INVALID_PARAM;
    }
    // SAFETY: `out` was checked non-null and points to caller-owned `KrunInputAbsInfo`.
    unsafe {
        *out = KrunInputAbsInfo {
            min: 0,
            max: MN_INPUT_ABS_MAX,
            fuzz: 0,
            flat: 0,
            res: 0,
        };
    }
    0
}

extern "C" fn properties(_instance: *mut c_void, bits: *mut u8, len: usize) -> i32 {
    if !bits.is_null() && len > 0 {
        // SAFETY: caller provides writable `bits` buffer of `len` bytes.
        unsafe { ptr::write_bytes(bits, 0, len) };
    }
    0
}

/// `MN_INPUT_SELFTEST=1` (`vm/tests/input.sh`, `input-wine.sh`, `turn.sh`): a fixed sequence 20 s
/// after boot (or after `MN_INPUT_SELFTEST` seconds, when more than 1).
fn run_selftest(delay_secs: u64) {
    const FIRST: [(u16, u16, i32); 11] = [
        (EV_ABS, 0, 16384),
        (EV_ABS, 1, 16384),
        (EV_SYN, 0, 0),
        (EV_KEY, 30, 1),
        (EV_SYN, 0, 0),
        (EV_KEY, 30, 0),
        (EV_SYN, 0, 0),
        (EV_KEY, 0x110, 1),
        (EV_SYN, 0, 0),
        (EV_KEY, 0x110, 0),
        (EV_SYN, 0, 0),
    ];
    const THEN: [(u16, u16, i32); 8] = [
        (EV_REL, 0, 10),
        (EV_REL, 1, 5),
        (EV_SYN, 0, 0),
        (EV_REL, 8, 1),
        (EV_SYN, 0, 0),
        (EV_ABS, 0, 24575),
        (EV_ABS, 1, 16384),
        (EV_SYN, 0, 0),
    ];

    std::thread::sleep(Duration::from_secs(delay_secs));
    for &(ev_type, code, value) in &FIRST {
        mn_input_post(ev_type, code, value);
    }
    std::thread::sleep(Duration::from_secs(2));
    for &(ev_type, code, value) in &THEN {
        mn_input_post(ev_type, code, value);
    }
    std::thread::sleep(Duration::from_secs(2));
    for _ in 0..100 {
        mn_input_post(EV_REL, 0, 100);
        mn_input_post(EV_SYN, 0, 0);
        std::thread::sleep(Duration::from_micros(10_000));
    }
}

/// Watches `<share>/traces/capture` every 50 ms and reports pointer-capture changes to the game
/// window and stderr.
fn watch_capture(capture_file: CString) {
    type SetWantedCaptureFn = unsafe extern "C" fn(c_int);

    // SAFETY: `dlsym` with `RTLD_DEFAULT` and a static NUL-terminated symbol name is safe.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mn_window_set_wanted_capture".as_ptr()) };
    let set_capture: Option<SetWantedCaptureFn> = if sym.is_null() {
        None
    } else {
        // SAFETY: `mn_window_set_wanted_capture` has C signature `void (*)(int)`.
        Some(unsafe { std::mem::transmute::<*mut c_void, SetWantedCaptureFn>(sym) })
    };

    let mut was = false;
    loop {
        // SAFETY: `capture_file` is a valid NUL-terminated C path string.
        let on = unsafe { libc::access(capture_file.as_ptr(), libc::F_OK) } == 0;
        if on != was {
            was = on;
            eprintln!(
                "macneutron-vm: the game {} the mouse",
                if on { "took" } else { "let go of" }
            );
            if let Some(set) = set_capture {
                // SAFETY: `set` is a valid function pointer resolved from the loaded window library.
                unsafe { set(c_int::from(on)) };
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Initializes the input backend (self-pipe, window sink hook, optional selftest, and capture
/// watcher) and returns the config and event-provider descriptors for `krun_input_device_new`.
pub fn init_backend(share: &CStr) -> Option<(KrunInputConfig, KrunInputEventProvider)> {
    type InputSinkFn = extern "C" fn(u16, u16, i32);
    type SetInputSinkFn = unsafe extern "C" fn(InputSinkFn);

    if !ensure_wake_pipe() {
        return None;
    }

    // SAFETY: `dlsym` with `RTLD_DEFAULT` and a static NUL-terminated symbol name is safe.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mn_window_set_input_sink".as_ptr()) };
    if !sym.is_null() {
        // SAFETY: `mn_window_set_input_sink` has C signature `void (*)(void (*)(uint16_t, uint16_t, int32_t))`.
        let set_sink: SetInputSinkFn =
            unsafe { std::mem::transmute::<*mut c_void, SetInputSinkFn>(sym) };
        // SAFETY: `set_sink` is a valid function pointer resolved from the loaded window library.
        unsafe { set_sink(mn_input_post) };
    } else {
        eprintln!("macneutron-vm: no game window code (metal-host's winemac.so): no input");
    }

    if let Some(val) = std::env::var_os("MN_INPUT_SELFTEST") {
        let delay = val.to_string_lossy().trim().parse::<i32>().unwrap_or(0);
        let secs = if delay > 1 { delay as u64 } else { 20 };
        std::thread::spawn(move || run_selftest(secs));
    }

    let mut capture_bytes = share.to_bytes().to_vec();
    capture_bytes.extend_from_slice(b"/traces/capture");
    if let Ok(capture_cstr) = CString::new(capture_bytes) {
        // SAFETY: `capture_cstr` is a valid NUL-terminated C path string.
        unsafe { libc::unlink(capture_cstr.as_ptr()) };
        std::thread::spawn(move || watch_capture(capture_cstr));
    }

    let config = KrunInputConfig {
        features: KRUN_INPUT_CONFIG_FEATURE_QUERY,
        create_userdata: ptr::null_mut(),
        create: Some(create),
        vtable: KrunInputConfigVtable {
            destroy: None,
            query_device_name: Some(name),
            query_serial_name: Some(serial),
            query_device_ids: Some(ids),
            query_event_capabilities: Some(capabilities),
            query_abs_info: Some(abs_info),
            query_properties: Some(properties),
        },
    };
    let events = KrunInputEventProvider {
        features: KRUN_INPUT_EVENT_PROVIDER_FEATURE_QUEUE,
        create_userdata: ptr::null_mut(),
        create: Some(create),
        vtable: KrunInputEventProviderVtable {
            destroy: None,
            get_ready_efd: Some(ready_fd),
            next_event: Some(input_next),
        },
    };

    Some((config, events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn reset_global_queue_and_drain_pipe() {
        {
            let mut q = lock_queue();
            q.head = 0;
            q.tail = 0;
        }
        let mut dummy = KrunInputEvent::default();
        while input_next(ptr::null_mut(), &mut dummy) == 1 {}
    }

    #[test]
    fn struct_layouts_match_c_abi() {
        assert_eq!(size_of::<KrunInputEvent>(), 8);
        assert_eq!(align_of::<KrunInputEvent>(), 4);
        assert_eq!(size_of::<KrunInputDeviceIds>(), 8);
        assert_eq!(align_of::<KrunInputDeviceIds>(), 2);
        assert_eq!(size_of::<KrunInputAbsInfo>(), 20);
        assert_eq!(align_of::<KrunInputAbsInfo>(), 4);
        assert_eq!(size_of::<KrunInputConfigVtable>(), 7 * size_of::<usize>());
        assert_eq!(size_of::<KrunInputConfig>(), 80);
        assert_eq!(
            size_of::<KrunInputEventProviderVtable>(),
            3 * size_of::<usize>()
        );
        assert_eq!(size_of::<KrunInputEventProvider>(), 48);
    }

    #[test]
    fn ring_push_pop_preserves_order_and_wraparound() {
        let mut ring = RingQueue::new();
        assert_eq!(ring.pop(), None);

        for i in 0..10u16 {
            assert!(ring.push(KrunInputEvent {
                ev_type: EV_KEY,
                code: i,
                value: u32::from(i),
            }));
        }
        for i in 0..10u16 {
            assert_eq!(
                ring.pop(),
                Some(KrunInputEvent {
                    ev_type: EV_KEY,
                    code: i,
                    value: u32::from(i),
                })
            );
        }
        assert_eq!(ring.pop(), None);

        // Verify wrapping u32 index behavior near u32::MAX.
        ring.head = u32::MAX - 2;
        ring.tail = u32::MAX - 2;
        for i in 0..5u16 {
            assert!(ring.push(KrunInputEvent {
                ev_type: EV_REL,
                code: i,
                value: 100 + u32::from(i),
            }));
        }
        for i in 0..5u16 {
            assert_eq!(
                ring.pop(),
                Some(KrunInputEvent {
                    ev_type: EV_REL,
                    code: i,
                    value: 100 + u32::from(i),
                })
            );
        }
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn ring_overflow_drops_newest_events_cleanly() {
        let mut ring = RingQueue::new();
        for i in 0..QUEUE {
            assert!(ring.push(KrunInputEvent {
                ev_type: EV_ABS,
                code: (i & 1) as u16,
                value: i as u32,
            }));
        }
        // Capacity is 4096; any additional push must fail without overwriting older events.
        for extra in 0..16u32 {
            assert!(!ring.push(KrunInputEvent {
                ev_type: EV_KEY,
                code: 99,
                value: 9999 + extra,
            }));
        }
        for i in 0..QUEUE {
            assert_eq!(
                ring.pop(),
                Some(KrunInputEvent {
                    ev_type: EV_ABS,
                    code: (i & 1) as u16,
                    value: i as u32,
                })
            );
        }
        assert_eq!(ring.pop(), None);
        // Once drained, ring accepts new events again.
        assert!(ring.push(KrunInputEvent {
            ev_type: EV_SYN,
            code: 0,
            value: 0,
        }));
        assert_eq!(
            ring.pop(),
            Some(KrunInputEvent {
                ev_type: EV_SYN,
                code: 0,
                value: 0,
            })
        );
    }

    #[test]
    fn wake_pipe_readiness_and_drain_on_empty_in_input_next() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap();
        assert!(ensure_wake_pipe());
        reset_global_queue_and_drain_pipe();

        let fd = ready_fd(ptr::null_mut());
        assert!(fd >= 0);

        // Pipe must be empty after reset (read returns -1 with EAGAIN).
        let mut probe = [0u8; 8];
        // SAFETY: `fd` is a valid nonblocking pipe read fd and `probe` is writable.
        let r = unsafe { libc::read(fd, probe.as_mut_ptr().cast::<c_void>(), probe.len()) };
        assert_eq!(r, -1);
        assert_eq!(last_errno(), libc::EAGAIN);

        // Post two events: wake pipe receives 2 bytes and becomes readable.
        mn_input_post(EV_REL, 0, -42);
        mn_input_post(EV_SYN, 0, 0);

        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to 1 valid pollfd entry.
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 100) }, 1);
        assert_ne!(pfd.revents & libc::POLLIN, 0);

        // First two calls pop the two events without draining the pipe yet.
        let mut ev = KrunInputEvent::default();
        assert_eq!(input_next(ptr::null_mut(), &mut ev), 1);
        assert_eq!(
            ev,
            KrunInputEvent {
                ev_type: EV_REL,
                code: 0,
                value: (-42i32) as u32,
            }
        );
        assert_eq!(input_next(ptr::null_mut(), &mut ev), 1);
        assert_eq!(
            ev,
            KrunInputEvent {
                ev_type: EV_SYN,
                code: 0,
                value: 0,
            }
        );

        // Pipe still holds wake bytes until the empty call drains it.
        pfd.revents = 0;
        // SAFETY: `pfd` points to 1 valid pollfd entry.
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 0) }, 1);

        // Third call finds queue empty, drains wake[0] until EAGAIN, re-checks pop -> returns 0.
        assert_eq!(input_next(ptr::null_mut(), &mut ev), 0);

        // Pipe is now drained and no longer readable.
        pfd.revents = 0;
        // SAFETY: `pfd` points to 1 valid pollfd entry.
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 0) }, 0);

        // If a wake byte was already in the pipe while an event is still queued, draining must
        // happen on empty and re-check pop if an event arrived right before the second pop.
        let wr = WAKE_WR.load(Ordering::Acquire);
        assert!(wr >= 0);
        let b = 0u8;
        // SAFETY: `wr` is a valid nonblocking pipe write fd.
        assert_eq!(
            unsafe { libc::write(wr, (&b as *const u8).cast::<c_void>(), 1) },
            1
        );
        assert_eq!(input_next(ptr::null_mut(), &mut ev), 0);
        // SAFETY: `fd` is a valid nonblocking pipe read fd.
        let after = unsafe { libc::read(fd, probe.as_mut_ptr().cast::<c_void>(), probe.len()) };
        assert_eq!(after, -1);
        assert_eq!(last_errno(), libc::EAGAIN);
    }

    #[test]
    fn capabilities_bitmasks_match_ev_key_rel_abs() {
        let mut bits = [0xAAu8; 64];

        let used_key = capabilities(ptr::null_mut(), EV_KEY as u8, bits.as_mut_ptr(), bits.len());
        // Highest bit set is 0x114 (276) -> byte 34, bit 4 -> used = 35.
        assert_eq!(used_key, 35);
        let has_bit = |buf: &[u8], bit: usize| (buf[bit / 8] & (1u8 << (bit % 8))) != 0;
        assert!(!has_bit(&bits, 0));
        for k in 1..0xf8 {
            assert!(has_bit(&bits, k), "missing KEY bit {k:#x}");
        }
        for k in 0xf8..0x110 {
            assert!(!has_bit(&bits, k), "unexpected bit {k:#x}");
        }
        for b in 0x110..=0x114 {
            assert!(has_bit(&bits, b), "missing BTN bit {b:#x}");
        }
        assert!(!has_bit(&bits, 0x115));

        let used_rel = capabilities(ptr::null_mut(), EV_REL as u8, bits.as_mut_ptr(), bits.len());
        // Highest bit is REL_WHEEL (8) -> byte 1, bit 0 -> used = 2.
        assert_eq!(used_rel, 2);
        assert!(has_bit(&bits, 0));
        assert!(has_bit(&bits, 1));
        assert!(!has_bit(&bits, 2));
        assert!(has_bit(&bits, 6));
        assert!(!has_bit(&bits, 7));
        assert!(has_bit(&bits, 8));
        assert!(!has_bit(&bits, 9));

        let used_abs = capabilities(ptr::null_mut(), EV_ABS as u8, bits.as_mut_ptr(), bits.len());
        assert_eq!(used_abs, 1);
        assert!(has_bit(&bits, 0));
        assert!(has_bit(&bits, 1));
        assert!(!has_bit(&bits, 2));

        let used_syn = capabilities(ptr::null_mut(), EV_SYN as u8, bits.as_mut_ptr(), bits.len());
        assert_eq!(used_syn, 0);
        assert!(bits.iter().all(|&b| b == 0));

        // Short buffer truncates cleanly without out-of-bounds writes.
        let mut tiny = [0xFFu8; 2];
        let used_tiny = capabilities(ptr::null_mut(), EV_KEY as u8, tiny.as_mut_ptr(), tiny.len());
        assert_eq!(used_tiny, 2);
        assert_eq!(tiny, [0xFE, 0xFF]);
    }

    #[test]
    fn abs_info_bounds_and_properties() {
        let mut info = KrunInputAbsInfo {
            min: 99,
            max: 99,
            fuzz: 99,
            flat: 99,
            res: 99,
        };
        assert_eq!(abs_info(ptr::null_mut(), 0, &mut info), 0);
        assert_eq!(
            info,
            KrunInputAbsInfo {
                min: 0,
                max: MN_INPUT_ABS_MAX,
                fuzz: 0,
                flat: 0,
                res: 0,
            }
        );
        assert_eq!(abs_info(ptr::null_mut(), 1, &mut info), 0);
        assert_eq!(info.max, 32767);
        assert_eq!(
            abs_info(ptr::null_mut(), 2, &mut info),
            KRUN_INPUT_ERR_INVALID_PARAM
        );

        let mut props = [0xFFu8; 8];
        assert_eq!(
            properties(ptr::null_mut(), props.as_mut_ptr(), props.len()),
            0
        );
        assert!(props.iter().all(|&b| b == 0));
    }

    #[test]
    fn name_serial_ids_and_create_callbacks() {
        let mut buf = [0u8; 64];
        let n = name(ptr::null_mut(), buf.as_mut_ptr(), buf.len());
        assert_eq!(n, 19);
        assert_eq!(&buf[..n as usize], b"MacNeutron VM input");

        // Truncated buffer copies prefix without NUL requirement.
        let mut short = [0u8; 4];
        assert_eq!(name(ptr::null_mut(), short.as_mut_ptr(), short.len()), 4);
        assert_eq!(&short, b"MacN");

        let mut ser = [0u8; 4];
        assert_eq!(serial(ptr::null_mut(), ser.as_mut_ptr(), ser.len()), 1);
        assert_eq!(ser[0], b'0');
        assert_eq!(serial(ptr::null_mut(), ser.as_mut_ptr(), 0), 0);

        let mut dev_ids = KrunInputDeviceIds::default();
        assert_eq!(ids(ptr::null_mut(), &mut dev_ids), 0);
        assert_eq!(
            dev_ids,
            KrunInputDeviceIds {
                bustype: 0x06,
                vendor: 0x4d4e,
                product: 1,
                version: 1,
            }
        );

        let mut inst = std::ptr::dangling_mut::<c_void>();
        assert_eq!(create(&mut inst, ptr::null(), ptr::null()), 0);
        assert!(inst.is_null());
    }

    #[test]
    fn init_backend_returns_valid_descriptors() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("mn-input-test-{}", std::process::id()));
        let traces = dir.join("traces");
        std::fs::create_dir_all(&traces).unwrap();
        let capture = traces.join("capture");
        std::fs::write(&capture, b"1").unwrap();
        assert!(capture.exists());

        let share_cstr = CString::new(dir.to_string_lossy().as_bytes()).unwrap();
        let (cfg, ev) = init_backend(&share_cstr).expect("init_backend failed");
        assert!(
            !capture.exists(),
            "init_backend must unlink stale capture file"
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(cfg.features, KRUN_INPUT_CONFIG_FEATURE_QUERY);
        assert!(cfg.create.is_some());
        assert!(cfg.vtable.destroy.is_none());
        assert!(cfg.vtable.query_device_name.is_some());
        assert!(cfg.vtable.query_serial_name.is_some());
        assert!(cfg.vtable.query_device_ids.is_some());
        assert!(cfg.vtable.query_event_capabilities.is_some());
        assert!(cfg.vtable.query_abs_info.is_some());
        assert!(cfg.vtable.query_properties.is_some());

        assert_eq!(ev.features, KRUN_INPUT_EVENT_PROVIDER_FEATURE_QUEUE);
        assert!(ev.create.is_some());
        assert!(ev.vtable.destroy.is_none());
        assert!(ev.vtable.get_ready_efd.is_some());
        assert!(ev.vtable.next_event.is_some());

        reset_global_queue_and_drain_pipe();
    }
}
