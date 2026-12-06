// Clean-room MIT IOHIDManager raw HID passthrough with IOHIDLib report-buffer lifetime safety.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use block2::RcBlock;
use dispatch2::{DispatchObject, DispatchQueue, DispatchRetained, DispatchSource, DispatchTime};

use super::gc::{gccontroller_claims_hid, supports_hid_device};

pub const HID_MAX_DESC_BYTES: usize = 4096;
pub const HID_MAX_DEVICES: usize = 32;
pub const HID_GRACE_NS: u64 = 2 * 1_000_000_000;
pub const HID_TCC_POLL_NS: u64 = 3 * 1_000_000_000;

const K_IO_HID_MANAGER_OPTION_INDEPENDENT_DEVICES: u32 = 0x8;
const K_IO_HID_OPTIONS_TYPE_NONE: u32 = 0;
const K_IO_HID_REQUEST_TYPE_LISTEN_EVENT: u32 = 1;
const K_IO_HID_ACCESS_TYPE_GRANTED: u32 = 0;
const K_IO_RETURN_SUCCESS: i32 = 0;
const K_IO_RETURN_NOT_PERMITTED: i32 = -536870174; // 0xe00002e2

const K_IO_HID_REPORT_TYPE_INPUT: u32 = 0;
const K_IO_HID_REPORT_TYPE_OUTPUT: u32 = 1;
const K_IO_HID_REPORT_TYPE_FEATURE: u32 = 2;

const K_HID_PAGE_GENERIC_DESKTOP: i32 = 0x1;
const K_HID_USAGE_GD_JOYSTICK: i32 = 0x4;
const K_HID_USAGE_GD_GAME_PAD: i32 = 0x5;
const K_HID_USAGE_GD_MULTI_AXIS_CONTROLLER: i32 = 0x8;

const K_CF_NUMBER_INT_TYPE: isize = 9;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 0x1;
const K_IO_REGISTRY_ITERATE_PARENTS: u32 = 0x2;
const IO_OBJECT_NULL: u32 = 0;

type CFTypeRef = *const c_void;
type CFTypeID = usize;
type CFIndex = isize;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFDataRef = *const c_void;
type CFNumberRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFRunLoopRef = *mut c_void;
type CFRunLoopMode = CFStringRef;

type IOHIDManagerRef = *mut c_void;
type IOHIDDeviceRef = *mut c_void;
type IOReturn = i32;
type IOOptionBits = u32;
type IOHIDReportType = u32;
type IoServiceT = u32;

type IOHIDDeviceCallback = unsafe extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    device: IOHIDDeviceRef,
);
type IOHIDReportCallback = unsafe extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    rtype: IOHIDReportType,
    report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
);

#[repr(C)]
#[derive(Clone, Copy)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFRunLoopDefaultMode: CFRunLoopMode;

    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFNumberGetValue(number: CFNumberRef, the_type: CFIndex, value_ptr: *mut c_void) -> u8;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_rep: u8,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFDataGetTypeID() -> CFTypeID;
    fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
    fn CFDataGetBytes(the_data: CFDataRef, range: CFRange, buffer: *mut u8);
    fn CFArrayGetTypeID() -> CFTypeID;
    fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFRunLoopGetMain() -> CFRunLoopRef;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: IOHIDManagerRef,
        callback: Option<IOHIDDeviceCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerRegisterDeviceRemovalCallback(
        manager: IOHIDManagerRef,
        callback: Option<IOHIDDeviceCallback>,
        context: *mut c_void,
    );
    fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );
    fn IOHIDManagerUnscheduleFromRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDManagerClose(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;

    fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceScheduleWithRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );
    fn IOHIDDeviceUnscheduleFromRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );
    fn IOHIDDeviceRegisterInputReportCallback(
        device: IOHIDDeviceRef,
        report: *mut u8,
        report_length: CFIndex,
        callback: Option<IOHIDReportCallback>,
        context: *mut c_void,
    );
    fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
    fn IOHIDDeviceGetService(device: IOHIDDeviceRef) -> IoServiceT;
    fn IORegistryEntrySearchCFProperty(
        entry: IoServiceT,
        plane: *const c_char,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: IOOptionBits,
    ) -> CFTypeRef;
    fn IOHIDDeviceGetReport(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        report_id: CFIndex,
        report: *mut u8,
        p_report_length: *mut CFIndex,
    ) -> IOReturn;
    fn IOHIDDeviceSetReport(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        report_id: CFIndex,
        report: *const u8,
        report_length: CFIndex,
    ) -> IOReturn;
    fn IOHIDCheckAccess(request_type: u32) -> u32;
    fn IOHIDRequestAccess(request_type: u32) -> u8;
}

struct OwnedCfStr(CFStringRef);

impl OwnedCfStr {
    fn new(s: &str) -> Self {
        // SAFETY: `s` is valid UTF-8 bytes; `kCFAllocatorDefault` is valid.
        let r = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        Self(r)
    }

    fn as_ref(&self) -> CFStringRef {
        self.0
    }
}

impl Drop for OwnedCfStr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `CFStringCreateWithBytes`.
            unsafe { CFRelease(self.0) };
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum HidKind {
    #[default]
    None = 0,
    DualSense = 1,
    Steam = 2,
    Generic = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HidReportType {
    Input = 0,
    Output = 1,
    Feature = 2,
}

impl HidReportType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Feature => "feature",
        }
    }
}

#[derive(Clone, Default)]
pub struct HidDevInfo {
    pub kind: HidKind,
    pub bus: u16,
    pub vid: u16,
    pub pid: u16,
    pub ver: u16,
    pub country: u8,
    pub is_ble_steam: bool,
    pub uses_report_ids: bool,
    pub max_input: usize,
    pub max_output: usize,
    pub max_feature: usize,
    pub desc: Vec<u8>,
    pub name: String,
}

pub type HidInputCb = fn(slot: usize, report: &[u8]);
pub type HidGetReplyCb = fn(slot: usize, req_id: u32, err: u16, data: Option<&[u8]>);
pub type HidSetReplyCb = fn(slot: usize, req_id: u32, err: u16);
pub type HidDeviceCb = fn(dev: *mut HidDevice, info: &HidDevInfo);

#[derive(Clone, Copy, Default)]
pub struct HidCallbacks {
    pub on_ready: Option<HidDeviceCb>,
    pub on_gone: Option<HidDeviceCb>,
    pub on_get_reply: Option<HidGetReplyCb>,
    pub on_set_reply: Option<HidSetReplyCb>,
}

/// Testable IOHIDLib report-buffer lifetime interface.
#[derive(Clone, Copy)]
pub struct HidBackendOps {
    pub open_dev: Option<unsafe fn(raw_ref: *mut c_void) -> i32>,
    pub schedule: Option<unsafe fn(raw_ref: *mut c_void)>,
    pub register_input_cb:
        Option<unsafe fn(raw_ref: *mut c_void, buf: *mut u8, len: usize, dev_ctx: *mut c_void)>,
    pub unschedule: Option<unsafe fn(raw_ref: *mut c_void)>,
    pub close_dev: Option<unsafe fn(raw_ref: *mut c_void)>,
    pub release_dev: Option<unsafe fn(raw_ref: *mut c_void)>,
}

pub struct HidDevice {
    raw_ref: *mut c_void,
    ops: HidBackendOps,
    info: HidDevInfo,
    input_buf: Box<[u8]>,
    owner_slot: Option<usize>,
    on_input: Option<HidInputCb>,
    dualsense_suppressed: bool,
}

impl HidDevice {
    /// Creates a `HidDevice`, opens and schedules it, and registers `input_buf` ONCE for its lifetime.
    ///
    /// # Safety
    /// `raw_ref` must be a valid handle compatible with `ops`.
    pub unsafe fn create_with_ops(
        raw_ref: *mut c_void,
        info: &HidDevInfo,
        ops: HidBackendOps,
    ) -> Result<*mut HidDevice, i32> {
        if raw_ref.is_null() {
            return Err(-libc::EINVAL);
        }
        let cap = if info.max_input > 0 {
            info.max_input
        } else {
            64
        };
        let input_buf = vec![0u8; cap].into_boxed_slice();
        let mut boxed = Box::new(HidDevice {
            raw_ref,
            ops,
            info: info.clone(),
            input_buf,
            owner_slot: None,
            on_input: None,
            dualsense_suppressed: false,
        });

        if let Some(open_fn) = ops.open_dev {
            // SAFETY: Caller guarantees `raw_ref` is valid for `ops`.
            let err = unsafe { open_fn(raw_ref) };
            if err != 0 {
                return Err(err);
            }
        }
        if let Some(sched_fn) = ops.schedule {
            // SAFETY: `raw_ref` was opened successfully.
            unsafe { sched_fn(raw_ref) };
        }
        let buf_ptr = boxed.input_buf.as_mut_ptr();
        let buf_len = boxed.input_buf.len();
        let dev_ptr = Box::into_raw(boxed);
        // IOHIDLib report-buffer lifetime invariant: register input_buf ONCE while device is open;
        // never unregister or free until teardown.
        if let Some(reg_fn) = ops.register_input_cb {
            // SAFETY: `dev_ptr` points to a heap-pinned `HidDevice` whose `input_buf` lives until `destroy()`.
            unsafe {
                reg_fn(raw_ref, buf_ptr, buf_len, dev_ptr.cast());
            }
        }
        Ok(dev_ptr)
    }

    pub fn set_active(&mut self, active: Option<(usize, HidInputCb)>) {
        match active {
            Some((slot, cb)) => {
                self.owner_slot = Some(slot);
                self.on_input = Some(cb);
            }
            None => {
                self.owner_slot = None;
                self.on_input = None;
            }
        }
    }

    pub fn deliver_input(&self, report: &[u8]) {
        if report.is_empty() {
            return;
        }
        if let (Some(slot), Some(cb)) = (self.owner_slot, self.on_input) {
            cb(slot, report);
        }
    }

    /// Tears down `dev` strictly in `unschedule -> close -> release` order before freeing `input_buf`.
    ///
    /// # Safety
    /// `dev` must be a valid pointer returned by `create_with_ops` and never used again after this call.
    pub unsafe fn destroy(dev: *mut HidDevice) {
        if dev.is_null() {
            return;
        }
        // SAFETY: Caller guarantees exclusive ownership of `dev`.
        let mut boxed = unsafe { Box::from_raw(dev) };
        boxed.on_input = None;
        boxed.owner_slot = None;

        if let Some(unsched_fn) = boxed.ops.unschedule {
            // SAFETY: `boxed.raw_ref` is valid until `release_dev`.
            unsafe { unsched_fn(boxed.raw_ref) };
        }
        if let Some(close_fn) = boxed.ops.close_dev {
            // SAFETY: `boxed.raw_ref` is valid until `release_dev`.
            unsafe { close_fn(boxed.raw_ref) };
        }
        if let Some(release_fn) = boxed.ops.release_dev {
            // SAFETY: `boxed.raw_ref` is valid and released once here.
            unsafe { release_fn(boxed.raw_ref) };
        }
        // IOHIDLib report-buffer lifetime invariant: `input_buf` is dropped ONLY after unschedule + close + release.
        drop(boxed);
    }

    pub fn input_buf_ptr(&self) -> (*const u8, usize) {
        (self.input_buf.as_ptr(), self.input_buf.len())
    }

    pub fn active_slot(&self) -> Option<usize> {
        if self.on_input.is_some() {
            self.owner_slot
        } else {
            None
        }
    }

    pub fn info(&self) -> &HidDevInfo {
        &self.info
    }
}

unsafe extern "C" fn real_input_report_trampoline(
    context: *mut c_void,
    result: IOReturn,
    _sender: *mut c_void,
    _rtype: IOHIDReportType,
    _report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
) {
    if result != K_IO_RETURN_SUCCESS || context.is_null() || report.is_null() || report_length <= 0
    {
        return;
    }
    // SAFETY: `context` is the heap-pinned `*mut HidDevice` registered with IOHIDDevice;
    // `report` has `report_length` valid bytes for the duration of the callback.
    let (dev, slice) = unsafe {
        (
            &*(context as *const HidDevice),
            std::slice::from_raw_parts(report, report_length as usize),
        )
    };
    dev.deliver_input(slice);
}

unsafe fn iohid_open_dev(raw_ref: *mut c_void) -> i32 {
    // SAFETY: `raw_ref` is a valid IOHIDDeviceRef.
    unsafe { IOHIDDeviceOpen(raw_ref, K_IO_HID_OPTIONS_TYPE_NONE) }
}

unsafe fn iohid_schedule(raw_ref: *mut c_void) {
    // SAFETY: `raw_ref` is a valid IOHIDDeviceRef; `CFRunLoopGetMain()` and `kCFRunLoopDefaultMode` are valid.
    unsafe { IOHIDDeviceScheduleWithRunLoop(raw_ref, CFRunLoopGetMain(), kCFRunLoopDefaultMode) };
}

unsafe fn iohid_register_input_cb(
    raw_ref: *mut c_void,
    buf: *mut u8,
    len: usize,
    dev_ctx: *mut c_void,
) {
    // SAFETY: `buf` remains allocated and unmoved until `destroy()` after `unschedule + close + release`.
    unsafe {
        IOHIDDeviceRegisterInputReportCallback(
            raw_ref,
            buf,
            len as CFIndex,
            Some(real_input_report_trampoline),
            dev_ctx,
        );
    }
}

unsafe fn iohid_unschedule(raw_ref: *mut c_void) {
    // SAFETY: `raw_ref` is a valid IOHIDDeviceRef.
    unsafe { IOHIDDeviceUnscheduleFromRunLoop(raw_ref, CFRunLoopGetMain(), kCFRunLoopDefaultMode) };
}

unsafe fn iohid_close_dev(raw_ref: *mut c_void) {
    // SAFETY: `raw_ref` is a valid IOHIDDeviceRef.
    unsafe { IOHIDDeviceClose(raw_ref, K_IO_HID_OPTIONS_TYPE_NONE) };
}

unsafe fn iohid_release_dev(raw_ref: *mut c_void) {
    if !raw_ref.is_null() {
        // SAFETY: `raw_ref` was CFRetain'd for this `HidDevice`.
        unsafe { CFRelease(raw_ref) };
    }
}

const REAL_HID_OPS: HidBackendOps = HidBackendOps {
    open_dev: Some(iohid_open_dev),
    schedule: Some(iohid_schedule),
    register_input_cb: Some(iohid_register_input_cb),
    unschedule: Some(iohid_unschedule),
    close_dev: Some(iohid_close_dev),
    release_dev: Some(iohid_release_dev),
};

// --- Pure classification & descriptor helpers ---

pub fn desc_uses_report_ids(desc: &[u8]) -> bool {
    let mut i = 0usize;
    while i < desc.len() {
        let b = desc[i];
        if b == 0xfe {
            if i + 2 >= desc.len() {
                break;
            }
            i += 3 + usize::from(desc[i + 1]);
            continue;
        }
        let size_code = b & 0x03;
        let data_len = if size_code == 3 {
            4
        } else {
            usize::from(size_code)
        };
        if (b & 0xfc) == 0x84 {
            return true;
        }
        i += 1 + data_len;
    }
    false
}

pub fn get_report_buf_size(info: Option<&HidDevInfo>, rtype: HidReportType) -> usize {
    let Some(info) = info else {
        return 64;
    };
    let mut base = match rtype {
        HidReportType::Input => info.max_input,
        HidReportType::Output => info.max_output,
        HidReportType::Feature => info.max_feature,
    };
    if base == 0 {
        base = 64;
    }
    if info.is_ble_steam && rtype == HidReportType::Feature {
        base += 64;
    }
    base
}

pub fn normalize_name(src: &str) -> String {
    let mut out = String::with_capacity(src.len().min(127));
    for b in src.bytes() {
        if b.is_ascii_alphanumeric() {
            if out.len() >= 127 {
                break;
            }
            out.push(b.to_ascii_lowercase() as char);
        }
    }
    out
}

// --- CoreFoundation property inspection ---

unsafe fn read_int_prop(dev_ref: IOHIDDeviceRef, key: &str) -> Option<i32> {
    let cf_key = OwnedCfStr::new(key);
    // SAFETY: `dev_ref` and `cf_key` are valid CF objects.
    let val = unsafe { IOHIDDeviceGetProperty(dev_ref, cf_key.as_ref()) };
    // SAFETY: Checking CFTypeID before reading integer value.
    unsafe {
        if val.is_null() || CFGetTypeID(val) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i32 = 0;
        if CFNumberGetValue(val, K_CF_NUMBER_INT_TYPE, (&mut out as *mut i32).cast()) != 0 {
            Some(out)
        } else {
            None
        }
    }
}

unsafe fn read_usb_iface(dev_ref: IOHIDDeviceRef) -> Option<i32> {
    // SAFETY: Caller guarantees `dev_ref` is a valid IOHIDDeviceRef.
    if let Some(iface) = unsafe { read_int_prop(dev_ref, "bInterfaceNumber") } {
        return Some(iface);
    }
    // SAFETY: `dev_ref` is a valid IOHIDDeviceRef.
    let svc = unsafe { IOHIDDeviceGetService(dev_ref) };
    if svc == IO_OBJECT_NULL {
        return None;
    }
    let cf_key = OwnedCfStr::new("bInterfaceNumber");
    let plane = c"IOService";
    // SAFETY: `svc` is a valid io_service_t and `plane`/`cf_key` are valid.
    let val = unsafe {
        IORegistryEntrySearchCFProperty(
            svc,
            plane.as_ptr(),
            cf_key.as_ref(),
            kCFAllocatorDefault,
            K_IO_REGISTRY_ITERATE_PARENTS | K_IO_REGISTRY_ITERATE_RECURSIVELY,
        )
    };
    if val.is_null() {
        return None;
    }
    let mut out: i32 = 0;
    // SAFETY: `val` was retained by IORegistryEntrySearchCFProperty and is released before return.
    let ok = unsafe {
        let is_num = CFGetTypeID(val) == CFNumberGetTypeID()
            && CFNumberGetValue(val, K_CF_NUMBER_INT_TYPE, (&mut out as *mut i32).cast()) != 0;
        CFRelease(val);
        is_num
    };
    if ok {
        Some(out)
    } else {
        None
    }
}

unsafe fn read_str_prop(dev_ref: IOHIDDeviceRef, key: &str) -> Option<String> {
    let cf_key = OwnedCfStr::new(key);
    // SAFETY: `dev_ref` and `cf_key` are valid CF objects.
    let val = unsafe { IOHIDDeviceGetProperty(dev_ref, cf_key.as_ref()) };
    // SAFETY: Checking CFTypeID before extracting UTF-8 C string.
    unsafe {
        if val.is_null() || CFGetTypeID(val) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = [0 as c_char; 128];
        if CFStringGetCString(
            val,
            buf.as_mut_ptr(),
            buf.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        ) == 0
        {
            return None;
        }
        Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
    }
}

unsafe fn is_usage_gamepad_or_joystick(dev_ref: IOHIDDeviceRef) -> bool {
    // SAFETY: Caller guarantees `dev_ref` is a valid IOHIDDeviceRef.
    let (page, usage) = unsafe {
        (
            read_int_prop(dev_ref, "PrimaryUsagePage"),
            read_int_prop(dev_ref, "PrimaryUsage"),
        )
    };
    let has_primary = page.is_some() && usage.is_some();
    let p_val = page.unwrap_or(0);
    let u_val = usage.unwrap_or(0);

    if has_primary
        && p_val == K_HID_PAGE_GENERIC_DESKTOP
        && u_val == K_HID_USAGE_GD_MULTI_AXIS_CONTROLLER
    {
        return false; // Exclude Usage=8 (SpaceMouse / multi-axis).
    }
    let mut matched = has_primary
        && p_val == K_HID_PAGE_GENERIC_DESKTOP
        && (u_val == K_HID_USAGE_GD_JOYSTICK || u_val == K_HID_USAGE_GD_GAME_PAD);

    let pairs_key = OwnedCfStr::new("DeviceUsagePairs");
    let page_key = OwnedCfStr::new("DeviceUsagePage");
    let usage_key = OwnedCfStr::new("DeviceUsage");

    // SAFETY: Inspecting CFArray<CFDictionary> `DeviceUsagePairs` property.
    unsafe {
        let pairs = IOHIDDeviceGetProperty(dev_ref, pairs_key.as_ref());
        if !pairs.is_null() && CFGetTypeID(pairs) == CFArrayGetTypeID() {
            let n = CFArrayGetCount(pairs);
            for i in 0..n {
                let elem = CFArrayGetValueAtIndex(pairs, i);
                if elem.is_null() || CFGetTypeID(elem) != CFDictionaryGetTypeID() {
                    continue;
                }
                let p = CFDictionaryGetValue(elem, page_key.as_ref());
                let u = CFDictionaryGetValue(elem, usage_key.as_ref());
                let mut dp: i32 = 0;
                let mut du: i32 = 0;
                if !p.is_null()
                    && !u.is_null()
                    && CFGetTypeID(p) == CFNumberGetTypeID()
                    && CFGetTypeID(u) == CFNumberGetTypeID()
                    && CFNumberGetValue(p, K_CF_NUMBER_INT_TYPE, (&mut dp as *mut i32).cast()) != 0
                    && CFNumberGetValue(u, K_CF_NUMBER_INT_TYPE, (&mut du as *mut i32).cast()) != 0
                    && dp == K_HID_PAGE_GENERIC_DESKTOP
                {
                    if du == K_HID_USAGE_GD_MULTI_AXIS_CONTROLLER {
                        return false;
                    }
                    if du == K_HID_USAGE_GD_JOYSTICK || du == K_HID_USAGE_GD_GAME_PAD {
                        matched = true;
                    }
                }
            }
        }
    }
    matched
}

unsafe fn classify_device(dev_ref: IOHIDDeviceRef) -> Option<HidDevInfo> {
    // SAFETY: Caller guarantees `dev_ref` is a valid IOHIDDeviceRef.
    let vid = unsafe { read_int_prop(dev_ref, "VendorID") }? as u16;
    // SAFETY: Reading ProductID, VersionNumber, and CountryCode properties.
    let pid = unsafe { read_int_prop(dev_ref, "ProductID") }? as u16;
    // SAFETY: Optional integer properties.
    let ver = unsafe { read_int_prop(dev_ref, "VersionNumber") }.unwrap_or(0) as u16;
    // SAFETY: Optional integer properties.
    let country = unsafe { read_int_prop(dev_ref, "CountryCode") }.unwrap_or(0) as u8;

    let mut mapped_pid = pid;
    let mut is_ble_steam = false;
    let kind = if vid == 0x054c && (pid == 0x0ce6 || pid == 0x0df2) {
        HidKind::DualSense
    } else if vid == 0x28de && pid == 0x1302 {
        HidKind::Steam
    } else if vid == 0x28de && pid == 0x1303 {
        is_ble_steam = true;
        HidKind::Steam
    } else if vid == 0x28de && pid == 0x1304 {
        // SAFETY: `dev_ref` is valid.
        let iface = unsafe { read_usb_iface(dev_ref) }?;
        if !(2..=5).contains(&iface) {
            return None;
        }
        mapped_pid = 0x1302;
        HidKind::Steam
    // SAFETY: `dev_ref` is valid.
    } else if unsafe { is_usage_gamepad_or_joystick(dev_ref) } {
        HidKind::Generic
    } else {
        return None;
    };

    let desc_key = OwnedCfStr::new("ReportDescriptor");
    // SAFETY: Reading CFData `ReportDescriptor` property.
    let desc_val = unsafe { IOHIDDeviceGetProperty(dev_ref, desc_key.as_ref()) };
    // SAFETY: Checking CFData type and copying descriptor bytes.
    let desc = unsafe {
        if desc_val.is_null() || CFGetTypeID(desc_val) != CFDataGetTypeID() {
            return None;
        }
        let desc_len = CFDataGetLength(desc_val);
        if desc_len <= 0 || desc_len as usize > HID_MAX_DESC_BYTES {
            return None;
        }
        let mut buf = vec![0u8; desc_len as usize];
        CFDataGetBytes(
            desc_val,
            CFRange {
                location: 0,
                length: desc_len,
            },
            buf.as_mut_ptr(),
        );
        buf
    };

    let uses_report_ids = desc_uses_report_ids(&desc);
    // SAFETY: Optional report-size and transport properties on `dev_ref`.
    let (max_in, max_out, max_feat, transport, product_name) = unsafe {
        (
            read_int_prop(dev_ref, "MaxInputReportSize").unwrap_or(64),
            read_int_prop(dev_ref, "MaxOutputReportSize").unwrap_or(64),
            read_int_prop(dev_ref, "MaxFeatureReportSize").unwrap_or(64),
            read_str_prop(dev_ref, "Transport").unwrap_or_default(),
            read_str_prop(dev_ref, "Product").unwrap_or_default(),
        )
    };

    let is_bt = transport.eq_ignore_ascii_case("Bluetooth")
        || transport.eq_ignore_ascii_case("BluetoothLowEnergy");

    let name = if product_name.is_empty() {
        format!("HID Gamepad {:04x}:{:04x}", vid, mapped_pid)
    } else {
        product_name
    };

    Some(HidDevInfo {
        kind,
        bus: if is_bt { 0x0005 } else { 0x0003 },
        vid,
        pid: mapped_pid,
        ver,
        country,
        is_ble_steam,
        uses_report_ids,
        max_input: if max_in > 0 { max_in as usize } else { 64 },
        max_output: if max_out > 0 { max_out as usize } else { 64 },
        max_feature: if max_feat > 0 { max_feat as usize } else { 64 },
        desc,
        name,
    })
}

// --- Host IOHIDManager state ---

struct SlotEntry {
    in_use: bool,
    dev_ref: IOHIDDeviceRef,
    info: HidDevInfo,
    dev: *mut HidDevice,
    waiting_grace: bool,
    grace_gen: u64,
}

impl Default for SlotEntry {
    fn default() -> Self {
        Self {
            in_use: false,
            dev_ref: ptr::null_mut(),
            info: HidDevInfo::default(),
            dev: ptr::null_mut(),
            waiting_grace: false,
            grace_gen: 0,
        }
    }
}

struct HidState {
    running: bool,
    mgr: IOHIDManagerRef,
    report_queue: Option<DispatchRetained<DispatchQueue>>,
    cbs: HidCallbacks,
    entries: [SlotEntry; HID_MAX_DEVICES],
    next_grace_gen: u64,
    session_gen: u64,
    tcc_logged: bool,
    tcc_requested: bool,
    tcc_recreated: bool,
    tcc_timer: Option<DispatchRetained<DispatchSource>>,
}

// SAFETY: `HidState` is synchronized behind `HID_STATE` Mutex; CF/IOKit refs live on the main thread.
unsafe impl Send for HidState {}

impl HidState {
    fn new() -> Self {
        Self {
            running: false,
            mgr: ptr::null_mut(),
            report_queue: None,
            cbs: HidCallbacks::default(),
            entries: std::array::from_fn(|_| SlotEntry::default()),
            next_grace_gen: 0,
            session_gen: 0,
            tcc_logged: false,
            tcc_requested: false,
            tcc_recreated: false,
            tcc_timer: None,
        }
    }
}

static HID_STATE: OnceLock<Mutex<HidState>> = OnceLock::new();
static HID_RUNNING: AtomicBool = AtomicBool::new(false);
static HID_SESSION_GEN: AtomicU64 = AtomicU64::new(0);

fn hid_state() -> &'static Mutex<HidState> {
    HID_STATE.get_or_init(|| Mutex::new(HidState::new()))
}

fn lock_hid() -> std::sync::MutexGuard<'static, HidState> {
    match hid_state().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn dualsense_count(st: &HidState) -> usize {
    st.entries
        .iter()
        .filter(|e| e.in_use && e.info.kind == HidKind::DualSense)
        .count()
}

fn dualsense_hid_enabled(st: &HidState) -> bool {
    if std::env::var("MN_GAMEPAD_HID_DUALSENSE").as_deref() == Ok("0") {
        return false;
    }
    dualsense_count(st) == 1
}

enum PendingEvent {
    Ready(Option<HidDeviceCb>, *mut HidDevice, HidDevInfo),
    Gone(Option<HidDeviceCb>, *mut HidDevice, HidDevInfo, bool),
}

fn dispatch_pending_events(events: Vec<PendingEvent>) {
    for ev in events {
        match ev {
            PendingEvent::Ready(cb, dev, info) => {
                if let Some(f) = cb {
                    f(dev, &info);
                }
            }
            PendingEvent::Gone(cb, dev, info, destroy) => {
                if let Some(f) = cb {
                    f(dev, &info);
                }
                if destroy {
                    // SAFETY: `dev` was detached from `SlotEntry` and is no longer referenced anywhere.
                    unsafe { HidDevice::destroy(dev) };
                }
            }
        }
    }
}

fn handle_tcc_not_permitted(st: &mut HidState) {
    if !st.tcc_logged {
        st.tcc_logged = true;
        eprintln!("macneutron-vm: Input Monitoring permission required for HID gamepad");
    }
    if !st.tcc_requested {
        st.tcc_requested = true;
        // SAFETY: Standard IOKit Input Monitoring TCC permission request.
        let _ = unsafe { IOHIDRequestAccess(K_IO_HID_REQUEST_TYPE_LISTEN_EVENT) };
        start_tcc_poll(st);
    }
}

fn start_tcc_poll(st: &mut HidState) {
    if st.tcc_timer.is_some() || st.tcc_recreated {
        return;
    }
    let main_q = DispatchQueue::main();
    // SAFETY: Creating a timer dispatch source on the main queue.
    let timer = unsafe {
        DispatchSource::new(
            (&raw const dispatch2::_dispatch_source_type_timer).cast_mut(),
            0,
            0,
            Some(main_q),
        )
    };
    timer.set_timer(
        DispatchTime::NOW.time(HID_TCC_POLL_NS as i64),
        HID_TCC_POLL_NS,
        500_000_000,
    );
    let blk = RcBlock::new(move || {
        let mut should_recreate = false;
        {
            let mut st = lock_hid();
            if !st.running || st.tcc_recreated {
                return;
            }
            // SAFETY: Checking current Input Monitoring TCC grant status.
            if unsafe { IOHIDCheckAccess(K_IO_HID_REQUEST_TYPE_LISTEN_EVENT) }
                == K_IO_HID_ACCESS_TYPE_GRANTED
            {
                st.tcc_recreated = true;
                if let Some(t) = st.tcc_timer.take() {
                    t.cancel();
                }
                should_recreate = true;
            }
        }
        if should_recreate {
            let events = {
                let mut st = lock_hid();
                teardown_hid_manager_locked(&mut st)
            };
            dispatch_pending_events(events);
            let _ = setup_hid_manager();
        }
    });
    // SAFETY: Setting event handler block on `timer` before resuming.
    unsafe { timer.set_event_handler_with_block(RcBlock::as_ptr(&blk)) };
    timer.resume();
    st.tcc_timer = Some(timer);
}

fn open_entry_if_eligible(st: &mut HidState, idx: usize, events: &mut Vec<PendingEvent>) {
    let allow_ds = dualsense_hid_enabled(st);
    let running = st.running;
    let on_ready = st.cbs.on_ready;
    let mut tcc_denied = false;

    {
        let e = &mut st.entries[idx];
        if !running || !e.in_use || !e.dev.is_null() || e.waiting_grace {
            return;
        }
        if e.info.kind == HidKind::DualSense && !allow_ds {
            return;
        }
        // SAFETY: `e.dev_ref` is retained for the new `HidDevice`; released on failure or in `destroy()`.
        unsafe { CFRetain(e.dev_ref) };
        // SAFETY: `e.dev_ref` is a valid retained IOHIDDeviceRef compatible with `REAL_HID_OPS`.
        match unsafe { HidDevice::create_with_ops(e.dev_ref, &e.info, REAL_HID_OPS) } {
            Ok(dev) => {
                e.dev = dev;
                events.push(PendingEvent::Ready(on_ready, dev, e.info.clone()));
            }
            Err(err) => {
                // SAFETY: Releasing the retain taken just above because `create_with_ops` failed.
                unsafe { CFRelease(e.dev_ref) };
                if err == K_IO_RETURN_NOT_PERMITTED {
                    tcc_denied = true;
                }
            }
        }
    }

    if tcc_denied {
        handle_tcc_not_permitted(st);
    }
}

fn sync_dualsense_policy(st: &mut HidState, events: &mut Vec<PendingEvent>) {
    let allow = dualsense_hid_enabled(st);
    let on_ready = st.cbs.on_ready;
    let on_gone = st.cbs.on_gone;
    for i in 0..HID_MAX_DEVICES {
        if !st.entries[i].in_use || st.entries[i].info.kind != HidKind::DualSense {
            continue;
        }
        if !allow && !st.entries[i].dev.is_null() {
            // SAFETY: `st.entries[i].dev` is owned on main thread and non-null.
            let dev_ref = unsafe { &mut *st.entries[i].dev };
            if !dev_ref.dualsense_suppressed {
                dev_ref.dualsense_suppressed = true;
                events.push(PendingEvent::Gone(
                    on_gone,
                    st.entries[i].dev,
                    dev_ref.info.clone(),
                    false,
                ));
            }
        } else if allow {
            if st.entries[i].dev.is_null() {
                open_entry_if_eligible(st, i, events);
            } else {
                // SAFETY: `st.entries[i].dev` is owned on main thread and non-null.
                let dev_ref = unsafe { &mut *st.entries[i].dev };
                if dev_ref.dualsense_suppressed {
                    dev_ref.dualsense_suppressed = false;
                    events.push(PendingEvent::Ready(
                        on_ready,
                        st.entries[i].dev,
                        dev_ref.info.clone(),
                    ));
                }
            }
        }
    }
}

fn find_entry_by_ref(st: &HidState, dev_ref: IOHIDDeviceRef) -> Option<usize> {
    st.entries
        .iter()
        .position(|e| e.in_use && e.dev_ref == dev_ref)
}

fn remove_entry_locked(st: &mut HidState, idx: usize, events: &mut Vec<PendingEvent>) {
    let kind;
    let dev_to_drop;
    let ref_to_release;
    let on_gone = st.cbs.on_gone;
    {
        let e = &mut st.entries[idx];
        if !e.in_use {
            return;
        }
        kind = e.info.kind;
        e.waiting_grace = false;
        e.grace_gen = e.grace_gen.wrapping_add(1);
        dev_to_drop = e.dev;
        e.dev = ptr::null_mut();
        ref_to_release = e.dev_ref;
        e.dev_ref = ptr::null_mut();
        e.in_use = false;
    }

    if !dev_to_drop.is_null() {
        // SAFETY: `dev_to_drop` is valid until `PendingEvent::Gone` destroys it.
        let (suppressed, info) = unsafe {
            let d = &*dev_to_drop;
            (d.dualsense_suppressed, d.info.clone())
        };
        let cb = if suppressed { None } else { on_gone };
        events.push(PendingEvent::Gone(cb, dev_to_drop, info, true));
    }
    if !ref_to_release.is_null() {
        // SAFETY: `ref_to_release` was CFRetain'd when `SlotEntry` was populated.
        unsafe { CFRelease(ref_to_release) };
    }
    if kind == HidKind::DualSense {
        sync_dualsense_policy(st, events);
    }
}

unsafe extern "C" fn on_hid_matched(
    _context: *mut c_void,
    result: IOReturn,
    _sender: *mut c_void,
    dev_ref: IOHIDDeviceRef,
) {
    if result != K_IO_RETURN_SUCCESS || dev_ref.is_null() {
        return;
    }
    let mut events = Vec::new();
    let mut grace_gen_info: Option<(usize, u64)> = None;

    {
        let mut st = lock_hid();
        if !st.running || find_entry_by_ref(&st, dev_ref).is_some() {
            return;
        }
        // SAFETY: `dev_ref` is a valid IOHIDDeviceRef provided by IOHIDManager callback.
        let Some(info) = (unsafe { classify_device(dev_ref) }) else {
            return;
        };
        let Some(free_idx) = st.entries.iter().position(|e| !e.in_use) else {
            return;
        };

        // SAFETY: Retaining `dev_ref` for storage in `SlotEntry`.
        unsafe { CFRetain(dev_ref) };
        let e = &mut st.entries[free_idx];
        e.in_use = true;
        e.dev_ref = dev_ref;
        e.info = info.clone();
        e.dev = ptr::null_mut();
        e.waiting_grace = false;
        e.grace_gen = 0;

        if info.kind == HidKind::DualSense {
            sync_dualsense_policy(&mut st, &mut events);
        } else if info.kind == HidKind::Generic && supports_hid_device(dev_ref) {
            st.next_grace_gen = st.next_grace_gen.wrapping_add(1);
            let gen = st.next_grace_gen;
            st.entries[free_idx].waiting_grace = true;
            st.entries[free_idx].grace_gen = gen;
            grace_gen_info = Some((free_idx, gen));
        } else {
            open_entry_if_eligible(&mut st, free_idx, &mut events);
        }
    }

    dispatch_pending_events(events);

    if let Some((idx, gen)) = grace_gen_info {
        let when = DispatchTime::NOW.time(HID_GRACE_NS as i64);
        let _ = DispatchQueue::main().after(when, move || {
            let claim_check = {
                let st = lock_hid();
                let e = &st.entries[idx];
                if !st.running || !e.in_use || e.grace_gen != gen {
                    None
                } else {
                    // SAFETY: Retaining `e.dev_ref` while checking GCController claim outside `HID_STATE`.
                    unsafe { CFRetain(e.dev_ref) };
                    Some((e.dev_ref, e.info.clone()))
                }
            };
            let Some((ref_copy, info)) = claim_check else {
                return;
            };
            let claimed = gccontroller_claims_hid(ref_copy, &info);
            // SAFETY: Releasing temporary retain taken above.
            unsafe { CFRelease(ref_copy) };

            let mut events = Vec::new();
            {
                let mut st = lock_hid();
                if !st.running {
                    return;
                }
                let e = &mut st.entries[idx];
                if !e.in_use || e.grace_gen != gen {
                    return;
                }
                e.waiting_grace = false;
                if !claimed {
                    open_entry_if_eligible(&mut st, idx, &mut events);
                }
            }
            dispatch_pending_events(events);
        });
    }
}

unsafe extern "C" fn on_hid_removed(
    _context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    dev_ref: IOHIDDeviceRef,
) {
    if dev_ref.is_null() {
        return;
    }
    let events = {
        let mut st = lock_hid();
        let Some(idx) = find_entry_by_ref(&st, dev_ref) else {
            return;
        };
        let mut events = Vec::new();
        remove_entry_locked(&mut st, idx, &mut events);
        events
    };
    dispatch_pending_events(events);
}

fn setup_hid_manager() -> i32 {
    // SAFETY: Creating and configuring IOHIDManager on main CFRunLoop.
    let mgr = unsafe {
        IOHIDManagerCreate(
            kCFAllocatorDefault,
            K_IO_HID_MANAGER_OPTION_INDEPENDENT_DEVICES,
        )
    };
    if mgr.is_null() {
        return -1;
    }
    // SAFETY: `mgr` is a valid IOHIDManagerRef; callbacks and main run loop are valid.
    let kr = unsafe {
        IOHIDManagerSetDeviceMatching(mgr, ptr::null());
        IOHIDManagerRegisterDeviceMatchingCallback(mgr, Some(on_hid_matched), ptr::null_mut());
        IOHIDManagerRegisterDeviceRemovalCallback(mgr, Some(on_hid_removed), ptr::null_mut());
        IOHIDManagerScheduleWithRunLoop(mgr, CFRunLoopGetMain(), kCFRunLoopDefaultMode);
        IOHIDManagerOpen(mgr, K_IO_HID_OPTIONS_TYPE_NONE)
    };
    if kr != K_IO_RETURN_SUCCESS {
        // SAFETY: Opening failed; unschedule and release `mgr`.
        unsafe {
            IOHIDManagerUnscheduleFromRunLoop(mgr, CFRunLoopGetMain(), kCFRunLoopDefaultMode);
            CFRelease(mgr);
        }
        if kr == K_IO_RETURN_NOT_PERMITTED {
            let mut st = lock_hid();
            handle_tcc_not_permitted(&mut st);
        }
        return -1;
    }
    let mut st = lock_hid();
    st.mgr = mgr;
    0
}

fn teardown_hid_manager_locked(st: &mut HidState) -> Vec<PendingEvent> {
    let mut events = Vec::new();
    for i in 0..HID_MAX_DEVICES {
        if st.entries[i].in_use {
            remove_entry_locked(st, i, &mut events);
        }
    }
    if !st.mgr.is_null() {
        let mgr = st.mgr;
        st.mgr = ptr::null_mut();
        // SAFETY: `mgr` is a valid open IOHIDManagerRef.
        unsafe {
            IOHIDManagerUnscheduleFromRunLoop(mgr, CFRunLoopGetMain(), kCFRunLoopDefaultMode);
            IOHIDManagerClose(mgr, K_IO_HID_OPTIONS_TYPE_NONE);
            CFRelease(mgr);
        }
    }
    events
}

pub fn init(cbs: HidCallbacks) -> i32 {
    if HID_RUNNING.load(Ordering::Acquire) {
        shutdown();
    }
    {
        let mut st = lock_hid();
        st.running = false;
        st.session_gen = st.session_gen.wrapping_add(1);
        HID_SESSION_GEN.store(st.session_gen, Ordering::Release);
        st.mgr = ptr::null_mut();
        st.report_queue = Some(DispatchQueue::new("io.macneutron.gamepad.hid.report", None));
        st.tcc_timer = None;
        st.tcc_logged = false;
        st.tcc_requested = false;
        st.tcc_recreated = false;
        st.cbs = cbs;
        st.running = true;
        HID_RUNNING.store(true, Ordering::Release);
    }
    setup_hid_manager()
}

pub fn shutdown() {
    HID_RUNNING.store(false, Ordering::Release);
    let events = {
        let mut st = lock_hid();
        st.running = false;
        st.session_gen = st.session_gen.wrapping_add(1);
        HID_SESSION_GEN.store(st.session_gen, Ordering::Release);
        if let Some(t) = st.tcc_timer.take() {
            t.cancel();
        }
        let events = teardown_hid_manager_locked(&mut st);
        st.report_queue = None;
        st.cbs = HidCallbacks::default();
        events
    };
    dispatch_pending_events(events);
}

pub fn on_gccontroller_changed() {
    // Grace timers inspect [GCController controllers] on expiry; nothing extra required here.
}

fn to_iohid_report_type(t: HidReportType) -> IOHIDReportType {
    match t {
        HidReportType::Input => K_IO_HID_REPORT_TYPE_INPUT,
        HidReportType::Output => K_IO_HID_REPORT_TYPE_OUTPUT,
        HidReportType::Feature => K_IO_HID_REPORT_TYPE_FEATURE,
    }
}

struct SendableDeviceRef(IOHIDDeviceRef);

// SAFETY: `IOHIDDeviceRef` is CFRetain'd for the async `report_queue` block and CFRelease'd after
// `IOHIDDeviceGetReport`/`IOHIDDeviceSetReport` completes.
unsafe impl Send for SendableDeviceRef {}

/// Asynchronously reads a report on `report_queue`, capturing only a retained `IOHIDDeviceRef`.
///
/// # Safety
/// `dev` must be a valid main-thread `*const HidDevice` pointer.
pub unsafe fn get_report(
    dev: *const HidDevice,
    slot: usize,
    req_id: u32,
    rtype: HidReportType,
    rnum: u8,
) {
    let (reply_cb, queue, sess_gen) = {
        let st = lock_hid();
        (st.cbs.on_get_reply, st.report_queue.clone(), st.session_gen)
    };

    let dev_ref_opt = if !dev.is_null() {
        // SAFETY: Caller guarantees `dev` is a valid main-thread `HidDevice`.
        let d = unsafe { &*dev };
        if !d.raw_ref.is_null() {
            Some((d.raw_ref, get_report_buf_size(Some(&d.info), rtype)))
        } else {
            None
        }
    } else {
        None
    };

    let (Some((raw_ref, buf_sz)), Some(queue), true) =
        (dev_ref_opt, queue, HID_RUNNING.load(Ordering::Acquire))
    else {
        if let Some(cb) = reply_cb {
            cb(slot, req_id, libc::ENODEV as u16, None);
        }
        return;
    };

    // Capture CFRetain(ref) ONLY, never the main-thread HidDevice pointer.
    // SAFETY: `raw_ref` is a valid IOHIDDeviceRef; retained for background block.
    unsafe { CFRetain(raw_ref) };
    let send_ref = SendableDeviceRef(raw_ref);
    let io_type = to_iohid_report_type(rtype);

    queue.exec_async(move || {
        let send_ref = send_ref;
        let mut buf = vec![0u8; buf_sz];
        let mut err = libc::EIO as u16;
        let mut out_len = 0usize;
        let mut len = buf_sz as CFIndex;
        // SAFETY: `send_ref.0` is a retained IOHIDDeviceRef; `buf` has `buf_sz` bytes.
        let kr = unsafe {
            IOHIDDeviceGetReport(
                send_ref.0,
                io_type,
                rnum as CFIndex,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        if kr == K_IO_RETURN_SUCCESS && len >= 0 {
            err = 0;
            out_len = (len as usize).min(buf_sz).min(HID_MAX_DESC_BYTES);
        }
        // SAFETY: Releasing the CFRetain taken on the main thread.
        unsafe { CFRelease(send_ref.0) };

        DispatchQueue::main().exec_async(move || {
            if HID_RUNNING.load(Ordering::Acquire)
                && HID_SESSION_GEN.load(Ordering::Acquire) == sess_gen
            {
                if let Some(cb) = reply_cb {
                    cb(slot, req_id, err, Some(&buf[..out_len]));
                }
            }
        });
    });
}

/// Asynchronously writes a report with reply on `report_queue`, capturing only a retained `IOHIDDeviceRef`.
///
/// # Safety
/// `dev` must be a valid main-thread `*const HidDevice` pointer.
pub unsafe fn set_report(
    dev: *const HidDevice,
    slot: usize,
    req_id: u32,
    rtype: HidReportType,
    data: &[u8],
) {
    let (reply_cb, queue, sess_gen) = {
        let st = lock_hid();
        (st.cbs.on_set_reply, st.report_queue.clone(), st.session_gen)
    };

    let dev_ref_opt = if !dev.is_null() && !data.is_empty() {
        // SAFETY: Caller guarantees `dev` is a valid main-thread `HidDevice`.
        let d = unsafe { &*dev };
        if !d.raw_ref.is_null() {
            Some((d.raw_ref, d.info.uses_report_ids))
        } else {
            None
        }
    } else {
        None
    };

    let (Some((raw_ref, uses_ids)), Some(queue), true) =
        (dev_ref_opt, queue, HID_RUNNING.load(Ordering::Acquire))
    else {
        if let Some(cb) = reply_cb {
            cb(slot, req_id, libc::ENODEV as u16);
        }
        return;
    };

    // SAFETY: `raw_ref` is a valid IOHIDDeviceRef; retained for background block.
    unsafe { CFRetain(raw_ref) };
    let send_ref = SendableDeviceRef(raw_ref);
    let copy = data.to_vec();
    let rnum = if uses_ids { copy[0] as CFIndex } else { 0 };
    let io_type = to_iohid_report_type(rtype);

    queue.exec_async(move || {
        let send_ref = send_ref;
        // SAFETY: `send_ref.0` is a retained IOHIDDeviceRef; `copy` is a valid byte slice.
        let kr = unsafe {
            IOHIDDeviceSetReport(
                send_ref.0,
                io_type,
                rnum,
                copy.as_ptr(),
                copy.len() as CFIndex,
            )
        };
        let err = if kr == K_IO_RETURN_SUCCESS {
            0
        } else {
            libc::EIO as u16
        };
        // SAFETY: Releasing the CFRetain taken on the main thread.
        unsafe { CFRelease(send_ref.0) };

        DispatchQueue::main().exec_async(move || {
            if HID_RUNNING.load(Ordering::Acquire)
                && HID_SESSION_GEN.load(Ordering::Acquire) == sess_gen
            {
                if let Some(cb) = reply_cb {
                    cb(slot, req_id, err);
                }
            }
        });
    });
}

/// Asynchronously sends an output/feature report without reply on `report_queue`.
///
/// # Safety
/// `dev` must be a valid main-thread `*const HidDevice` pointer.
pub unsafe fn output_report(dev: *const HidDevice, rtype: HidReportType, data: &[u8]) {
    let queue = {
        let st = lock_hid();
        st.report_queue.clone()
    };
    if dev.is_null() || data.is_empty() || !HID_RUNNING.load(Ordering::Acquire) {
        return;
    }
    let Some(queue) = queue else {
        return;
    };
    // SAFETY: Caller guarantees `dev` is a valid main-thread `HidDevice`.
    let d = unsafe { &*dev };
    if d.raw_ref.is_null() {
        return;
    }

    // SAFETY: `d.raw_ref` is a valid IOHIDDeviceRef; retained for background block.
    unsafe { CFRetain(d.raw_ref) };
    let send_ref = SendableDeviceRef(d.raw_ref);
    let copy = data.to_vec();
    let rnum = if d.info.uses_report_ids {
        copy[0] as CFIndex
    } else {
        0
    };
    let io_type = to_iohid_report_type(rtype);

    queue.exec_async(move || {
        let send_ref = send_ref;
        // SAFETY: `send_ref.0` is a retained IOHIDDeviceRef; `copy` is a valid byte slice.
        let _ = unsafe {
            IOHIDDeviceSetReport(
                send_ref.0,
                io_type,
                rnum,
                copy.as_ptr(),
                copy.len() as CFIndex,
            )
        };
        // SAFETY: Releasing the CFRetain taken on the main thread.
        unsafe { CFRelease(send_ref.0) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockHidHw {
        open_calls: usize,
        sched_calls: usize,
        reg_calls: usize,
        unsched_calls: usize,
        close_calls: usize,
        release_calls: usize,
        order: String,
        reg_buf: *mut u8,
        reg_len: usize,
        reg_ctx: *mut c_void,
        dev_for_check: *const HidDevice,
        buf_alive_at_release: bool,
    }

    impl Default for MockHidHw {
        fn default() -> Self {
            Self {
                open_calls: 0,
                sched_calls: 0,
                reg_calls: 0,
                unsched_calls: 0,
                close_calls: 0,
                release_calls: 0,
                order: String::new(),
                reg_buf: ptr::null_mut(),
                reg_len: 0,
                reg_ctx: ptr::null_mut(),
                dev_for_check: ptr::null(),
                buf_alive_at_release: false,
            }
        }
    }

    unsafe fn mock_open(raw_ref: *mut c_void) -> i32 {
        // SAFETY: `raw_ref` points to `MockHidHw` for the duration of the test.
        let hw = unsafe { &mut *(raw_ref as *mut MockHidHw) };
        hw.open_calls += 1;
        hw.order.push('O');
        0
    }

    unsafe fn mock_sched(raw_ref: *mut c_void) {
        // SAFETY: `raw_ref` points to `MockHidHw`.
        let hw = unsafe { &mut *(raw_ref as *mut MockHidHw) };
        hw.sched_calls += 1;
        hw.order.push('S');
    }

    unsafe fn mock_reg(raw_ref: *mut c_void, buf: *mut u8, len: usize, dev_ctx: *mut c_void) {
        // SAFETY: `raw_ref` points to `MockHidHw`.
        let hw = unsafe { &mut *(raw_ref as *mut MockHidHw) };
        hw.reg_calls += 1;
        hw.reg_buf = buf;
        hw.reg_len = len;
        hw.reg_ctx = dev_ctx;
        hw.order.push('R');
    }

    unsafe fn mock_unsched(raw_ref: *mut c_void) {
        // SAFETY: `raw_ref` points to `MockHidHw`; `dev_for_check` is still alive until after `release`.
        let hw = unsafe { &mut *(raw_ref as *mut MockHidHw) };
        hw.unsched_calls += 1;
        hw.order.push('U');
        // SAFETY: `dev_for_check` is valid during `unschedule`.
        let (p, _) = unsafe { (*hw.dev_for_check).input_buf_ptr() };
        assert_eq!(p, hw.reg_buf as *const u8);
    }

    unsafe fn mock_close(raw_ref: *mut c_void) {
        // SAFETY: `raw_ref` points to `MockHidHw`.
        let hw = unsafe { &mut *(raw_ref as *mut MockHidHw) };
        hw.close_calls += 1;
        hw.order.push('C');
        // SAFETY: `dev_for_check` is valid during `close`.
        let (p, _) = unsafe { (*hw.dev_for_check).input_buf_ptr() };
        assert_eq!(p, hw.reg_buf as *const u8);
    }

    unsafe fn mock_release(raw_ref: *mut c_void) {
        // SAFETY: `raw_ref` points to `MockHidHw`.
        let hw = unsafe { &mut *(raw_ref as *mut MockHidHw) };
        hw.release_calls += 1;
        hw.order.push('F');
        // Buffer must STILL be allocated until AFTER unschedule + close + release complete.
        // SAFETY: `dev_for_check` is valid until `destroy` drops it after `release_dev`.
        let (b, cap) = unsafe { (*hw.dev_for_check).input_buf_ptr() };
        hw.buf_alive_at_release = !b.is_null() && std::ptr::eq(b, hw.reg_buf) && cap == hw.reg_len;
    }

    #[derive(Default)]
    struct MockRxLog {
        count: usize,
        last_slot: usize,
        last_bytes: Vec<u8>,
    }

    thread_local! {
        static MOCK_RX_LOG: RefCell<MockRxLog> = RefCell::new(MockRxLog::default());
    }

    fn mock_on_input(slot: usize, report: &[u8]) {
        MOCK_RX_LOG.with(|cell| {
            let mut log = cell.borrow_mut();
            log.count += 1;
            log.last_slot = slot;
            log.last_bytes = report.to_vec();
        });
    }

    #[test]
    fn test_iohid_report_buffer_lifetime() {
        let numbered_desc = [0x05u8, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01, 0xC0];
        let plain_desc = [0x05u8, 0x01, 0x09, 0x05, 0xA1, 0x01, 0xC0];
        assert!(desc_uses_report_ids(&numbered_desc));
        assert!(!desc_uses_report_ids(&plain_desc));

        let ds_info = HidDevInfo {
            kind: HidKind::DualSense,
            is_ble_steam: false,
            max_feature: 64,
            ..HidDevInfo::default()
        };
        let ble_info = HidDevInfo {
            kind: HidKind::Steam,
            is_ble_steam: true,
            max_feature: 64,
            ..HidDevInfo::default()
        };
        assert_eq!(
            get_report_buf_size(Some(&ds_info), HidReportType::Feature),
            64
        );
        assert_eq!(
            get_report_buf_size(Some(&ble_info), HidReportType::Feature),
            128
        );
        assert_eq!(
            normalize_name("DualSense Wireless Controller!"),
            "dualsensewirelesscontroller"
        );

        let mut hw = MockHidHw::default();
        let ops = HidBackendOps {
            open_dev: Some(mock_open),
            schedule: Some(mock_sched),
            register_input_cb: Some(mock_reg),
            unschedule: Some(mock_unsched),
            close_dev: Some(mock_close),
            release_dev: Some(mock_release),
        };
        let info = HidDevInfo {
            kind: HidKind::Steam,
            max_input: 64,
            ..HidDevInfo::default()
        };

        // SAFETY: `&mut hw` lives for the entire test and matches `ops`.
        let dev =
            unsafe { HidDevice::create_with_ops((&mut hw as *mut MockHidHw).cast(), &info, ops) }
                .expect("create_with_ops failed");
        hw.dev_for_check = dev;
        assert_eq!(hw.open_calls, 1);
        assert_eq!(hw.sched_calls, 1);
        assert_eq!(hw.reg_calls, 1);
        assert!(!hw.reg_buf.is_null());
        assert_eq!(hw.reg_len, 64);

        MOCK_RX_LOG.with(|cell| *cell.borrow_mut() = MockRxLog::default());

        // SAFETY: `dev` is exclusively owned by this test.
        unsafe {
            (*dev).set_active(Some((0, mock_on_input)));
            assert_eq!((*dev).active_slot(), Some(0));

            *hw.reg_buf = 0x01;
            *hw.reg_buf.add(1) = 0x42;
            let slice = std::slice::from_raw_parts(hw.reg_buf, 2);
            (*dev).deliver_input(slice);
        }
        MOCK_RX_LOG.with(|cell| {
            let log = cell.borrow();
            assert_eq!(log.count, 1);
            assert_eq!(log.last_slot, 0);
            assert_eq!(log.last_bytes[1], 0x42);
        });

        // Deactivate: buffer MUST stay live and registered, never freed or re-registered.
        // SAFETY: `dev` is still alive and owned by this test.
        unsafe {
            (*dev).set_active(None);
            assert_eq!((*dev).active_slot(), None);
            assert_eq!(hw.reg_calls, 1);
            assert_eq!(hw.unsched_calls, 0);
            assert_eq!(hw.close_calls, 0);
            assert_eq!(hw.release_calls, 0);
            let (p, _) = (*dev).input_buf_ptr();
            assert_eq!(p, hw.reg_buf as *const u8);

            // Simulated IOHIDLib write into registered buffer while deactivated: safe, no UAF, ignored.
            *hw.reg_buf = 0x01;
            *hw.reg_buf.add(1) = 0x99;
            let slice = std::slice::from_raw_parts(hw.reg_buf, 2);
            (*dev).deliver_input(slice);
        }
        MOCK_RX_LOG.with(|cell| {
            assert_eq!(cell.borrow().count, 1);
        });

        // Reactivate on slot 2: still same single registration.
        // SAFETY: `dev` is still alive and owned by this test.
        unsafe {
            (*dev).set_active(Some((2, mock_on_input)));
            *hw.reg_buf.add(1) = 0x77;
            let slice = std::slice::from_raw_parts(hw.reg_buf, 2);
            (*dev).deliver_input(slice);
        }
        MOCK_RX_LOG.with(|cell| {
            let log = cell.borrow();
            assert_eq!(log.count, 2);
            assert_eq!(log.last_slot, 2);
            assert_eq!(log.last_bytes[1], 0x77);
        });
        assert_eq!(hw.reg_calls, 1);

        // SAFETY: `dev` was created by `create_with_ops` and is destroyed once here.
        unsafe { HidDevice::destroy(dev) };
        assert_eq!(hw.order, "OSRUCF");
        assert!(hw.buf_alive_at_release);
    }
}
