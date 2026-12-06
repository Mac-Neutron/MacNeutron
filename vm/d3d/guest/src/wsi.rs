//! Win32 monitor and window WSI helpers (`wsi/wsi_{monitor,window}.hpp`).

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

pub const CCHDEVICENAME: usize = 32;
pub const CCHFORMNAME: usize = 32;

pub const DM_BITSPERPEL: u32 = 0x0004_0000;
pub const DM_PELSWIDTH: u32 = 0x0008_0000;
pub const DM_PELSHEIGHT: u32 = 0x0010_0000;
pub const DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;
pub const DM_INTERLACED: u32 = 0x0000_0002;

pub const WS_VISIBLE: i32 = 0x1000_0000;
pub const WS_OVERLAPPEDWINDOW: i32 = 0x00CF_0000;
pub const WS_EX_TOPMOST: i32 = 0x0000_0008;
pub const WS_EX_OVERLAPPEDWINDOW: i32 = 0x0000_0300;

pub const SWP_NOSIZE: u32 = 0x0001;
pub const SWP_NOMOVE: u32 = 0x0002;
pub const SWP_NOACTIVATE: u32 = 0x0010;
pub const SWP_FRAMECHANGED: u32 = 0x0020;
pub const SWP_SHOWWINDOW: u32 = 0x0040;

#[cfg(windows)]
const GWL_STYLE: i32 = -16;
#[cfg(windows)]
const GWL_EXSTYLE: i32 = -20;
#[cfg(windows)]
const CDS_FULLSCREEN: u32 = 0x0000_0004;
#[cfg(windows)]
const DISP_CHANGE_SUCCESSFUL: i32 = 0;
#[cfg(windows)]
const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;
#[cfg(windows)]
const ENUM_REGISTRY_SETTINGS: u32 = u32::MAX - 1;
#[cfg(windows)]
const MONITOR_DEFAULTTOPRIMARY: u32 = 0x0000_0001;
#[cfg(windows)]
const SW_MINIMIZE: i32 = 6;
#[cfg(windows)]
const D3DKMT_ESCAPE_SET_PRESENT_RECT_WINE: u32 = 0x8000_0001;

/// C-ABI equivalent of Win32 `RECT`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WsiRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WsiRect {
    /// Width of the rectangle in pixels (`right - left`).
    #[must_use]
    pub const fn width(self) -> u32 {
        self.right.wrapping_sub(self.left).cast_unsigned()
    }

    /// Height of the rectangle in pixels (`bottom - top`).
    #[must_use]
    pub const fn height(self) -> u32 {
        self.bottom.wrapping_sub(self.top).cast_unsigned()
    }
}

/// Rational refresh rate (`dxmt::wsi::WsiRational`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WsiRational {
    pub numerator: u32,
    pub denominator: u32,
}

/// C-ABI display mode using `u8` for `interlaced` instead of C++ `bool`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WsiModeC {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: WsiRational,
    pub bits_per_pixel: u32,
    pub interlaced: u8,
}

/// Saved Win32 window state (`dxmt::wsi::DXMTWindowState`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DxmtWindowState {
    pub style: i32,
    pub exstyle: i32,
    pub rect: WsiRect,
}

/// C-ABI equivalent of Win32 `POINT`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// C-ABI equivalent of Win32 `MONITORINFOEXW`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorInfoExW {
    pub cb_size: u32,
    pub rc_monitor: WsiRect,
    pub rc_work: WsiRect,
    pub dw_flags: u32,
    pub sz_device: [u16; CCHDEVICENAME],
}

impl Default for MonitorInfoExW {
    fn default() -> Self {
        Self {
            cb_size: size_of::<Self>() as u32,
            rc_monitor: WsiRect::default(),
            rc_work: WsiRect::default(),
            dw_flags: 0,
            sz_device: [0; CCHDEVICENAME],
        }
    }
}

/// C-ABI equivalent of Win32 `DEVMODEW`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevModeW {
    pub dm_device_name: [u16; CCHDEVICENAME],
    pub dm_spec_version: u16,
    pub dm_driver_version: u16,
    pub dm_size: u16,
    pub dm_driver_extra: u16,
    pub dm_fields: u32,
    pub dm_union1: [u32; 4],
    pub dm_color: i16,
    pub dm_duplex: i16,
    pub dm_y_resolution: i16,
    pub dm_tt_option: i16,
    pub dm_collate: i16,
    pub dm_form_name: [u16; CCHFORMNAME],
    pub dm_log_pixels: u16,
    pub dm_bits_per_pel: u32,
    pub dm_pels_width: u32,
    pub dm_pels_height: u32,
    pub dm_display_flags: u32,
    pub dm_display_frequency: u32,
    pub dm_icm_method: u32,
    pub dm_icm_intent: u32,
    pub dm_media_type: u32,
    pub dm_dither_type: u32,
    pub dm_reserved1: u32,
    pub dm_reserved2: u32,
    pub dm_panning_width: u32,
    pub dm_panning_height: u32,
}

impl Default for DevModeW {
    fn default() -> Self {
        Self {
            dm_device_name: [0; CCHDEVICENAME],
            dm_spec_version: 0,
            dm_driver_version: 0,
            dm_size: size_of::<Self>() as u16,
            dm_driver_extra: 0,
            dm_fields: 0,
            dm_union1: [0; 4],
            dm_color: 0,
            dm_duplex: 0,
            dm_y_resolution: 0,
            dm_tt_option: 0,
            dm_collate: 0,
            dm_form_name: [0; CCHFORMNAME],
            dm_log_pixels: 0,
            dm_bits_per_pel: 0,
            dm_pels_width: 0,
            dm_pels_height: 0,
            dm_display_flags: 0,
            dm_display_frequency: 0,
            dm_icm_method: 0,
            dm_icm_intent: 0,
            dm_media_type: 0,
            dm_dither_type: 0,
            dm_reserved1: 0,
            dm_reserved2: 0,
            dm_panning_width: 0,
            dm_panning_height: 0,
        }
    }
}

impl DevModeW {
    /// Converts this Win32 `DEVMODEW` into a [`WsiModeC`].
    #[must_use]
    pub const fn to_wsi_mode(&self) -> WsiModeC {
        WsiModeC {
            width: self.dm_pels_width,
            height: self.dm_pels_height,
            refresh_rate: WsiRational {
                numerator: self.dm_display_frequency.saturating_mul(1000),
                denominator: 1000,
            },
            bits_per_pixel: self.dm_bits_per_pel,
            interlaced: if (self.dm_display_flags & DM_INTERLACED) != 0 {
                1
            } else {
                0
            },
        }
    }

    /// Builds a `DEVMODEW` configured to apply `mode`.
    #[must_use]
    pub fn from_wsi_mode(mode: &WsiModeC) -> Self {
        let mut dev = Self {
            dm_fields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL,
            dm_pels_width: mode.width,
            dm_pels_height: mode.height,
            dm_bits_per_pel: mode.bits_per_pixel,
            ..Self::default()
        };
        if mode.refresh_rate.numerator != 0 && mode.refresh_rate.denominator != 0 {
            dev.dm_fields |= DM_DISPLAYFREQUENCY;
            dev.dm_display_frequency = mode.refresh_rate.numerator / mode.refresh_rate.denominator;
        }
        dev
    }
}

/// C-ABI equivalent of DXMT's `D3DKMT_ESCAPE`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3dkmtEscape {
    pub h_adapter: u32,
    pub h_device: u32,
    pub escape_type: u32,
    pub flags: u32,
    pub p_private_driver_data: *mut c_void,
    pub private_driver_data_size: u32,
    pub h_context: u32,
}

impl Default for D3dkmtEscape {
    fn default() -> Self {
        Self {
            h_adapter: 0,
            h_device: 0,
            escape_type: 0,
            flags: 0,
            p_private_driver_data: core::ptr::null_mut(),
            private_driver_data_size: 0,
            h_context: 0,
        }
    }
}

const _: () = {
    assert!(size_of::<WsiRect>() == 16);
    assert!(size_of::<WsiRational>() == 8);
    assert!(size_of::<WsiModeC>() == 24);
    assert!(size_of::<DxmtWindowState>() == 24);
    assert!(size_of::<Point>() == 8);
    assert!(size_of::<MonitorInfoExW>() == 104);
    assert!(offset_of!(MonitorInfoExW, sz_device) == 40);
    assert!(size_of::<DevModeW>() == 220);
    assert!(offset_of!(DevModeW, dm_size) == 68);
    assert!(offset_of!(DevModeW, dm_fields) == 72);
    assert!(offset_of!(DevModeW, dm_bits_per_pel) == 168);
    assert!(offset_of!(DevModeW, dm_pels_width) == 172);
    assert!(offset_of!(DevModeW, dm_pels_height) == 176);
    assert!(offset_of!(DevModeW, dm_display_flags) == 180);
    assert!(offset_of!(DevModeW, dm_display_frequency) == 184);
    assert!(size_of::<D3dkmtEscape>() == 24 + size_of::<*mut c_void>());
};

/// Returns `true` if `cur` already matches `target` on all requested mode fields.
#[must_use]
pub const fn display_modes_equal(cur: &DevModeW, target: &DevModeW) -> bool {
    let mut eq = cur.dm_pels_width == target.dm_pels_width
        && cur.dm_pels_height == target.dm_pels_height
        && cur.dm_bits_per_pel == target.dm_bits_per_pel;
    if (target.dm_fields & DM_DISPLAYFREQUENCY) != 0 {
        eq &= cur.dm_display_frequency == target.dm_display_frequency;
    }
    eq
}

/// Returns `true` if `cur` already matches the registry mode `reg`.
#[must_use]
pub const fn display_mode_matches_registry(cur: &DevModeW, reg: &DevModeW) -> bool {
    if cur.dm_pels_width != reg.dm_pels_width
        || cur.dm_pels_height != reg.dm_pels_height
        || cur.dm_bits_per_pel != reg.dm_bits_per_pel
    {
        return false;
    }
    if (cur.dm_fields & reg.dm_fields & DM_DISPLAYFREQUENCY) != 0
        && cur.dm_display_frequency != reg.dm_display_frequency
    {
        return false;
    }
    true
}

/// Strips overlapped window decoration flags for fullscreen mode.
#[must_use]
pub const fn fullscreen_styles(style: i32, exstyle: i32) -> (i32, i32) {
    (
        style & !WS_OVERLAPPEDWINDOW,
        exstyle & !WS_EX_OVERLAPPEDWINDOW,
    )
}

/// Returns `true` if the current window styles were not altered by the app since entering fullscreen.
#[must_use]
pub const fn should_restore_styles(
    cur_style: i32,
    cur_exstyle: i32,
    saved_style: i32,
    saved_exstyle: i32,
) -> bool {
    (cur_style & !WS_VISIBLE) == (saved_style & !(WS_VISIBLE | WS_OVERLAPPEDWINDOW))
        && (cur_exstyle & !WS_EX_TOPMOST)
            == (saved_exstyle & !(WS_EX_TOPMOST | WS_EX_OVERLAPPEDWINDOW))
}

/// Computes `SetWindowPos` flags for leaving fullscreen mode.
#[must_use]
pub const fn leave_fullscreen_flags(restore_coordinates: bool) -> u32 {
    let base = SWP_FRAMECHANGED | SWP_NOACTIVATE;
    if restore_coordinates {
        base
    } else {
        base | SWP_NOSIZE | SWP_NOMOVE
    }
}

#[cfg(windows)]
mod win32 {
    use super::*;
    use core::ptr;

    type MonitorEnumProc = unsafe extern "system" fn(
        hmon: *mut c_void,
        hdc: *mut c_void,
        rect: *mut WsiRect,
        lp: isize,
    ) -> i32;

    #[link(name = "user32")]
    extern "system" {
        fn MonitorFromPoint(pt: Point, dw_flags: u32) -> *mut c_void;
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            lprc_clip: *const WsiRect,
            lpfn_enum: MonitorEnumProc,
            dw_data: isize,
        ) -> i32;
        fn GetMonitorInfoW(h_monitor: *mut c_void, lpmi: *mut MonitorInfoExW) -> i32;
        fn EnumDisplaySettingsW(
            lpsz_device_name: *const u16,
            i_mode_num: u32,
            lp_dev_mode: *mut DevModeW,
        ) -> i32;
        fn EnumDisplaySettingsExW(
            lpsz_device_name: *const u16,
            i_mode_num: u32,
            lp_dev_mode: *mut DevModeW,
            dw_flags: u32,
        ) -> i32;
        fn ChangeDisplaySettingsExW(
            lpsz_device_name: *const u16,
            lp_dev_mode: *const DevModeW,
            hwnd: *mut c_void,
            dw_flags: u32,
            l_param: *mut c_void,
        ) -> i32;
        fn GetClientRect(hwnd: *mut c_void, lp_rect: *mut WsiRect) -> i32;
        fn GetWindowRect(hwnd: *mut c_void, lp_rect: *mut WsiRect) -> i32;
        fn SetRect(lprc: *mut WsiRect, x_left: i32, y_top: i32, x_right: i32, y_bottom: i32)
            -> i32;
        fn AdjustWindowRectEx(
            lp_rect: *mut WsiRect,
            dw_style: u32,
            b_menu: i32,
            dw_ex_style: u32,
        ) -> i32;
        fn OffsetRect(lprc: *mut WsiRect, dx: i32, dy: i32) -> i32;
        fn MoveWindow(
            hwnd: *mut c_void,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            b_repaint: i32,
        ) -> i32;
        fn GetWindowLongW(hwnd: *mut c_void, n_index: i32) -> i32;
        fn SetWindowLongW(hwnd: *mut c_void, n_index: i32, dw_new_long: i32) -> i32;
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn IsWindow(hwnd: *mut c_void) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn ShowWindowAsync(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn D3DKMTEscape(desc: *const D3dkmtEscape) -> i32;
    }

    #[repr(C)]
    struct MonitorEnumInfo {
        index: u32,
        monitor: *mut c_void,
    }

    #[inline]
    fn hwnd_topmost() -> *mut c_void {
        ptr::without_provenance_mut(usize::MAX)
    }

    #[inline]
    fn hwnd_notopmost() -> *mut c_void {
        ptr::without_provenance_mut(usize::MAX - 1)
    }

    #[inline]
    fn handle_to_ulong(window: *mut c_void) -> u32 {
        #[cfg(target_pointer_width = "64")]
        {
            u32::try_from(window.addr() & 0xffff_ffff).unwrap_or(0)
        }
        #[cfg(target_pointer_width = "32")]
        {
            u32::try_from(window.addr()).unwrap_or(0)
        }
    }

    fn query_monitor_info(monitor: *mut c_void, context: &str) -> Option<MonitorInfoExW> {
        let mut info = MonitorInfoExW::default();
        // SAFETY: [Category 8 — FFI] `info` is stack-allocated with `cb_size` set to `size_of::<MonitorInfoExW>()`.
        let ok = unsafe { GetMonitorInfoW(monitor, &raw mut info) };
        if ok == 0 {
            eprintln!("mn-d3d: wsi: {context}");
            return None;
        }
        Some(info)
    }

    fn send_present_rect_escape(window: *mut c_void, rect: &mut WsiRect) {
        let escape = D3dkmtEscape {
            escape_type: D3DKMT_ESCAPE_SET_PRESENT_RECT_WINE,
            p_private_driver_data: ptr::from_mut(rect).cast::<c_void>(),
            private_driver_data_size: size_of::<WsiRect>() as u32,
            h_context: handle_to_ulong(window),
            ..D3dkmtEscape::default()
        };
        // SAFETY: [Category 8 — FFI] `escape` points to valid `rect` for the duration of the synchronous call.
        unsafe {
            let _ = D3DKMTEscape(&raw const escape);
        }
    }

    unsafe extern "system" fn monitor_enum_proc(
        hmon: *mut c_void,
        _hdc: *mut c_void,
        _rect: *mut WsiRect,
        lp: isize,
    ) -> i32 {
        let info_ptr = ptr::with_exposed_provenance_mut::<MonitorEnumInfo>(lp.cast_unsigned());
        // SAFETY: [Category 3/11 — Dereference] `lp` is `&mut MonitorEnumInfo` passed through `EnumDisplayMonitors`.
        let Some(data) = (unsafe { info_ptr.as_mut() }) else {
            return 0;
        };
        if data.index != 0 {
            data.index -= 1;
            return 1;
        }
        data.monitor = hmon;
        0
    }

    fn retrieve_display_mode(
        monitor: *mut c_void,
        mode_number: u32,
        mode_out: *mut WsiModeC,
    ) -> bool {
        // SAFETY: [Category 3/6 — Dereference] Caller guarantees `mode_out` is aligned and writable if non-null.
        let Some(dst) = (unsafe { mode_out.as_mut() }) else {
            return false;
        };
        let Some(info) = query_monitor_info(
            monitor,
            "Win32 WSI: retrieveDisplayMode: Failed to query monitor info",
        ) else {
            return false;
        };
        let mut dev_mode = DevModeW::default();
        // SAFETY: [Category 8 — FFI] `info.sz_device` is NUL-terminated and `dev_mode.dm_size` is initialized.
        let ok = unsafe {
            EnumDisplaySettingsW(info.sz_device.as_ptr(), mode_number, &raw mut dev_mode)
        };
        if ok == 0 {
            return false;
        }
        *dst = dev_mode.to_wsi_mode();
        true
    }

    fn set_monitor_display_mode(monitor: *mut c_void, mode: &mut DevModeW) -> bool {
        let Some(info) = query_monitor_info(monitor, "Failed to query monitor info") else {
            return false;
        };
        let mut cur_mode = DevModeW::default();
        // SAFETY: [Category 8 — FFI] `info.sz_device` is NUL-terminated and `cur_mode.dm_size` is initialized.
        let has_cur = unsafe {
            EnumDisplaySettingsW(
                info.sz_device.as_ptr(),
                ENUM_CURRENT_SETTINGS,
                &raw mut cur_mode,
            )
        };
        if has_cur != 0 && display_modes_equal(&cur_mode, mode) {
            return true;
        }
        // SAFETY: [Category 8 — FFI] `info.sz_device` and `mode` are valid for `ChangeDisplaySettingsExW`.
        let mut status = unsafe {
            ChangeDisplaySettingsExW(
                info.sz_device.as_ptr(),
                ptr::from_ref(mode),
                ptr::null_mut(),
                CDS_FULLSCREEN,
                ptr::null_mut(),
            )
        };
        if status != DISP_CHANGE_SUCCESSFUL {
            mode.dm_fields &= !DM_DISPLAYFREQUENCY;
            // SAFETY: [Category 8 — FFI] Retry without `DM_DISPLAYFREQUENCY` using the same valid buffers.
            status = unsafe {
                ChangeDisplaySettingsExW(
                    info.sz_device.as_ptr(),
                    ptr::from_ref(mode),
                    ptr::null_mut(),
                    CDS_FULLSCREEN,
                    ptr::null_mut(),
                )
            };
        }
        status == DISP_CHANGE_SUCCESSFUL
    }

    /// Returns the primary monitor `HMONITOR`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mn_wsi_get_default_monitor() -> *mut c_void {
        // SAFETY: [Category 8 — FFI] `MonitorFromPoint` takes a value `POINT` and flag constant.
        unsafe { MonitorFromPoint(Point::default(), MONITOR_DEFAULTTOPRIMARY) }
    }

    /// Enumerates monitors and returns the `HMONITOR` at `index`, or null.
    #[unsafe(no_mangle)]
    pub extern "C" fn mn_wsi_enum_monitors(index: u32) -> *mut c_void {
        let mut info = MonitorEnumInfo {
            index,
            monitor: ptr::null_mut(),
        };
        let lp = (&raw mut info).expose_provenance().cast_signed();
        // SAFETY: [Category 8/11 — FFI] `info` stays alive on stack for synchronous `EnumDisplayMonitors`.
        unsafe {
            EnumDisplayMonitors(ptr::null_mut(), ptr::null(), monitor_enum_proc, lp);
        }
        info.monitor
    }

    /// Writes the 32-wchar GDI device name of `monitor` into `name`.
    ///
    /// # Safety
    /// If `name` is non-null, it must be writable for 32 `u16` elements.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_display_name(monitor: *mut c_void, name: *mut u16) -> u8 {
        if name.is_null() {
            return 0;
        }
        let Some(info) = query_monitor_info(
            monitor,
            "Win32 WSI: getDisplayName: Failed to query monitor info",
        ) else {
            return 0;
        };
        // SAFETY: [Category 3/10 — Copy] Caller guarantees `name` is writable for `CCHDEVICENAME` `u16`s.
        unsafe {
            ptr::copy_nonoverlapping(info.sz_device.as_ptr(), name, CCHDEVICENAME);
        }
        1
    }

    /// Writes the desktop coordinates of `monitor` into `rect`.
    ///
    /// # Safety
    /// If `rect` is non-null, it must be aligned and writable for `WsiRect`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_desktop_coordinates(
        monitor: *mut c_void,
        rect: *mut WsiRect,
    ) -> u8 {
        // SAFETY: [Category 3/6 — Dereference] Caller guarantees `rect` is aligned and writable if non-null.
        let Some(dst) = (unsafe { rect.as_mut() }) else {
            return 0;
        };
        let Some(info) = query_monitor_info(
            monitor,
            "Win32 WSI: getDisplayName: Failed to query monitor info",
        ) else {
            return 0;
        };
        *dst = info.rc_monitor;
        1
    }

    /// Retrieves display mode `mode_number` for `monitor`.
    ///
    /// # Safety
    /// If `mode` is non-null, it must be aligned and writable for `WsiModeC`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_display_mode(
        monitor: *mut c_void,
        mode_number: u32,
        mode: *mut WsiModeC,
    ) -> u8 {
        u8::from(retrieve_display_mode(monitor, mode_number, mode))
    }

    /// Retrieves the current display mode for `monitor`.
    ///
    /// # Safety
    /// If `mode` is non-null, it must be aligned and writable for `WsiModeC`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_current_display_mode(
        monitor: *mut c_void,
        mode: *mut WsiModeC,
    ) -> u8 {
        u8::from(retrieve_display_mode(monitor, ENUM_CURRENT_SETTINGS, mode))
    }

    /// Retrieves the registry desktop display mode for `monitor`.
    ///
    /// # Safety
    /// If `mode` is non-null, it must be aligned and writable for `WsiModeC`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_desktop_display_mode(
        monitor: *mut c_void,
        mode: *mut WsiModeC,
    ) -> u8 {
        u8::from(retrieve_display_mode(monitor, ENUM_REGISTRY_SETTINGS, mode))
    }

    /// Queries the client width and height of `window`.
    ///
    /// # Safety
    /// Any non-null `width` or `height` pointer must be aligned and writable for `u32`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_window_size(
        window: *mut c_void,
        width: *mut u32,
        height: *mut u32,
    ) {
        let mut rect = WsiRect::default();
        // SAFETY: [Category 8 — FFI] `rect` is a valid stack `WsiRect`.
        unsafe {
            GetClientRect(window, &raw mut rect);
        }
        // SAFETY: [Category 3/6 — Dereference] Caller guarantees `width` is writable if non-null.
        if let Some(w) = unsafe { width.as_mut() } {
            *w = rect.width();
        }
        // SAFETY: [Category 3/6 — Dereference] Caller guarantees `height` is writable if non-null.
        if let Some(h) = unsafe { height.as_mut() } {
            *h = rect.height();
        }
    }

    /// Resizes `window`'s client area to `width x height` while keeping its top-left origin.
    ///
    /// # Safety
    /// `window` must be a valid Win32 `HWND` (or null, handled by Win32); `state` is unused.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_resize_window(
        window: *mut c_void,
        _state: *mut DxmtWindowState,
        width: u32,
        height: u32,
    ) {
        let mut old_rect = WsiRect::default();
        let mut new_rect = WsiRect::default();
        // SAFETY: [Category 8 — FFI] `old_rect` is a valid stack `WsiRect`.
        unsafe {
            GetWindowRect(window, &raw mut old_rect);
        }
        // SAFETY: [Category 8 — FFI] `new_rect` is a valid stack `WsiRect`.
        unsafe {
            SetRect(
                &raw mut new_rect,
                0,
                0,
                width.cast_signed(),
                height.cast_signed(),
            );
        }
        // SAFETY: [Category 8 — FFI] `GetWindowLongW` queries the window's style.
        let style = unsafe { GetWindowLongW(window, GWL_STYLE) }.cast_unsigned();
        // SAFETY: [Category 8 — FFI] `GetWindowLongW` queries the window's extended style.
        let exstyle = unsafe { GetWindowLongW(window, GWL_EXSTYLE) }.cast_unsigned();
        // SAFETY: [Category 8 — FFI] `new_rect` is a valid stack `WsiRect`.
        unsafe {
            AdjustWindowRectEx(&raw mut new_rect, style, 0, exstyle);
        }
        // SAFETY: [Category 8 — FFI] `new_rect` is a valid stack `WsiRect`.
        unsafe {
            SetRect(
                &raw mut new_rect,
                0,
                0,
                new_rect.width().cast_signed(),
                new_rect.height().cast_signed(),
            );
        }
        // SAFETY: [Category 8 — FFI] `new_rect` is a valid stack `WsiRect`.
        unsafe {
            OffsetRect(&raw mut new_rect, old_rect.left, old_rect.top);
        }
        // SAFETY: [Category 8 — FFI] `MoveWindow` applies the adjusted position and extent.
        unsafe {
            MoveWindow(
                window,
                new_rect.left,
                new_rect.top,
                new_rect.width().cast_signed(),
                new_rect.height().cast_signed(),
                1,
            );
        }
    }

    /// Sets the display mode of `monitor` to `mode`.
    ///
    /// # Safety
    /// If `mode` is non-null, it must point to an initialized `WsiModeC`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_set_window_mode(
        monitor: *mut c_void,
        _window: *mut c_void,
        mode: *const WsiModeC,
    ) -> u8 {
        // SAFETY: [Category 3/4 — Dereference] Caller guarantees `mode` points to an initialized `WsiModeC` if non-null.
        let Some(m) = (unsafe { mode.as_ref() }) else {
            return 0;
        };
        if query_monitor_info(
            monitor,
            "Win32 WSI: setWindowMode: Failed to query monitor info",
        )
        .is_none()
        {
            return 0;
        }
        let mut dev_mode = DevModeW::from_wsi_mode(m);
        u8::from(set_monitor_display_mode(monitor, &mut dev_mode))
    }

    /// Saves `window`'s current rect and styles into `state`.
    ///
    /// # Safety
    /// If `state` is non-null, it must be aligned and writable for `DxmtWindowState`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_save_window_state(
        window: *mut c_void,
        state: *mut DxmtWindowState,
    ) {
        // SAFETY: [Category 3/6 — Dereference] Caller guarantees `state` is aligned and writable if non-null.
        let Some(st) = (unsafe { state.as_mut() }) else {
            return;
        };
        // SAFETY: [Category 8 — FFI] `&mut st.rect` points to a valid `WsiRect`.
        unsafe {
            GetWindowRect(window, &raw mut st.rect);
        }
        // SAFETY: [Category 8 — FFI] `GetWindowLongW` reads window style.
        st.style = unsafe { GetWindowLongW(window, GWL_STYLE) };
        // SAFETY: [Category 8 — FFI] `GetWindowLongW` reads extended window style.
        st.exstyle = unsafe { GetWindowLongW(window, GWL_EXSTYLE) };
    }

    /// Transitions `window` into fullscreen mode on `monitor` using `state`.
    ///
    /// # Safety
    /// If `state` is non-null, it must point to an initialized `DxmtWindowState`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_enter_fullscreen_mode(
        monitor: *mut c_void,
        window: *mut c_void,
        state: *const DxmtWindowState,
        _mode_switch: u8,
    ) -> u8 {
        // SAFETY: [Category 3/4 — Dereference] Caller guarantees `state` is initialized if non-null.
        let Some(st) = (unsafe { state.as_ref() }) else {
            return 0;
        };
        let mut rect = WsiRect::default();
        // SAFETY: [Category 8 — FFI] `&raw mut rect` points to valid writable stack memory.
        unsafe {
            let _ = mn_wsi_get_desktop_coordinates(monitor, &raw mut rect);
        }
        send_present_rect_escape(window, &mut rect);
        let (style, exstyle) = fullscreen_styles(st.style, st.exstyle);
        // SAFETY: [Category 8 — FFI] Updates window style flags.
        unsafe {
            SetWindowLongW(window, GWL_STYLE, style);
        }
        // SAFETY: [Category 8 — FFI] Updates extended window style flags.
        unsafe {
            SetWindowLongW(window, GWL_EXSTYLE, exstyle);
        }
        // SAFETY: [Category 8 — FFI] Positions `window` over `monitor`'s desktop rect as topmost.
        unsafe {
            SetWindowPos(
                window,
                hwnd_topmost(),
                rect.left,
                rect.top,
                rect.width().cast_signed(),
                rect.height().cast_signed(),
                SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
        }
        1
    }

    /// Restores `window` from fullscreen mode using `state`.
    ///
    /// # Safety
    /// If `state` is non-null, it must point to an initialized `DxmtWindowState`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_leave_fullscreen_mode(
        window: *mut c_void,
        state: *const DxmtWindowState,
        restore_coordinates: u8,
    ) -> u8 {
        // SAFETY: [Category 3/4 — Dereference] Caller guarantees `state` is initialized if non-null.
        let Some(st) = (unsafe { state.as_ref() }) else {
            return 0;
        };
        // SAFETY: [Category 8 — FFI] Reads current window style.
        let cur_style = unsafe { GetWindowLongW(window, GWL_STYLE) };
        // SAFETY: [Category 8 — FFI] Reads current extended window style.
        let cur_exstyle = unsafe { GetWindowLongW(window, GWL_EXSTYLE) };
        if should_restore_styles(cur_style, cur_exstyle, st.style, st.exstyle) {
            // SAFETY: [Category 8 — FFI] Restores saved window style.
            unsafe {
                SetWindowLongW(window, GWL_STYLE, st.style);
            }
            // SAFETY: [Category 8 — FFI] Restores saved extended window style.
            unsafe {
                SetWindowLongW(window, GWL_EXSTYLE, st.exstyle);
            }
        }
        let mut empty = WsiRect::default();
        send_present_rect_escape(window, &mut empty);
        let flags = leave_fullscreen_flags(restore_coordinates != 0);
        let insert_after = if (st.exstyle & WS_EX_TOPMOST) != 0 {
            hwnd_topmost()
        } else {
            hwnd_notopmost()
        };
        // SAFETY: [Category 8 — FFI] Restores window z-order and optionally coordinates.
        unsafe {
            SetWindowPos(
                window,
                insert_after,
                st.rect.left,
                st.rect.top,
                st.rect.width().cast_signed(),
                st.rect.height().cast_signed(),
                flags,
            );
        }
        1
    }

    /// Restores the registry display mode for `monitor` if the current mode differs.
    ///
    /// # Safety
    /// `monitor` must be a valid Win32 `HMONITOR` (or null).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_restore_display_mode(monitor: *mut c_void) -> u8 {
        let mut device_name = [0u16; CCHDEVICENAME];
        // SAFETY: [Category 10 — Bounds] `device_name` has 32 `u16` elements; caller upholds `monitor`.
        let got_name = unsafe { mn_wsi_get_display_name(monitor, device_name.as_mut_ptr()) };
        if got_name == 0 {
            return 0;
        }
        let mut current_mode = DevModeW::default();
        let mut registry_mode = DevModeW::default();
        // SAFETY: [Category 8 — FFI] `device_name` is NUL-terminated and `current_mode.dm_size` is set.
        if unsafe {
            EnumDisplaySettingsExW(
                device_name.as_ptr(),
                ENUM_CURRENT_SETTINGS,
                &raw mut current_mode,
                0,
            )
        } == 0
        {
            return 0;
        }
        // SAFETY: [Category 8 — FFI] `device_name` is NUL-terminated and `registry_mode.dm_size` is set.
        if unsafe {
            EnumDisplaySettingsExW(
                device_name.as_ptr(),
                ENUM_REGISTRY_SETTINGS,
                &raw mut registry_mode,
                0,
            )
        } == 0
        {
            return 0;
        }
        if display_mode_matches_registry(&current_mode, &registry_mode) {
            return 1;
        }
        // SAFETY: [Category 8 — FFI] Restores registry display settings for `device_name`.
        let ret = unsafe {
            ChangeDisplaySettingsExW(
                device_name.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            )
        };
        u8::from(ret == DISP_CHANGE_SUCCESSFUL)
    }

    /// Returns the `HMONITOR` containing the center of `window`.
    ///
    /// # Safety
    /// `window` must be a valid Win32 `HWND` (or null).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_get_window_monitor(window: *mut c_void) -> *mut c_void {
        let mut rect = WsiRect::default();
        // SAFETY: [Category 8 — FFI] `rect` is valid stack memory; caller upholds `window`.
        unsafe {
            GetWindowRect(window, &raw mut rect);
        }
        let pt = Point {
            x: rect.left.midpoint(rect.right),
            y: rect.top.midpoint(rect.bottom),
        };
        // SAFETY: [Category 8 — FFI] `MonitorFromPoint` takes `Point` by value.
        unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY) }
    }

    /// Returns `1` if `window` is a valid Win32 window handle.
    ///
    /// # Safety
    /// `window` must be a valid Win32 `HWND` (or null).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_is_window(window: *mut c_void) -> u8 {
        // SAFETY: [Category 8 — FFI] `IsWindow` accepts any `HWND` including null.
        u8::from(unsafe { IsWindow(window) } != 0)
    }

    /// Updates a fullscreen `window`'s position/size to match `monitor`.
    ///
    /// # Safety
    /// `monitor` and `window` must be valid Win32 handles (or null).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_update_fullscreen_window(
        monitor: *mut c_void,
        window: *mut c_void,
        force_topmost: u8,
    ) {
        let mut bounds = WsiRect::default();
        // SAFETY: [Category 8 — FFI] `&raw mut bounds` points to valid stack memory.
        unsafe {
            let _ = mn_wsi_get_desktop_coordinates(monitor, &raw mut bounds);
        }
        send_present_rect_escape(window, &mut bounds);
        if force_topmost != 0 {
            // SAFETY: [Category 8 — FFI] Re-applies topmost fullscreen placement.
            unsafe {
                SetWindowPos(
                    window,
                    hwnd_topmost(),
                    bounds.left,
                    bounds.top,
                    bounds.width().cast_signed(),
                    bounds.height().cast_signed(),
                    SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
            }
        } else {
            // SAFETY: [Category 8 — FFI] Moves/resizes window to monitor bounds.
            unsafe {
                MoveWindow(
                    window,
                    bounds.left,
                    bounds.top,
                    bounds.width().cast_signed(),
                    bounds.height().cast_signed(),
                    1,
                );
            }
        }
    }

    /// Returns `1` if `window` is currently the foreground window.
    #[unsafe(no_mangle)]
    pub extern "C" fn mn_wsi_is_foreground(window: *mut c_void) -> u8 {
        // SAFETY: [Category 8 — FFI] `GetForegroundWindow` takes no arguments.
        u8::from(unsafe { GetForegroundWindow() } == window)
    }

    /// Returns `1` if `window` is minimized (`IsIconic`).
    ///
    /// # Safety
    /// `window` must be a valid Win32 `HWND` (or null).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_is_minimized(window: *mut c_void) -> u8 {
        // SAFETY: [Category 8 — FFI] `IsIconic` accepts any `HWND`.
        u8::from(unsafe { IsIconic(window) } != 0)
    }

    /// Returns `1` if the foreground window belongs to the current process.
    #[unsafe(no_mangle)]
    pub extern "C" fn mn_wsi_is_process_foreground() -> u8 {
        let mut pid: u32 = 0;
        // SAFETY: [Category 8 — FFI] `GetForegroundWindow` returns an `HWND` or null.
        let fg = unsafe { GetForegroundWindow() };
        // SAFETY: [Category 8 — FFI] `&raw mut pid` is valid stack memory.
        unsafe {
            GetWindowThreadProcessId(fg, &raw mut pid);
        }
        // SAFETY: [Category 8 — FFI] `GetCurrentProcessId` takes no arguments.
        let cur_pid = unsafe { GetCurrentProcessId() };
        u8::from(pid == cur_pid)
    }

    /// Minimizes `window` asynchronously (`SW_MINIMIZE`).
    ///
    /// # Safety
    /// `window` must be a valid Win32 `HWND` (or null).
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mn_wsi_minimize_window(window: *mut c_void) {
        // SAFETY: [Category 8 — FFI] `ShowWindowAsync` accepts any `HWND` and command constant.
        unsafe {
            ShowWindowAsync(window, SW_MINIMIZE);
        }
    }
}

#[cfg(windows)]
pub use win32::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_mode_converts_to_and_from_wsi_mode() {
        let mut dev = DevModeW {
            dm_pels_width: 2560,
            dm_pels_height: 1440,
            dm_bits_per_pel: 32,
            dm_display_frequency: 120,
            dm_display_flags: DM_INTERLACED,
            ..DevModeW::default()
        };
        assert_eq!(dev.dm_size, 220);
        assert_eq!(
            dev.to_wsi_mode(),
            WsiModeC {
                width: 2560,
                height: 1440,
                refresh_rate: WsiRational {
                    numerator: 120_000,
                    denominator: 1000,
                },
                bits_per_pixel: 32,
                interlaced: 1,
            }
        );

        dev.dm_display_flags = 0;
        assert_eq!(dev.to_wsi_mode().interlaced, 0);

        let mode = WsiModeC {
            width: 1920,
            height: 1080,
            refresh_rate: WsiRational {
                numerator: 60_000,
                denominator: 1000,
            },
            bits_per_pixel: 32,
            interlaced: 0,
        };
        let built = DevModeW::from_wsi_mode(&mode);
        assert_eq!(
            built.dm_fields,
            DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY
        );
        assert_eq!(built.dm_display_frequency, 60);

        let zero_den = WsiModeC {
            refresh_rate: WsiRational {
                numerator: 60_000,
                denominator: 0,
            },
            ..mode
        };
        let built_no_hz = DevModeW::from_wsi_mode(&zero_den);
        assert_eq!(
            built_no_hz.dm_fields,
            DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL
        );
        assert_eq!(built_no_hz.dm_display_frequency, 0);
    }

    #[test]
    fn display_mode_comparison_respects_frequency_flag() {
        let cur = DevModeW {
            dm_fields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY,
            dm_pels_width: 1920,
            dm_pels_height: 1080,
            dm_bits_per_pel: 32,
            dm_display_frequency: 60,
            ..DevModeW::default()
        };
        let mut target = DevModeW {
            dm_fields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL,
            dm_pels_width: 1920,
            dm_pels_height: 1080,
            dm_bits_per_pel: 32,
            dm_display_frequency: 144,
            ..DevModeW::default()
        };
        assert!(display_modes_equal(&cur, &target));
        target.dm_fields |= DM_DISPLAYFREQUENCY;
        assert!(!display_modes_equal(&cur, &target));

        let reg = DevModeW {
            dm_fields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY,
            dm_pels_width: 1920,
            dm_pels_height: 1080,
            dm_bits_per_pel: 32,
            dm_display_frequency: 120,
            ..DevModeW::default()
        };
        assert!(!display_mode_matches_registry(&cur, &reg));
        let reg_no_hz = DevModeW {
            dm_fields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL,
            ..reg
        };
        assert!(display_mode_matches_registry(&cur, &reg_no_hz));
    }

    #[test]
    fn style_masking_and_flags_match_win32_rules() {
        let saved_style = WS_VISIBLE | WS_OVERLAPPEDWINDOW;
        let saved_exstyle = WS_EX_TOPMOST | WS_EX_OVERLAPPEDWINDOW;
        let (fs_style, fs_exstyle) = fullscreen_styles(saved_style, saved_exstyle);
        assert_eq!(fs_style, WS_VISIBLE);
        assert_eq!(fs_exstyle, WS_EX_TOPMOST);

        assert!(should_restore_styles(
            fs_style & !WS_VISIBLE,
            fs_exstyle & !WS_EX_TOPMOST,
            saved_style,
            saved_exstyle
        ));
        assert!(!should_restore_styles(
            fs_style | 0x0001,
            fs_exstyle,
            saved_style,
            saved_exstyle
        ));

        assert_eq!(
            leave_fullscreen_flags(true),
            SWP_FRAMECHANGED | SWP_NOACTIVATE
        );
        assert_eq!(
            leave_fullscreen_flags(false),
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE
        );
    }
}
