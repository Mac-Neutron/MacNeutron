//! Guest WSI bridge pushing Win32 monitor/window state to the host and replaying host
//! window actions via `crate::wsi` (`proxy.cpp` lines 589-688).

use core::ffi::c_void;

#[cfg(windows)]
use super::cache::{
    mn_proxy_get_wsi_saved, mn_proxy_push_displays, mn_proxy_push_window, mn_proxy_set_wsi_saved,
    mn_proxy_take_actions, mn_proxy_window_of,
};
use super::cache::{mn_proxy_bind_window, mn_proxy_invalidate_fullscreen};
use super::MnProxy;

#[cfg(windows)]
mod win {
    use core::ffi::c_void;
    use core::mem::size_of;
    use core::ptr;

    use crate::wsi::{
        mn_wsi_enter_fullscreen_mode, mn_wsi_leave_fullscreen_mode, mn_wsi_minimize_window,
        mn_wsi_resize_window, mn_wsi_restore_display_mode, mn_wsi_save_window_state,
        mn_wsi_set_window_mode, mn_wsi_update_fullscreen_window, DevModeW, DxmtWindowState,
        MonitorInfoExW, WsiModeC, WsiRational, WsiRect,
    };

    use super::super::{MnD3dAction, MnD3dWindow, MnProxy};
    use super::{
        mn_proxy_get_wsi_saved, mn_proxy_invalidate_fullscreen, mn_proxy_push_displays,
        mn_proxy_push_window, mn_proxy_set_wsi_saved, mn_proxy_take_actions, mn_proxy_window_of,
    };

    const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;
    const MONITOR_DEFAULTTOPRIMARY: u32 = 1;

    const MN_D3D_ACTION_SAVE: u32 = 1;
    const MN_D3D_ACTION_SET_MODE: u32 = 2;
    const MN_D3D_ACTION_ENTER: u32 = 3;
    const MN_D3D_ACTION_LEAVE: u32 = 4;
    const MN_D3D_ACTION_RESTORE_MODE: u32 = 5;
    const MN_D3D_ACTION_RESIZE: u32 = 6;
    const MN_D3D_ACTION_UPDATE_FULLSCREEN: u32 = 7;
    const MN_D3D_ACTION_MINIMIZE: u32 = 8;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MnD3dDisplay {
        monitor: u64,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        name: [u16; 32],
        modes: u32,
        pad: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MnD3dMode {
        width: u32,
        height: u32,
        refresh_num: u32,
        refresh_den: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(hwnd: *mut c_void) -> i32;
        fn GetClientRect(hwnd: *mut c_void, rect: *mut WsiRect) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfoExW) -> i32;
        fn ClientToScreen(hwnd: *mut c_void, pt: *mut Point) -> i32;
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            clip: *const WsiRect,
            cb: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut WsiRect, isize) -> i32,
            data: isize,
        ) -> i32;
        fn EnumDisplaySettingsW(
            device_name: *const u16,
            mode_num: u32,
            dev_mode: *mut DevModeW,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    unsafe fn window_state(hwnd: *mut c_void) -> MnD3dWindow {
        let mut w = MnD3dWindow {
            hwnd: hwnd as usize as u64,
            ..Default::default()
        };
        let mut r = WsiRect::default();
        if unsafe { IsWindow(hwnd) } != 0 {
            w.flags |= 4;
        }
        if unsafe { GetClientRect(hwnd, &raw mut r) } != 0 {
            w.width = r.width();
            w.height = r.height();
        }
        if unsafe { IsIconic(hwnd) } != 0 {
            w.flags |= 1;
        }
        let front = unsafe { GetForegroundWindow() };
        let mut pid = 0u32;
        if front == hwnd {
            w.flags |= 2;
        }
        if !front.is_null()
            && unsafe {
                GetWindowThreadProcessId(front, &raw mut pid);
                pid == GetCurrentProcessId()
            }
        {
            w.flags |= 8;
        }
        let m = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
        w.monitor = m as usize as u64;
        let mut mi = MonitorInfoExW::default();
        let mut origin = Point { x: 0, y: 0 };
        if unsafe { GetMonitorInfoW(m, &raw mut mi) } != 0
            && unsafe { ClientToScreen(hwnd, &raw mut origin) } != 0
        {
            w.x = origin.x - mi.rc_monitor.left;
            w.y = origin.y - mi.rc_monitor.top;
            w.monitor_width = mi.rc_monitor.width();
            w.monitor_height = mi.rc_monitor.height();
        }
        w
    }

    unsafe extern "system" fn one_display(
        m: *mut c_void,
        _hdc: *mut c_void,
        _rect: *mut WsiRect,
        out: isize,
    ) -> i32 {
        let v = unsafe { &mut *(out as *mut Vec<u8>) };
        let mut mi = MonitorInfoExW::default();
        let mut dm = DevModeW::default();
        if unsafe { GetMonitorInfoW(m, &raw mut mi) } == 0
            || unsafe { EnumDisplaySettingsW(mi.sz_device.as_ptr(), ENUM_CURRENT_SETTINGS, &raw mut dm) }
                == 0
        {
            return 1;
        }
        let mut modes = vec![MnD3dMode {
            width: dm.dm_pels_width,
            height: dm.dm_pels_height,
            refresh_num: dm.dm_display_frequency,
            refresh_den: 1,
        }];
        let mut i = 0u32;
        while unsafe { EnumDisplaySettingsW(mi.sz_device.as_ptr(), i, &raw mut dm) } != 0 {
            if dm.dm_bits_per_pel == 32 {
                modes.push(MnD3dMode {
                    width: dm.dm_pels_width,
                    height: dm.dm_pels_height,
                    refresh_num: dm.dm_display_frequency,
                    refresh_den: 1,
                });
            }
            i += 1;
        }
        let mut d = MnD3dDisplay {
            monitor: m as usize as u64,
            left: mi.rc_monitor.left,
            top: mi.rc_monitor.top,
            right: mi.rc_monitor.right,
            bottom: mi.rc_monitor.bottom,
            name: [0; 32],
            modes: modes.len() as u32,
            pad: 0,
        };
        for j in 0..31 {
            if mi.sz_device[j] == 0 {
                break;
            }
            d.name[j] = mi.sz_device[j];
        }
        let d_bytes = unsafe {
            core::slice::from_raw_parts((&raw const d).cast::<u8>(), size_of::<MnD3dDisplay>())
        };
        v.extend_from_slice(d_bytes);
        let m_bytes = unsafe {
            core::slice::from_raw_parts(
                modes.as_ptr().cast::<u8>(),
                modes.len() * size_of::<MnD3dMode>(),
            )
        };
        v.extend_from_slice(m_bytes);
        let count = u32::from_ne_bytes(v[0..4].try_into().unwrap()) + 1;
        v[0..4].copy_from_slice(&count.to_ne_bytes());
        1
    }

    pub fn push_displays() {
        let mut v = vec![0u8; 8];
        unsafe { EnumDisplayMonitors(ptr::null_mut(), ptr::null(), one_display, (&raw mut v) as isize) };
        unsafe { mn_proxy_push_displays(v.as_ptr(), v.len() as u32) };
    }

    pub unsafe fn push_window(hwnd: *mut c_void, px: *mut MnProxy, changed: bool) -> bool {
        if hwnd.is_null() {
            return false;
        }
        let w = unsafe { window_state(hwnd) };
        unsafe { mn_proxy_push_window(px, &raw const w, u8::from(changed)) != 0 }
    }

    pub unsafe fn replay(px: *mut MnProxy) {
        let mut v = [MnD3dAction::default(); 32];
        let count = unsafe { mn_proxy_take_actions(v.as_mut_ptr(), 32) };
        if count == 0 {
            return;
        }
        unsafe { mn_proxy_invalidate_fullscreen(px) };
        let mut saved = DxmtWindowState::default();
        unsafe { mn_proxy_get_wsi_saved(px, &raw mut saved) };
        for x in &v[..count as usize] {
            let w = x.hwnd as usize as *mut c_void;
            let m = x.monitor as usize as *mut c_void;
            let mode = WsiModeC {
                width: x.width,
                height: x.height,
                refresh_rate: WsiRational {
                    numerator: x.refresh_num,
                    denominator: x.refresh_den,
                },
                bits_per_pixel: x.bits_per_pixel,
                interlaced: u8::from(x.interlaced != 0),
            };
            unsafe {
                match x.kind {
                    MN_D3D_ACTION_SAVE => mn_wsi_save_window_state(w, &raw mut saved),
                    MN_D3D_ACTION_SET_MODE => {
                        let _ = mn_wsi_set_window_mode(m, w, &raw const mode);
                    }
                    MN_D3D_ACTION_ENTER => {
                        let _ =
                            mn_wsi_enter_fullscreen_mode(m, w, &raw const saved, u8::from(x.arg != 0));
                    }
                    MN_D3D_ACTION_LEAVE => {
                        let _ =
                            mn_wsi_leave_fullscreen_mode(w, &raw const saved, u8::from(x.arg != 0));
                    }
                    MN_D3D_ACTION_RESTORE_MODE => {
                        let _ = mn_wsi_restore_display_mode(m);
                    }
                    MN_D3D_ACTION_RESIZE => {
                        mn_wsi_resize_window(w, &raw mut saved, x.width, x.height);
                    }
                    MN_D3D_ACTION_UPDATE_FULLSCREEN => {
                        mn_wsi_update_fullscreen_window(m, w, u8::from(x.arg != 0));
                    }
                    MN_D3D_ACTION_MINIMIZE => {
                        let _ = mn_wsi_minimize_window(w);
                    }
                    _ => {}
                }
            }
        }
        unsafe {
            mn_proxy_set_wsi_saved(px, &raw const saved);
            push_displays();
            let hwnd = mn_proxy_window_of(px);
            push_window(hwnd, px, false);
        }
    }
}

#[cfg(not(windows))]
mod win {
    use core::ffi::c_void;

    use super::super::MnProxy;
    use super::mn_proxy_invalidate_fullscreen;

    pub fn push_displays() {}
    pub unsafe fn push_window(_hwnd: *mut c_void, _px: *mut MnProxy, _changed: bool) -> bool {
        false
    }
    pub unsafe fn replay(px: *mut MnProxy) {
        unsafe { mn_proxy_invalidate_fullscreen(px) };
    }
}

pub use win::{push_displays, push_window, replay};

pub unsafe fn bind_window(out: *mut *mut c_void, hwnd: *mut c_void) {
    if !out.is_null() && !unsafe { *out }.is_null() {
        unsafe { mn_proxy_bind_window((*out).cast::<MnProxy>(), hwnd) };
    }
}
