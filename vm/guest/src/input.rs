use core::ffi::{c_char, c_int, c_void};

pub const NAME: &[u8] = b"MacNeutron VM input";
pub const ABS_RANGE: i32 = 32767;
pub const EVIOCGNAME_63: u32 = 0x803f_4506;

pub const EV_SYN: u16 = 0x00;
pub const SYN_REPORT: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;

pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;

pub const XCB_NONE: u32 = 0;
pub const XCB_CURRENT_TIME: u32 = 0;
pub const XCB_KEY_PRESS: u8 = 2;
pub const XCB_KEY_RELEASE: u8 = 3;
pub const XCB_BUTTON_PRESS: u8 = 4;
pub const XCB_BUTTON_RELEASE: u8 = 5;
pub const XCB_MOTION_NOTIFY: u8 = 6;
pub const XCB_INPUT_FOCUS_POINTER_ROOT: u8 = 1;
pub const XCB_XFIXES_CURSOR_NOTIFY: u8 = 0;
pub const XCB_XFIXES_CURSOR_NOTIFY_MASK_DISPLAY_CURSOR: u32 = 1;

pub type XcbWindow = u32;
pub type XcbTimestamp = u32;

#[repr(C)]
pub struct XcbConnection {
    _private: [u8; 0],
}

#[repr(C)]
pub struct XcbSetup {
    _private: [u8; 0],
}

#[repr(C)]
pub struct XcbGenericError {
    _private: [u8; 0],
}

#[repr(C)]
pub struct XcbExtension {
    _private: [u8; 0],
}

#[repr(C)]
pub struct XcbXfixesQueryVersionReply {
    _private: [u8; 0],
}

#[repr(C)]
pub struct XcbXfixesGetCursorImageReply {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbQueryPointerCookie {
    pub sequence: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbVoidCookie {
    pub sequence: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbXfixesQueryVersionCookie {
    pub sequence: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbXfixesGetCursorImageCookie {
    pub sequence: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbScreen {
    pub root: XcbWindow,
    pub default_colormap: u32,
    pub white_pixel: u32,
    pub black_pixel: u32,
    pub current_input_masks: u32,
    pub width_in_pixels: u16,
    pub height_in_pixels: u16,
    pub width_in_millimeters: u16,
    pub height_in_millimeters: u16,
    pub min_installed_maps: u16,
    pub max_installed_maps: u16,
    pub root_visual: u32,
    pub backing_stores: u8,
    pub save_unders: u8,
    pub root_depth: u8,
    pub allowed_depths_len: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbScreenIterator {
    pub data: *mut XcbScreen,
    pub rem: c_int,
    pub index: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbQueryPointerReply {
    pub response_type: u8,
    pub same_screen: u8,
    pub sequence: u16,
    pub length: u32,
    pub root: XcbWindow,
    pub child: XcbWindow,
    pub root_x: i16,
    pub root_y: i16,
    pub win_x: i16,
    pub win_y: i16,
    pub mask: u16,
    pub pad0: [u8; 2],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbQueryExtensionReply {
    pub response_type: u8,
    pub pad0: u8,
    pub sequence: u16,
    pub length: u32,
    pub present: u8,
    pub major_opcode: u8,
    pub first_event: u8,
    pub first_error: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct XcbGenericEvent {
    pub response_type: u8,
    pub pad0: u8,
    pub sequence: u16,
    pub pad: [u32; 7],
    pub full_sequence: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct InputEvent {
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub r#type: u16,
    pub code: u16,
    pub value: i32,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<XcbScreen>() == 40);
    assert!(offset_of!(XcbScreen, root) == 0);
    assert!(offset_of!(XcbScreen, width_in_pixels) == 20);
    assert!(offset_of!(XcbScreen, height_in_pixels) == 22);

    assert!(size_of::<XcbScreenIterator>() == 16);
    assert!(offset_of!(XcbScreenIterator, data) == 0);

    assert!(size_of::<XcbQueryPointerReply>() == 28);
    assert!(offset_of!(XcbQueryPointerReply, child) == 12);
    assert!(offset_of!(XcbQueryPointerReply, root_x) == 16);
    assert!(offset_of!(XcbQueryPointerReply, root_y) == 18);

    assert!(size_of::<XcbQueryExtensionReply>() == 12);
    assert!(offset_of!(XcbQueryExtensionReply, present) == 8);
    assert!(offset_of!(XcbQueryExtensionReply, first_event) == 10);

    assert!(size_of::<XcbGenericEvent>() == 36);
    assert!(offset_of!(XcbGenericEvent, response_type) == 0);

    assert!(size_of::<XcbQueryPointerCookie>() == 4);
    assert!(size_of::<XcbVoidCookie>() == 4);
    assert!(size_of::<XcbXfixesQueryVersionCookie>() == 4);
    assert!(size_of::<XcbXfixesGetCursorImageCookie>() == 4);
    assert!(size_of::<InputEvent>() == 24);
};

#[cfg(all(target_os = "linux", not(test)))]
mod xcb_ffi {
    use super::*;

    unsafe extern "C" {
        #[allow(non_upper_case_globals)]
        pub static xcb_xfixes_id: XcbExtension;

        pub fn xcb_connect(displayname: *const c_char, screenp: *mut c_int) -> *mut XcbConnection;
        pub fn xcb_disconnect(c: *mut XcbConnection);
        pub fn xcb_connection_has_error(c: *mut XcbConnection) -> c_int;
        pub fn xcb_get_setup(c: *mut XcbConnection) -> *const XcbSetup;
        pub fn xcb_setup_roots_iterator(r: *const XcbSetup) -> XcbScreenIterator;
        pub fn xcb_get_file_descriptor(c: *mut XcbConnection) -> c_int;
        pub fn xcb_flush(c: *mut XcbConnection) -> c_int;
        pub fn xcb_poll_for_event(c: *mut XcbConnection) -> *mut XcbGenericEvent;
        pub fn xcb_get_extension_data(
            c: *mut XcbConnection,
            ext: *const XcbExtension,
        ) -> *const XcbQueryExtensionReply;
        pub fn xcb_query_pointer(c: *mut XcbConnection, window: XcbWindow)
            -> XcbQueryPointerCookie;
        pub fn xcb_query_pointer_reply(
            c: *mut XcbConnection,
            cookie: XcbQueryPointerCookie,
            e: *mut *mut XcbGenericError,
        ) -> *mut XcbQueryPointerReply;
        pub fn xcb_set_input_focus(
            c: *mut XcbConnection,
            revert_to: u8,
            focus: XcbWindow,
            time: XcbTimestamp,
        ) -> XcbVoidCookie;

        pub fn xcb_test_fake_input(
            c: *mut XcbConnection,
            r#type: u8,
            detail: u8,
            time: u32,
            root: XcbWindow,
            root_x: i16,
            root_y: i16,
            deviceid: u8,
        ) -> XcbVoidCookie;

        pub fn xcb_xfixes_query_version(
            c: *mut XcbConnection,
            client_major_version: u32,
            client_minor_version: u32,
        ) -> XcbXfixesQueryVersionCookie;
        pub fn xcb_xfixes_query_version_reply(
            c: *mut XcbConnection,
            cookie: XcbXfixesQueryVersionCookie,
            e: *mut *mut XcbGenericError,
        ) -> *mut XcbXfixesQueryVersionReply;
        pub fn xcb_xfixes_select_cursor_input(
            c: *mut XcbConnection,
            window: XcbWindow,
            event_mask: u32,
        ) -> XcbVoidCookie;
        pub fn xcb_xfixes_get_cursor_image(c: *mut XcbConnection) -> XcbXfixesGetCursorImageCookie;
        pub fn xcb_xfixes_get_cursor_image_reply(
            c: *mut XcbConnection,
            cookie: XcbXfixesGetCursorImageCookie,
            e: *mut *mut XcbGenericError,
        ) -> *mut XcbXfixesGetCursorImageReply;
        pub fn xcb_xfixes_get_cursor_image_cursor_image(
            r: *const XcbXfixesGetCursorImageReply,
        ) -> *mut u32;
        pub fn xcb_xfixes_get_cursor_image_cursor_image_length(
            r: *const XcbXfixesGetCursorImageReply,
        ) -> c_int;
    }
}

#[cfg(not(all(target_os = "linux", not(test))))]
#[allow(dead_code)]
mod xcb_ffi {
    use super::*;

    #[allow(non_upper_case_globals)]
    pub static xcb_xfixes_id: XcbExtension = XcbExtension { _private: [] };

    pub unsafe fn xcb_connect(
        _displayname: *const c_char,
        _screenp: *mut c_int,
    ) -> *mut XcbConnection {
        core::ptr::null_mut()
    }
    pub unsafe fn xcb_disconnect(_c: *mut XcbConnection) {}
    pub unsafe fn xcb_connection_has_error(_c: *mut XcbConnection) -> c_int {
        1
    }
    pub unsafe fn xcb_get_setup(_c: *mut XcbConnection) -> *const XcbSetup {
        core::ptr::null()
    }
    pub unsafe fn xcb_setup_roots_iterator(_r: *const XcbSetup) -> XcbScreenIterator {
        XcbScreenIterator {
            data: core::ptr::null_mut(),
            rem: 0,
            index: 0,
        }
    }
    pub unsafe fn xcb_get_file_descriptor(_c: *mut XcbConnection) -> c_int {
        -1
    }
    pub unsafe fn xcb_flush(_c: *mut XcbConnection) -> c_int {
        0
    }
    pub unsafe fn xcb_poll_for_event(_c: *mut XcbConnection) -> *mut XcbGenericEvent {
        core::ptr::null_mut()
    }
    pub unsafe fn xcb_get_extension_data(
        _c: *mut XcbConnection,
        _ext: *const XcbExtension,
    ) -> *const XcbQueryExtensionReply {
        core::ptr::null()
    }
    pub unsafe fn xcb_query_pointer(
        _c: *mut XcbConnection,
        _window: XcbWindow,
    ) -> XcbQueryPointerCookie {
        XcbQueryPointerCookie { sequence: 0 }
    }
    pub unsafe fn xcb_query_pointer_reply(
        _c: *mut XcbConnection,
        _cookie: XcbQueryPointerCookie,
        _e: *mut *mut XcbGenericError,
    ) -> *mut XcbQueryPointerReply {
        core::ptr::null_mut()
    }
    pub unsafe fn xcb_set_input_focus(
        _c: *mut XcbConnection,
        _revert_to: u8,
        _focus: XcbWindow,
        _time: XcbTimestamp,
    ) -> XcbVoidCookie {
        XcbVoidCookie { sequence: 0 }
    }
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn xcb_test_fake_input(
        _c: *mut XcbConnection,
        _type: u8,
        _detail: u8,
        _time: u32,
        _root: XcbWindow,
        _root_x: i16,
        _root_y: i16,
        _deviceid: u8,
    ) -> XcbVoidCookie {
        XcbVoidCookie { sequence: 0 }
    }
    pub unsafe fn xcb_xfixes_query_version(
        _c: *mut XcbConnection,
        _client_major_version: u32,
        _client_minor_version: u32,
    ) -> XcbXfixesQueryVersionCookie {
        XcbXfixesQueryVersionCookie { sequence: 0 }
    }
    pub unsafe fn xcb_xfixes_query_version_reply(
        _c: *mut XcbConnection,
        _cookie: XcbXfixesQueryVersionCookie,
        _e: *mut *mut XcbGenericError,
    ) -> *mut XcbXfixesQueryVersionReply {
        core::ptr::null_mut()
    }
    pub unsafe fn xcb_xfixes_select_cursor_input(
        _c: *mut XcbConnection,
        _window: XcbWindow,
        _event_mask: u32,
    ) -> XcbVoidCookie {
        XcbVoidCookie { sequence: 0 }
    }
    pub unsafe fn xcb_xfixes_get_cursor_image(
        _c: *mut XcbConnection,
    ) -> XcbXfixesGetCursorImageCookie {
        XcbXfixesGetCursorImageCookie { sequence: 0 }
    }
    pub unsafe fn xcb_xfixes_get_cursor_image_reply(
        _c: *mut XcbConnection,
        _cookie: XcbXfixesGetCursorImageCookie,
        _e: *mut *mut XcbGenericError,
    ) -> *mut XcbXfixesGetCursorImageReply {
        core::ptr::null_mut()
    }
    pub unsafe fn xcb_xfixes_get_cursor_image_cursor_image(
        _r: *const XcbXfixesGetCursorImageReply,
    ) -> *mut u32 {
        core::ptr::null_mut()
    }
    pub unsafe fn xcb_xfixes_get_cursor_image_cursor_image_length(
        _r: *const XcbXfixesGetCursorImageReply,
    ) -> c_int {
        0
    }
}

pub fn button_of(code: u16) -> u8 {
    match code {
        BTN_LEFT => 1,
        BTN_MIDDLE => 2,
        BTN_RIGHT => 3,
        BTN_SIDE => 8,
        BTN_EXTRA => 9,
        _ => 0,
    }
}

pub fn wheel_button(code: u16, value: i32) -> Option<u8> {
    match code {
        REL_WHEEL => Some(if value > 0 { 4 } else { 5 }),
        REL_HWHEEL => Some(if value > 0 { 7 } else { 6 }),
        _ => None,
    }
}

pub fn scale_abs(val: i32, extent: u16) -> i32 {
    ((i64::from(val) * (i64::from(extent) - 1)) / i64::from(ABS_RANGE)) as i32
}

pub fn cursor_pixels_hidden(pixels: &[u32]) -> bool {
    pixels.iter().all(|&px| (px >> 24) == 0)
}

#[cfg(target_os = "linux")]
fn open_device() -> c_int {
    for _ in 0..60 {
        for i in 0..32 {
            let path = format!("/dev/input/event{i}\0");
            // SAFETY: `path` is NUL-terminated.
            let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY) };
            if fd < 0 {
                continue;
            }
            let mut name = [0u8; 64];
            // SAFETY: `fd` is open and `name` has 64 bytes (EVIOCGNAME_63 writes at most 63 bytes).
            let rc = unsafe { libc::ioctl(fd, EVIOCGNAME_63 as libc::Ioctl, name.as_mut_ptr()) };
            if rc >= 0 {
                let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
                if &name[..end] == NAME {
                    return fd;
                }
            }
            // SAFETY: `fd` is open.
            unsafe { libc::close(fd) };
        }
        // SAFETY: standard POSIX sleep.
        unsafe { libc::sleep(1) };
    }
    -1
}

#[cfg(not(target_os = "linux"))]
fn open_device() -> c_int {
    -1
}

unsafe fn open_display(display: *const c_char) -> *mut XcbConnection {
    for _ in 0..60 {
        // SAFETY: `display` is either null or a NUL-terminated C string.
        let c = unsafe { xcb_ffi::xcb_connect(display, core::ptr::null_mut()) };
        // SAFETY: `xcb_connect` returns a valid `XcbConnection` pointer (or null on non-Linux stub).
        if !c.is_null() && unsafe { xcb_ffi::xcb_connection_has_error(c) } == 0 {
            return c;
        }
        if !c.is_null() {
            // SAFETY: `c` was returned by `xcb_connect`.
            unsafe { xcb_ffi::xcb_disconnect(c) };
        }
        // SAFETY: standard POSIX sleep.
        unsafe { libc::sleep(1) };
    }
    core::ptr::null_mut()
}

unsafe fn focus_under_pointer(c: *mut XcbConnection, root: XcbWindow, focused: &mut XcbWindow) {
    // SAFETY: `c` is a connected XCB connection.
    let p = unsafe {
        xcb_ffi::xcb_query_pointer_reply(
            c,
            xcb_ffi::xcb_query_pointer(c, root),
            core::ptr::null_mut(),
        )
    };
    if !p.is_null() {
        // SAFETY: `p` is non-null reply from `xcb_query_pointer_reply`.
        let child = unsafe { (*p).child };
        if child != XCB_NONE && child != *focused {
            // SAFETY: `c` is valid and `child` is an existing window.
            unsafe {
                xcb_ffi::xcb_set_input_focus(
                    c,
                    XCB_INPUT_FOCUS_POINTER_ROOT,
                    child,
                    XCB_CURRENT_TIME,
                );
            }
            *focused = child;
        }
    }
    // SAFETY: `p` was allocated by `xcb_query_pointer_reply` (or is null).
    unsafe { libc::free(p.cast::<c_void>()) };
}

unsafe fn cursor_hidden(c: *mut XcbConnection) -> bool {
    // SAFETY: `c` is a connected XCB connection.
    let r = unsafe {
        xcb_ffi::xcb_xfixes_get_cursor_image_reply(
            c,
            xcb_ffi::xcb_xfixes_get_cursor_image(c),
            core::ptr::null_mut(),
        )
    };
    if r.is_null() {
        return false;
    }
    // SAFETY: `r` is non-null reply from `xcb_xfixes_get_cursor_image_reply`.
    let px = unsafe { xcb_ffi::xcb_xfixes_get_cursor_image_cursor_image(r) };
    // SAFETY: `r` is non-null reply.
    let n = unsafe { xcb_ffi::xcb_xfixes_get_cursor_image_cursor_image_length(r) };
    let hidden = if n <= 0 || px.is_null() {
        true
    } else {
        // SAFETY: `px` points to `n` `u32` ARGB pixels inside reply `r`.
        let pixels = unsafe { core::slice::from_raw_parts(px, n as usize) };
        cursor_pixels_hidden(pixels)
    };
    // SAFETY: `r` was allocated by `xcb_xfixes_get_cursor_image_reply`.
    unsafe { libc::free(r.cast::<c_void>()) };
    hidden
}

unsafe fn tell_capture(file: *const c_char, hidden: bool, told: &mut i32) {
    let hidden_i = i32::from(hidden);
    if file.is_null() || hidden_i == *told {
        return;
    }
    *told = hidden_i;
    if hidden {
        // SAFETY: `file` is a valid NUL-terminated C string path.
        let fd = unsafe { libc::open(file, libc::O_WRONLY | libc::O_CREAT, 0o644) };
        if fd >= 0 {
            // SAFETY: `fd` is open.
            unsafe { libc::close(fd) };
        }
    } else {
        // SAFETY: `file` is a valid NUL-terminated C string path.
        unsafe { libc::unlink(file) };
    }
    eprintln!(
        "mn-input: the cursor is {}",
        if hidden {
            "hidden: capture"
        } else {
            "shown: no capture"
        }
    );
}

#[allow(clippy::useless_conversion)]
fn now_ms() -> i64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `t` is a valid mutable `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut t) };
    i64::from(t.tv_sec) * 1000 + i64::from(t.tv_nsec) / 1_000_000
}

fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub unsafe fn mn_input_main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    let fd = open_device();
    if fd < 0 {
        eprintln!("mn-input: no {} device", String::from_utf8_lossy(NAME));
        return 1;
    }

    let display = if argc > 1 && !argv.is_null() {
        // SAFETY: `argc > 1` guarantees `argv.add(1)` is within `argv`.
        unsafe { *argv.add(1) }
    } else {
        core::ptr::null()
    };
    // SAFETY: `display` is null or a valid C string from `argv`.
    let c = unsafe { open_display(display) };
    if c.is_null() {
        eprintln!("mn-input: no X display");
        // SAFETY: `fd` is open.
        unsafe { libc::close(fd) };
        return 1;
    }

    // SAFETY: `c` is a valid connected XCB connection.
    let s = unsafe { xcb_ffi::xcb_setup_roots_iterator(xcb_ffi::xcb_get_setup(c)).data };
    // SAFETY: connected XCB setup always has at least one root screen.
    let (root, width_px, height_px) =
        unsafe { ((*s).root, (*s).width_in_pixels, (*s).height_in_pixels) };
    eprintln!(
        "mn-input: replaying {} into a {}x{} screen",
        String::from_utf8_lossy(NAME),
        width_px,
        height_px
    );

    let capture = if argc > 2 && !argv.is_null() {
        // SAFETY: `argc > 2` guarantees `argv.add(2)` is within `argv`.
        unsafe { *argv.add(2) }
    } else {
        core::ptr::null()
    };
    let mut notify: i32 = -1;
    let mut told: i32 = 0;

    if !capture.is_null() {
        // SAFETY: `capture` is a valid C string from `argv`.
        unsafe { libc::unlink(capture) };
        // SAFETY: `c` and static `xcb_xfixes_id` are valid.
        let x = unsafe { xcb_ffi::xcb_get_extension_data(c, &raw const xcb_ffi::xcb_xfixes_id) };
        // SAFETY: `x` is valid when non-null.
        let v = if !x.is_null() && unsafe { (*x).present } != 0 {
            // SAFETY: `c` is a valid XCB connection.
            unsafe {
                xcb_ffi::xcb_xfixes_query_version_reply(
                    c,
                    xcb_ffi::xcb_xfixes_query_version(c, 4, 0),
                    core::ptr::null_mut(),
                )
            }
        } else {
            core::ptr::null_mut()
        };
        if !v.is_null() {
            // SAFETY: `x` was checked non-null above.
            notify = i32::from(unsafe { (*x).first_event }) + i32::from(XCB_XFIXES_CURSOR_NOTIFY);
            // SAFETY: `c` and `root` are valid.
            unsafe {
                xcb_ffi::xcb_xfixes_select_cursor_input(
                    c,
                    root,
                    XCB_XFIXES_CURSOR_NOTIFY_MASK_DISPLAY_CURSOR,
                );
                tell_capture(capture, cursor_hidden(c), &mut told);
                xcb_ffi::xcb_flush(c);
            }
        } else {
            eprintln!("mn-input: no XFixes: the host captures the mouse only on Control+Option");
        }
        // SAFETY: `v` was allocated by `xcb_xfixes_query_version_reply` (or is null).
        unsafe { libc::free(v.cast::<c_void>()) };
    }

    let mut ax: i32 = -1;
    let mut ay: i32 = -1;
    let mut dx: i32 = 0;
    let mut dy: i32 = 0;
    let mut abs_moved = false;
    let mut pressed = false;
    let mut focused: XcbWindow = XCB_NONE;
    let mut focus_checked: i64 = 0;

    loop {
        loop {
            // SAFETY: `c` is a valid XCB connection.
            let xe = unsafe { xcb_ffi::xcb_poll_for_event(c) };
            if xe.is_null() {
                break;
            }
            // SAFETY: `xe` is non-null event returned by `xcb_poll_for_event`.
            let resp_type = unsafe { (*xe).response_type };
            if i32::from(resp_type & 0x7f) == notify {
                // SAFETY: `capture` and `c` are valid.
                unsafe { tell_capture(capture, cursor_hidden(c), &mut told) };
            }
            // SAFETY: `xe` was allocated by `xcb_poll_for_event`.
            unsafe { libc::free(xe.cast::<c_void>()) };
        }

        let mut w = [
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                // SAFETY: `c` is a valid XCB connection.
                fd: unsafe { xcb_ffi::xcb_get_file_descriptor(c) },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `w` holds 2 valid `pollfd` entries.
        if unsafe { libc::poll(w.as_mut_ptr(), 2, -1) } < 0 && last_errno() != libc::EINTR {
            break;
        }
        if (w[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) == 0 {
            // SAFETY: `c` is a valid XCB connection.
            if unsafe { xcb_ffi::xcb_connection_has_error(c) } != 0 {
                eprintln!("mn-input: the X display went away");
                return 1;
            }
            continue;
        }

        let mut ev = [InputEvent::default(); 64];
        // SAFETY: `fd` is open and `ev` is a writable 64-element buffer.
        let n = unsafe { libc::read(fd, ev.as_mut_ptr().cast(), core::mem::size_of_val(&ev)) };
        if n < 0 && last_errno() == libc::EINTR {
            continue;
        }
        if n <= 0 {
            break;
        }

        let count = (n as usize) / core::mem::size_of::<InputEvent>();
        for e in &ev[..count] {
            if e.r#type == EV_KEY {
                if e.value == 2 {
                    continue;
                }
                let b = button_of(e.code);
                let ev_type = if b != 0 {
                    if e.value != 0 {
                        XCB_BUTTON_PRESS
                    } else {
                        XCB_BUTTON_RELEASE
                    }
                } else if e.value != 0 {
                    XCB_KEY_PRESS
                } else {
                    XCB_KEY_RELEASE
                };
                if b != 0 && e.value != 0 {
                    pressed = true;
                }
                if b != 0 || u32::from(e.code) + 8 < 256 {
                    let detail = if b != 0 { b } else { (e.code + 8) as u8 };
                    // SAFETY: `c` and `root` are valid.
                    unsafe {
                        xcb_ffi::xcb_test_fake_input(
                            c,
                            ev_type,
                            detail,
                            XCB_CURRENT_TIME,
                            root,
                            0,
                            0,
                            0,
                        );
                    }
                }
            } else if e.r#type == EV_REL {
                if e.code == REL_X {
                    dx += e.value;
                } else if e.code == REL_Y {
                    dy += e.value;
                } else if let Some(b) = wheel_button(e.code, e.value) {
                    for _ in 0..e.value.unsigned_abs() {
                        // SAFETY: `c` and `root` are valid.
                        unsafe {
                            xcb_ffi::xcb_test_fake_input(
                                c,
                                XCB_BUTTON_PRESS,
                                b,
                                XCB_CURRENT_TIME,
                                root,
                                0,
                                0,
                                0,
                            );
                            xcb_ffi::xcb_test_fake_input(
                                c,
                                XCB_BUTTON_RELEASE,
                                b,
                                XCB_CURRENT_TIME,
                                root,
                                0,
                                0,
                                0,
                            );
                        }
                    }
                }
            } else if e.r#type == EV_ABS {
                if e.code == ABS_X {
                    ax = e.value;
                    abs_moved = true;
                } else if e.code == ABS_Y {
                    ay = e.value;
                    abs_moved = true;
                }
            } else if e.r#type == EV_SYN && e.code == SYN_REPORT {
                if abs_moved && ax >= 0 && ay >= 0 {
                    let tx = scale_abs(ax, width_px);
                    let ty = scale_abs(ay, height_px);
                    // SAFETY: `c` and `root` are valid.
                    let p = unsafe {
                        xcb_ffi::xcb_query_pointer_reply(
                            c,
                            xcb_ffi::xcb_query_pointer(c, root),
                            core::ptr::null_mut(),
                        )
                    };
                    if !p.is_null() {
                        // SAFETY: `p` is non-null reply.
                        let (rx, ry) = unsafe { ((*p).root_x, (*p).root_y) };
                        dx += tx - i32::from(rx);
                        dy += ty - i32::from(ry);
                    } else {
                        // SAFETY: `c` and `root` are valid.
                        unsafe {
                            xcb_ffi::xcb_test_fake_input(
                                c,
                                XCB_MOTION_NOTIFY,
                                0,
                                XCB_CURRENT_TIME,
                                root,
                                tx as i16,
                                ty as i16,
                                0,
                            );
                        }
                    }
                    // SAFETY: `p` was allocated by `xcb_query_pointer_reply` (or is null).
                    unsafe { libc::free(p.cast::<c_void>()) };
                }
                if dx != 0 || dy != 0 {
                    // SAFETY: `c` is valid.
                    unsafe {
                        xcb_ffi::xcb_test_fake_input(
                            c,
                            XCB_MOTION_NOTIFY,
                            1,
                            XCB_CURRENT_TIME,
                            XCB_NONE,
                            dx as i16,
                            dy as i16,
                            0,
                        );
                    }
                }
                if pressed || ((abs_moved || dx != 0 || dy != 0) && now_ms() - focus_checked >= 250)
                {
                    // SAFETY: `c` and `root` are valid.
                    unsafe { focus_under_pointer(c, root, &mut focused) };
                    focus_checked = now_ms();
                }
                abs_moved = false;
                dx = 0;
                dy = 0;
                pressed = false;
                // SAFETY: `c` is valid.
                unsafe { xcb_ffi::xcb_flush(c) };
            }
        }

        // SAFETY: `c` is valid.
        if unsafe { xcb_ffi::xcb_connection_has_error(c) } != 0 {
            eprintln!("mn-input: the X display went away");
            return 1;
        }
    }

    eprintln!("mn-input: the device went away");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_mapping() {
        assert_eq!(button_of(BTN_LEFT), 1);
        assert_eq!(button_of(BTN_MIDDLE), 2);
        assert_eq!(button_of(BTN_RIGHT), 3);
        assert_eq!(button_of(BTN_SIDE), 8);
        assert_eq!(button_of(BTN_EXTRA), 9);
        assert_eq!(button_of(0), 0);
        assert_eq!(button_of(30), 0);
    }

    #[test]
    fn wheel_mapping() {
        assert_eq!(wheel_button(REL_WHEEL, 1), Some(4));
        assert_eq!(wheel_button(REL_WHEEL, -1), Some(5));
        assert_eq!(wheel_button(REL_HWHEEL, 1), Some(7));
        assert_eq!(wheel_button(REL_HWHEEL, -2), Some(6));
        assert_eq!(wheel_button(REL_X, 1), None);
    }

    #[test]
    fn abs_scaling() {
        assert_eq!(scale_abs(0, 1920), 0);
        assert_eq!(scale_abs(ABS_RANGE, 1920), 1919);
        assert_eq!(scale_abs(ABS_RANGE, 1080), 1079);
        assert_eq!(scale_abs(ABS_RANGE / 2, 1920), 959);
    }

    #[test]
    fn cursor_visibility() {
        assert!(cursor_pixels_hidden(&[]));
        assert!(cursor_pixels_hidden(&[
            0x0000_0000,
            0x00ff_ffff,
            0x0012_3456
        ]));
        assert!(!cursor_pixels_hidden(&[0x0000_0000, 0x0100_0000]));
        assert!(!cursor_pixels_hidden(&[0xffff_ffff]));
    }
}
