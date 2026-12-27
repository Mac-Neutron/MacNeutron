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

pub const MN_INPUT_ABS_MAX: i32 = 32767;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;

/// Number of queued input events; a full queue drops new ones (the guest isn't reading).
pub const QUEUE: usize = 4096;

pub const KRUN_ERROR_INPUT_BACKEND_UNSPECIFIED_ERROR: u64 = (16777245u64 << 32) | 1;
pub const KRUN_ERROR_INPUT_BACKEND_METHOD_NOT_SUPPORTED: u64 = (16777245u64 << 32) | 2;
pub const KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM: u64 = (16777245u64 << 32) | 3;
pub const KRUN_INPUT_BACKEND_TYPE_TAG: u32 = 16777246;
pub const KRUN_INPUT_EVENT_SOURCE_TYPE_TAG: u32 = 16777247;

const DEVICE_NAME: &[u8] = b"MacNeutron VM input";

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KrunBytesMut {
    pub data: *mut u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KrunInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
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
    pub min: i32,
    pub max: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub res: i32,
}

/// Host-provided libkrun entry points, so `input.rs` (also compiled as a lib for unit tests,
/// where `libkrun.1.dylib` is not linked) never calls them directly. `main.rs` supplies the
/// real ones; tests supply mocks. The pointer to this struct is passed as `user_data` to
/// `vtable_handle_new`, so callbacks recover it from `self_data`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputHostFns {
    pub vtable_handle_new: unsafe extern "C" fn(u32, *const c_void, *const c_void) -> *mut c_void,
    pub event_rx_from_fd: unsafe extern "C" fn(c_int, usize, u64) -> *mut c_void,
}

fn host_fns(self_data: *mut c_void) -> Option<&'static KrunInputHostFns> {
    if self_data.is_null() {
        return None;
    }
    // SAFETY: `self_data` was supplied by `init_backend` as a `&'static KrunInputHostFns`.
    Some(unsafe { &*(self_data as *const KrunInputHostFns) })
}

fn clear_err_out(err_out: *mut *mut c_void) {
    if !err_out.is_null() {
        // SAFETY: caller provides a valid `*mut *mut c_void` slot.
        unsafe { *err_out = ptr::null_mut() };
    }
}

unsafe extern "C" fn noop_drop(_self_data: *mut c_void) {}

unsafe extern "C" fn device_name(
    _self_data: *mut c_void,
    name_buf: KrunBytesMut,
    result: *mut u8,
    err_out: *mut *mut c_void,
) -> u64 {
    if result.is_null() {
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    let k = if name_buf.data.is_null() {
        0
    } else {
        DEVICE_NAME.len().min(name_buf.len).min(u8::MAX as usize)
    };
    if k > 0 {
        // SAFETY: `name_buf.data` is non-null with at least `k` writable bytes.
        unsafe { ptr::copy_nonoverlapping(DEVICE_NAME.as_ptr(), name_buf.data, k) };
    }
    // SAFETY: `result` was checked non-null.
    unsafe { *result = k as u8 };
    clear_err_out(err_out);
    0
}

unsafe extern "C" fn serial_number(
    _self_data: *mut c_void,
    name_buf: KrunBytesMut,
    result: *mut u8,
    err_out: *mut *mut c_void,
) -> u64 {
    if result.is_null() {
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    if name_buf.len > 0 && !name_buf.data.is_null() {
        // SAFETY: `name_buf.data` is non-null with at least one writable byte.
        unsafe { *name_buf.data = b'0' };
        // SAFETY: `result` was checked non-null.
        unsafe { *result = 1 };
    } else {
        // SAFETY: `result` was checked non-null.
        unsafe { *result = 0 };
    }
    clear_err_out(err_out);
    0
}

unsafe extern "C" fn device_ids(
    _self_data: *mut c_void,
    ids: *mut KrunInputDeviceIds,
    err_out: *mut *mut c_void,
) -> u64 {
    if ids.is_null() {
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    // SAFETY: `ids` was checked non-null and points to caller-owned `KrunInputDeviceIds`.
    unsafe {
        *ids = KrunInputDeviceIds {
            bustype: 0x06, // BUS_VIRTUAL
            vendor: 0x4d4e,
            product: 1,
            version: 1,
        };
    }
    clear_err_out(err_out);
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

unsafe extern "C" fn event_capabilities(
    _self_data: *mut c_void,
    event_type: u8,
    bitmap_buf: KrunBytesMut,
    result: *mut u8,
    err_out: *mut *mut c_void,
) -> u64 {
    if result.is_null() {
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    if bitmap_buf.data.is_null() || bitmap_buf.len == 0 {
        // SAFETY: `result` was checked non-null.
        unsafe { *result = 0 };
        clear_err_out(err_out);
        return 0;
    }
    // SAFETY: caller provides writable `bitmap_buf` slice of `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(bitmap_buf.data, bitmap_buf.len) };
    slice.fill(0);
    let mut used = 0usize;
    match u16::from(event_type) {
        EV_KEY => {
            for k in 1..0xf8 {
                set_bit(slice, k, &mut used);
            }
            for b in 0x110..=0x114 {
                set_bit(slice, b, &mut used);
            }
        }
        EV_REL => {
            for r in 0..=1 {
                set_bit(slice, r, &mut used);
            }
            set_bit(slice, 6, &mut used);
            set_bit(slice, 8, &mut used);
        }
        EV_ABS => {
            set_bit(slice, 0, &mut used);
            set_bit(slice, 1, &mut used);
        }
        _ => {}
    }
    // SAFETY: `result` was checked non-null.
    unsafe { *result = used.min(u8::MAX as usize) as u8 };
    clear_err_out(err_out);
    0
}

unsafe extern "C" fn abs_info(
    _self_data: *mut c_void,
    abs_axis: u8,
    abs_info: *mut KrunInputAbsInfo,
    _err_out: *mut *mut c_void,
) -> u64 {
    if abs_axis > 1 || abs_info.is_null() {
        // Payload-free error: leave `*err_out` null per libkrun.h.
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    // SAFETY: `abs_info` was checked non-null and points to caller-owned `KrunInputAbsInfo`.
    unsafe {
        *abs_info = KrunInputAbsInfo {
            min: 0,
            max: MN_INPUT_ABS_MAX,
            fuzz: 0,
            flat: 0,
            res: 0,
        };
    }
    0
}

unsafe extern "C" fn properties(
    _self_data: *mut c_void,
    properties: KrunBytesMut,
    result: *mut u8,
    err_out: *mut *mut c_void,
) -> u64 {
    if result.is_null() {
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    if properties.len > 0 && !properties.data.is_null() {
        // SAFETY: caller provides writable `properties` buffer of `len` bytes.
        unsafe { ptr::write_bytes(properties.data, 0, properties.len) };
    }
    // SAFETY: `result` was checked non-null.
    unsafe { *result = 0 };
    clear_err_out(err_out);
    0
}

unsafe extern "C" fn create_event_source(
    self_data: *mut c_void,
    _err_out: *mut *mut c_void,
) -> *mut c_void {
    let Some(fns) = host_fns(self_data) else {
        return ptr::null_mut();
    };
    // SAFETY: `fns.vtable_handle_new` has the declared C signature; the event-source vtable
    // and `self_data` remain valid for the returned handle's lifetime.
    unsafe {
        (fns.vtable_handle_new)(
            KRUN_INPUT_EVENT_SOURCE_TYPE_TAG,
            (&EVENT_SOURCE_VTABLE as *const KrunInputEventSourceVtable).cast(),
            self_data,
        )
    }
}

unsafe extern "C" fn notification_event(
    self_data: *mut c_void,
    _err_out: *mut *mut c_void,
) -> *mut c_void {
    let Some(fns) = host_fns(self_data) else {
        return ptr::null_mut();
    };
    let rd = WAKE_RD.load(Ordering::Acquire);
    if rd < 0 {
        return ptr::null_mut();
    }
    // `read_size` must be 0: libkrun's InputWorker rejects nonzero values and drains the
    // wake pipe on empty via `next_event` instead.
    // SAFETY: `fns.event_rx_from_fd` has the declared C signature.
    unsafe { (fns.event_rx_from_fd)(rd, 0, 0) }
}

struct RingQueue {
    entries: [KrunInputEvent; QUEUE],
    head: u32,
    tail: u32,
}

impl RingQueue {
    const fn new() -> Self {
        Self {
            entries: [KrunInputEvent { ev_type: 0, code: 0, value: 0 }; QUEUE],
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
        q.push(KrunInputEvent { ev_type, code, value })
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

/// Pops one event, draining the wake pipe on empty and looking once more: an event posted
/// meanwhile has its own byte still in the pipe, or is found.
fn pop_or_drain(out: *mut KrunInputEvent) -> bool {
    if pop(out) {
        return true;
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
    pop(out)
}

unsafe extern "C" fn next_event(
    _self_data: *mut c_void,
    result_is_some: *mut bool,
    result: *mut KrunInputEvent,
    _err_out: *mut *mut c_void,
) -> u64 {
    if result_is_some.is_null() || result.is_null() {
        return KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM;
    }
    let got = pop_or_drain(result);
    // SAFETY: `result_is_some` was checked non-null.
    unsafe { *result_is_some = got };
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputBackendVtable {
    pub _num_slots: u16,
    pub _reserved1: u16,
    pub _reserved2: u32,
    pub drop: unsafe extern "C" fn(*mut c_void),
    pub device_name: unsafe extern "C" fn(
        *mut c_void,
        KrunBytesMut,
        *mut u8,
        *mut *mut c_void,
    ) -> u64,
    pub serial_number: unsafe extern "C" fn(
        *mut c_void,
        KrunBytesMut,
        *mut u8,
        *mut *mut c_void,
    ) -> u64,
    pub device_ids: unsafe extern "C" fn(*mut c_void, *mut KrunInputDeviceIds, *mut *mut c_void) -> u64,
    pub event_capabilities: unsafe extern "C" fn(
        *mut c_void,
        u8,
        KrunBytesMut,
        *mut u8,
        *mut *mut c_void,
    ) -> u64,
    pub abs_info: unsafe extern "C" fn(
        *mut c_void,
        u8,
        *mut KrunInputAbsInfo,
        *mut *mut c_void,
    ) -> u64,
    pub properties: unsafe extern "C" fn(
        *mut c_void,
        KrunBytesMut,
        *mut u8,
        *mut *mut c_void,
    ) -> u64,
    pub create_event_source: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void,
}

pub static BACKEND_VTABLE: KrunInputBackendVtable = KrunInputBackendVtable {
    _num_slots: 7,
    _reserved1: 0,
    _reserved2: 0,
    drop: noop_drop,
    device_name,
    serial_number,
    device_ids,
    event_capabilities,
    abs_info,
    properties,
    create_event_source,
};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KrunInputEventSourceVtable {
    pub _num_slots: u16,
    pub _reserved1: u16,
    pub _reserved2: u32,
    pub drop: unsafe extern "C" fn(*mut c_void),
    pub notification_event: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void,
    pub next_event: unsafe extern "C" fn(
        *mut c_void,
        *mut bool,
        *mut KrunInputEvent,
        *mut *mut c_void,
    ) -> u64,
}

pub static EVENT_SOURCE_VTABLE: KrunInputEventSourceVtable = KrunInputEventSourceVtable {
    _num_slots: 2,
    _reserved1: 0,
    _reserved2: 0,
    drop: noop_drop,
    notification_event,
    next_event,
};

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
/// watcher) and returns an owned `KrunInputBackend` handle for `krun_input_device_new`.
pub fn init_backend(
    share: &CStr,
    host_fns: &'static KrunInputHostFns,
) -> Option<*mut c_void> {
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

    // SAFETY: `host_fns` is `'static` and the backend vtable is a static; both outlive the handle.
    let handle = unsafe {
        (host_fns.vtable_handle_new)(
            KRUN_INPUT_BACKEND_TYPE_TAG,
            (&BACKEND_VTABLE as *const KrunInputBackendVtable).cast(),
            (host_fns as *const KrunInputHostFns).cast(),
        )
    };
    if handle.is_null() {
        None
    } else {
        Some(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};
    use std::sync::atomic::{AtomicI32 as TestAtomicI32, AtomicU32, AtomicUsize};

    static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    // Mock host fns recording calls.
    static MOCK_LAST_TAG: AtomicU32 = AtomicU32::new(0);
    static MOCK_LAST_VTABLE: AtomicUsize = AtomicUsize::new(0);
    static MOCK_LAST_USER_DATA: AtomicUsize = AtomicUsize::new(0);
    static MOCK_LAST_FD: TestAtomicI32 = TestAtomicI32::new(-999);
    static MOCK_LAST_READ_SIZE: AtomicUsize = AtomicUsize::new(999);
    static MOCK_LAST_FLAGS: AtomicUsize = AtomicUsize::new(999);

    unsafe extern "C" fn mock_vtable_handle_new(
        tag: u32,
        vtable: *const c_void,
        user_data: *const c_void,
    ) -> *mut c_void {
        MOCK_LAST_TAG.store(tag, Ordering::SeqCst);
        MOCK_LAST_VTABLE.store(vtable as usize, Ordering::SeqCst);
        MOCK_LAST_USER_DATA.store(user_data as usize, Ordering::SeqCst);
        0x1234_5678usize as *mut c_void
    }
    unsafe extern "C" fn mock_event_rx_from_fd(fd: c_int, read_size: usize, flags: u64) -> *mut c_void {
        MOCK_LAST_FD.store(fd, Ordering::SeqCst);
        MOCK_LAST_READ_SIZE.store(read_size, Ordering::SeqCst);
        MOCK_LAST_FLAGS.store(flags as usize, Ordering::SeqCst);
        0x8765_4321usize as *mut c_void
    }
    static MOCK_HOST_FNS: KrunInputHostFns = KrunInputHostFns {
        vtable_handle_new: mock_vtable_handle_new,
        event_rx_from_fd: mock_event_rx_from_fd,
    };

    fn reset_global_queue_and_drain_pipe() {
        {
            let mut q = lock_queue();
            q.head = 0;
            q.tail = 0;
        }
        let mut dummy = KrunInputEvent::default();
        let mut some = true;
        while some {
            some = false;
            // SAFETY: test-local dummy pointers.
            unsafe { next_event(ptr::null_mut(), &mut some, &mut dummy, ptr::null_mut()) };
        }
    }

    fn bytes_mut(buf: &mut [u8]) -> KrunBytesMut {
        KrunBytesMut { data: buf.as_mut_ptr(), len: buf.len() }
    }

    #[test]
    fn struct_layouts_match_c_abi() {
        assert_eq!(size_of::<KrunInputEvent>(), 8);
        assert_eq!(align_of::<KrunInputEvent>(), 4);
        assert_eq!(size_of::<KrunInputDeviceIds>(), 8);
        assert_eq!(align_of::<KrunInputDeviceIds>(), 2);
        assert_eq!(size_of::<KrunInputAbsInfo>(), 20);
        assert_eq!(align_of::<KrunInputAbsInfo>(), 4);
        assert_eq!(size_of::<KrunBytesMut>(), 2 * size_of::<usize>());
        assert_eq!(
            size_of::<KrunInputBackendVtable>(),
            8 + 8 * size_of::<usize>()
        );
        assert_eq!(BACKEND_VTABLE._num_slots, 7);
        assert_eq!(BACKEND_VTABLE._reserved1, 0);
        assert_eq!(BACKEND_VTABLE._reserved2, 0);
        assert_eq!(
            size_of::<KrunInputEventSourceVtable>(),
            8 + 3 * size_of::<usize>()
        );
        assert_eq!(EVENT_SOURCE_VTABLE._num_slots, 2);
        assert_eq!(EVENT_SOURCE_VTABLE._reserved1, 0);
        assert_eq!(EVENT_SOURCE_VTABLE._reserved2, 0);
        assert_eq!(KRUN_INPUT_BACKEND_TYPE_TAG, 16777246);
        assert_eq!(KRUN_INPUT_EVENT_SOURCE_TYPE_TAG, 16777247);
        assert_eq!(KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM, (16777245u64 << 32) | 3);
    }

    #[test]
    fn ring_push_pop_preserves_order_and_wraparound() {
        let mut ring = RingQueue::new();
        assert_eq!(ring.pop(), None);
        for i in 0..10u16 {
            assert!(ring.push(KrunInputEvent { ev_type: EV_KEY, code: i, value: i32::from(i) }));
        }
        for i in 0..10u16 {
            assert_eq!(ring.pop(), Some(KrunInputEvent { ev_type: EV_KEY, code: i, value: i32::from(i) }));
        }
        assert_eq!(ring.pop(), None);
        ring.head = u32::MAX - 2;
        ring.tail = u32::MAX - 2;
        for i in 0..5u16 {
            assert!(ring.push(KrunInputEvent { ev_type: EV_REL, code: i, value: 100 + i32::from(i) }));
        }
        for i in 0..5u16 {
            assert_eq!(ring.pop(), Some(KrunInputEvent { ev_type: EV_REL, code: i, value: 100 + i32::from(i) }));
        }
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn ring_overflow_drops_newest_events_cleanly() {
        let mut ring = RingQueue::new();
        for i in 0..QUEUE {
            assert!(ring.push(KrunInputEvent { ev_type: EV_ABS, code: (i & 1) as u16, value: i as i32 }));
        }
        for extra in 0..16u32 {
            assert!(!ring.push(KrunInputEvent { ev_type: EV_KEY, code: 99, value: 9999 + extra as i32 }));
        }
        for i in 0..QUEUE {
            assert_eq!(ring.pop(), Some(KrunInputEvent { ev_type: EV_ABS, code: (i & 1) as u16, value: i as i32 }));
        }
        assert_eq!(ring.pop(), None);
        assert!(ring.push(KrunInputEvent { ev_type: EV_SYN, code: 0, value: 0 }));
        assert_eq!(ring.pop(), Some(KrunInputEvent { ev_type: EV_SYN, code: 0, value: 0 }));
    }

    #[test]
    fn wake_pipe_readiness_and_drain_on_empty_in_next_event() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap();
        assert!(ensure_wake_pipe());
        reset_global_queue_and_drain_pipe();
        let fd = WAKE_RD.load(Ordering::Acquire);
        assert!(fd >= 0);
        let mut probe = [0u8; 8];
        // SAFETY: `fd` is a valid nonblocking pipe read fd and `probe` is writable.
        let r = unsafe { libc::read(fd, probe.as_mut_ptr().cast::<c_void>(), probe.len()) };
        assert_eq!(r, -1);
        assert_eq!(last_errno(), libc::EAGAIN);
        mn_input_post(EV_REL, 0, -42);
        mn_input_post(EV_SYN, 0, 0);
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: `pfd` points to 1 valid pollfd entry.
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 100) }, 1);
        assert_ne!(pfd.revents & libc::POLLIN, 0);
        let mut ev = KrunInputEvent::default();
        let mut some = false;
        // SAFETY: test-local pointers.
        assert_eq!(unsafe { next_event(ptr::null_mut(), &mut some, &mut ev, ptr::null_mut()) }, 0);
        assert!(some);
        assert_eq!(ev, KrunInputEvent { ev_type: EV_REL, code: 0, value: -42 });
        assert_eq!(unsafe { next_event(ptr::null_mut(), &mut some, &mut ev, ptr::null_mut()) }, 0);
        assert!(some);
        assert_eq!(ev, KrunInputEvent { ev_type: EV_SYN, code: 0, value: 0 });
        pfd.revents = 0;
        // SAFETY: `pfd` points to 1 valid pollfd entry.
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 0) }, 1);
        assert_eq!(unsafe { next_event(ptr::null_mut(), &mut some, &mut ev, ptr::null_mut()) }, 0);
        assert!(!some);
        pfd.revents = 0;
        // SAFETY: `pfd` points to 1 valid pollfd entry.
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 0) }, 0);
        // Null-pointer guards.
        assert_eq!(unsafe { next_event(ptr::null_mut(), ptr::null_mut(), &mut ev, ptr::null_mut()) }, KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM);
        assert_eq!(unsafe { next_event(ptr::null_mut(), &mut some, ptr::null_mut(), ptr::null_mut()) }, KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM);
    }

    #[test]
    fn capabilities_bitmasks_match_ev_key_rel_abs() {
        let mut bits = [0xAAu8; 64];
        let mut result: u8 = 0xFF;
        // SAFETY: test-local buffer/result.
        assert_eq!(unsafe { event_capabilities(ptr::null_mut(), EV_KEY as u8, bytes_mut(&mut bits), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 35);
        let has_bit = |buf: &[u8], bit: usize| (buf[bit / 8] & (1u8 << (bit % 8))) != 0;
        assert!(!has_bit(&bits, 0));
        for k in 1..0xf8 { assert!(has_bit(&bits, k), "missing KEY bit {k:#x}"); }
        for k in 0xf8..0x110 { assert!(!has_bit(&bits, k), "unexpected bit {k:#x}"); }
        for b in 0x110..=0x114 { assert!(has_bit(&bits, b), "missing BTN bit {b:#x}"); }
        assert!(!has_bit(&bits, 0x115));
        assert_eq!(unsafe { event_capabilities(ptr::null_mut(), EV_REL as u8, bytes_mut(&mut bits), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 2);
        assert!(has_bit(&bits, 0) && has_bit(&bits, 1) && !has_bit(&bits, 2) && has_bit(&bits, 6) && !has_bit(&bits, 7) && has_bit(&bits, 8) && !has_bit(&bits, 9));
        assert_eq!(unsafe { event_capabilities(ptr::null_mut(), EV_ABS as u8, bytes_mut(&mut bits), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 1);
        assert!(has_bit(&bits, 0) && has_bit(&bits, 1) && !has_bit(&bits, 2));
        assert_eq!(unsafe { event_capabilities(ptr::null_mut(), EV_SYN as u8, bytes_mut(&mut bits), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 0);
        assert!(bits.iter().all(|&b| b == 0));
        let mut tiny = [0xFFu8; 2];
        assert_eq!(unsafe { event_capabilities(ptr::null_mut(), EV_KEY as u8, bytes_mut(&mut tiny), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 2);
        assert_eq!(tiny, [0xFE, 0xFF]);
    }

    #[test]
    fn abs_info_bounds_and_properties() {
        let mut info = KrunInputAbsInfo { min: 99, max: 99, fuzz: 99, flat: 99, res: 99 };
        // SAFETY: test-local pointer; err_out must stay null on payload-free error.
        let mut err: *mut c_void = 0x1111usize as *mut c_void;
        assert_eq!(unsafe { abs_info(ptr::null_mut(), 0, &mut info, &mut err) }, 0);
        assert_eq!(info, KrunInputAbsInfo { min: 0, max: MN_INPUT_ABS_MAX, fuzz: 0, flat: 0, res: 0 });
        assert_eq!(unsafe { abs_info(ptr::null_mut(), 1, &mut info, ptr::null_mut()) }, 0);
        assert_eq!(info.max, 32767);
        err = 0x1111usize as *mut c_void;
        assert_eq!(unsafe { abs_info(ptr::null_mut(), 2, &mut info, &mut err) }, KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM);
        assert_eq!(err, 0x1111usize as *mut c_void);
        assert_eq!(unsafe { abs_info(ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut()) }, KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM);
        let mut props = [0xFFu8; 8];
        let mut result: u8 = 9;
        assert_eq!(unsafe { properties(ptr::null_mut(), bytes_mut(&mut props), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 0);
        assert!(props.iter().all(|&b| b == 0));
    }

    #[test]
    fn name_serial_ids_callbacks() {
        let mut buf = [0u8; 64];
        let mut result: u8 = 0;
        // SAFETY: test-local buffer/result.
        assert_eq!(unsafe { device_name(ptr::null_mut(), bytes_mut(&mut buf), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 19);
        assert_eq!(&buf[..result as usize], b"MacNeutron VM input");
        let mut short = [0u8; 4];
        assert_eq!(unsafe { device_name(ptr::null_mut(), bytes_mut(&mut short), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 4);
        assert_eq!(&short, b"MacN");
        let mut ser = [0u8; 4];
        assert_eq!(unsafe { serial_number(ptr::null_mut(), bytes_mut(&mut ser), &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 1);
        assert_eq!(ser[0], b'0');
        assert_eq!(unsafe { serial_number(ptr::null_mut(), KrunBytesMut { data: ser.as_mut_ptr(), len: 0 }, &mut result, ptr::null_mut()) }, 0);
        assert_eq!(result, 0);
        let mut dev_ids = KrunInputDeviceIds::default();
        assert_eq!(unsafe { device_ids(ptr::null_mut(), &mut dev_ids, ptr::null_mut()) }, 0);
        assert_eq!(dev_ids, KrunInputDeviceIds { bustype: 0x06, vendor: 0x4d4e, product: 1, version: 1 });
        assert_eq!(unsafe { device_ids(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) }, KRUN_ERROR_INPUT_BACKEND_INVALID_PARAM);
    }

    #[test]
    fn create_event_source_and_notification_use_host_fns() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap();
        assert!(ensure_wake_pipe());
        let self_data = (&MOCK_HOST_FNS as *const KrunInputHostFns).cast::<c_void>().cast_mut();
        // SAFETY: self_data is the mock host fns; return value is the mock sentinel.
        let handle = unsafe { create_event_source(self_data, ptr::null_mut()) };
        assert_eq!(handle as usize, 0x1234_5678);
        assert_eq!(MOCK_LAST_TAG.load(Ordering::SeqCst), KRUN_INPUT_EVENT_SOURCE_TYPE_TAG);
        assert_eq!(MOCK_LAST_VTABLE.load(Ordering::SeqCst), &EVENT_SOURCE_VTABLE as *const _ as usize);
        assert_eq!(MOCK_LAST_USER_DATA.load(Ordering::SeqCst), self_data as usize);
        assert!(unsafe { create_event_source(ptr::null_mut(), ptr::null_mut()) }.is_null());
        let rx = unsafe { notification_event(self_data, ptr::null_mut()) };
        assert_eq!(rx as usize, 0x8765_4321);
        assert_eq!(MOCK_LAST_FD.load(Ordering::SeqCst), WAKE_RD.load(Ordering::Acquire));
        assert_eq!(MOCK_LAST_READ_SIZE.load(Ordering::SeqCst), 0);
        assert_eq!(MOCK_LAST_FLAGS.load(Ordering::SeqCst), 0);
        // Vtables dispatch through the statics.
        assert_eq!(unsafe { (BACKEND_VTABLE.create_event_source)(self_data, ptr::null_mut()) } as usize, 0x1234_5678);
        assert_eq!(unsafe { (EVENT_SOURCE_VTABLE.notification_event)(self_data, ptr::null_mut()) } as usize, 0x8765_4321);
        unsafe { noop_drop(ptr::null_mut()) };
    }

    #[test]
    fn init_backend_returns_handle_via_host_fns() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("mn-input-test-{}", std::process::id()));
        let traces = dir.join("traces");
        std::fs::create_dir_all(&traces).unwrap();
        let capture = traces.join("capture");
        std::fs::write(&capture, b"1").unwrap();
        assert!(capture.exists());
        let share_cstr = CString::new(dir.to_string_lossy().as_bytes()).unwrap();
        let handle = init_backend(&share_cstr, &MOCK_HOST_FNS).expect("init_backend failed");
        assert!(!capture.exists(), "init_backend must unlink stale capture file");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(handle as usize, 0x1234_5678);
        assert_eq!(MOCK_LAST_TAG.load(Ordering::SeqCst), KRUN_INPUT_BACKEND_TYPE_TAG);
        assert_eq!(MOCK_LAST_VTABLE.load(Ordering::SeqCst), &BACKEND_VTABLE as *const _ as usize);
        assert_eq!(MOCK_LAST_USER_DATA.load(Ordering::SeqCst), &MOCK_HOST_FNS as *const _ as usize);
        reset_global_queue_and_drain_pipe();
    }
}
