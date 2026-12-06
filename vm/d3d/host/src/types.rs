//! C ABI constants and structs for Direct3D forwarding (`vm/d3d/mn_d3d.h`,
//! `vm/d3d/host/{stubs.h,window.c}`, `win32_native_event.h`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicI32;

pub const MN_OP_D3D: u32 = 0x1_0000;
pub const MN_D3D_FIRST: u32 = 16;

pub const MN_D3D_OP_RELEASE: u32 = 0;
pub const MN_D3D_OP_ARENA: u32 = 1;
pub const MN_D3D_OP_NOTIFY: u32 = 2;
pub const MN_D3D_OP_TRACE: u32 = 3;
pub const MN_D3D_OP_QUERY: u32 = 4;
pub const MN_D3D_OP_BLOB: u32 = 5;
pub const MN_D3D_OP_LISTEN: u32 = 6;
pub const MN_D3D_OP_WINDOW: u32 = 7;
pub const MN_D3D_OP_DISPLAYS: u32 = 8;
pub const MN_D3D_OP_ACTIONS: u32 = 9;
pub const MN_D3D_OP_DRAWABLES: u32 = 10;
pub const MN_D3D_OP_SHOWN: u32 = 11;

pub const MN_D3D_MIRROR_DRAWABLES: usize = 2;
pub const MN_D3D_MASK_WORDS: usize = 4;
pub const MN_D3D_NEED_ARENA: i32 = 0x2000_0001;

pub const MN_D3D_E_FAIL: i32 = 0x8000_4005u32 as i32;
pub const MN_D3D_E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
pub const MN_D3D_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
pub const DXGI_ERROR_DEVICE_HUNG: u32 = 0x887A_0006;
pub const DXGI_ERROR_DEVICE_RESET: u32 = 0x887A_0007;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dQuery {
    pub handle: u64,
    pub iid: [u8; 16],
    pub out: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dQueryReply {
    pub hr: i32,
    pub pad: i32,
    pub ifaces: [u64; 2 * MN_D3D_MASK_WORDS + 1],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dNotify {
    pub queue_blob: u64,
    pub mirror_blob: u64,
    pub mirror_len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dArena {
    pub blob_id: u64,
    pub offset: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dBlob {
    pub handle: u64,
    pub offset: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dWindow {
    pub hwnd: u64,
    pub monitor: u64,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
    pub x: i32,
    pub y: i32,
    pub monitor_width: u32,
    pub monitor_height: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dDisplay {
    pub monitor: u64,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub name: [u16; 32],
    pub modes: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dMode {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnD3dAction {
    pub kind: u32,
    pub arg: u32,
    pub hwnd: u64,
    pub monitor: u64,
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub bits_per_pixel: u32,
    pub interlaced: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtWsiWindow {
    pub monitor: u64,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtWsiDisplay {
    pub monitor: u64,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub name: [u16; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtWsiMode {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WmtWsiHooks {
    pub window: Option<unsafe extern "C" fn(hwnd: u64, out: *mut WmtWsiWindow) -> c_int>,
    pub display: Option<unsafe extern "C" fn(index: u32, out: *mut WmtWsiDisplay) -> c_int>,
    pub mode: Option<unsafe extern "C" fn(monitor: u64, index: u32, out: *mut WmtWsiMode) -> c_int>,
    pub action: Option<unsafe extern "C" fn(action: *const MnD3dAction)>,
}

// SAFETY: `WmtWsiHooks` holds only static `extern "C"` function pointers.
unsafe impl Sync for WmtWsiHooks {}
// SAFETY: `WmtWsiHooks` holds only static `extern "C"` function pointers.
unsafe impl Send for WmtWsiHooks {}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MnD3dExport {
    pub dll: *const c_char,
    pub name: *const c_char,
}

// SAFETY: `MnD3dExport` points to static C string literals generated in `stubs.cpp`.
unsafe impl Sync for MnD3dExport {}
// SAFETY: `MnD3dExport` points to static C string literals generated in `stubs.cpp`.
unsafe impl Send for MnD3dExport {}

pub const MN_WIN32_EVENT: u32 = 0x6e65_7665;
pub const MN_WIN32_SEMAPHORE: u32 = 0x6d65_7373;
pub const MN_WIN32_FILE: u32 = 0x656c_6966;
pub const MN_WIN32_THREAD: u32 = 0x6472_6874;
pub const MN_WIN32_RELAY: u32 = 0x7961_6c72;

#[repr(C)]
pub struct MnWin32Handle {
    pub kind: u32,
    pub refs: AtomicI32,
    pub m: libc::pthread_mutex_t,
    pub c: libc::pthread_cond_t,
    pub count: i32,
    pub max: i32,
    pub manual: c_int,
    pub fd: c_int,
    pub tid: u64,
    pub relay: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    pub relay_end: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    pub relay_ctx: *mut c_void,
}

const _: () = {
    assert!(size_of::<MnD3dQuery>() == 32);
    assert!(size_of::<MnD3dQueryReply>() == 80);
    assert!(size_of::<MnD3dWindow>() == 48);
    assert!(size_of::<MnD3dDisplay>() == 96);
    assert!(size_of::<MnD3dMode>() == 16);
    assert!(size_of::<MnD3dAction>() == 48);
    assert!(size_of::<WmtWsiWindow>() == 24);
    assert!(size_of::<WmtWsiDisplay>() == 88);
    assert!(size_of::<WmtWsiMode>() == 16);
    assert!(offset_of!(MnWin32Handle, kind) == 0);
    assert!(offset_of!(MnWin32Handle, refs) == 4);
    assert!(offset_of!(MnWin32Handle, m) == 8);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_sizes_and_offsets_match_c_headers() {
        assert_eq!(size_of::<MnD3dQuery>(), 32);
        assert_eq!(offset_of!(MnD3dQuery, iid), 8);
        assert_eq!(offset_of!(MnD3dQuery, out), 24);

        assert_eq!(size_of::<MnD3dQueryReply>(), 80);
        assert_eq!(offset_of!(MnD3dQueryReply, ifaces), 8);

        assert_eq!(size_of::<MnD3dWindow>(), 48);
        assert_eq!(offset_of!(MnD3dWindow, x), 28);
        assert_eq!(offset_of!(MnD3dWindow, monitor_width), 36);

        assert_eq!(size_of::<MnD3dDisplay>(), 96);
        assert_eq!(offset_of!(MnD3dDisplay, name), 24);
        assert_eq!(offset_of!(MnD3dDisplay, modes), 88);

        assert_eq!(size_of::<MnD3dMode>(), 16);
        assert_eq!(size_of::<MnD3dAction>(), 48);
        assert_eq!(offset_of!(MnD3dAction, hwnd), 8);
        assert_eq!(offset_of!(MnD3dAction, width), 24);

        assert_eq!(size_of::<WmtWsiWindow>(), 24);
        assert_eq!(size_of::<WmtWsiDisplay>(), 88);
        assert_eq!(size_of::<WmtWsiMode>(), 16);

        assert_eq!(offset_of!(MnWin32Handle, kind), 0);
        assert_eq!(offset_of!(MnWin32Handle, refs), 4);
        assert_eq!(offset_of!(MnWin32Handle, m), 8);
        let c_off = 8 + size_of::<libc::pthread_mutex_t>();
        assert_eq!(offset_of!(MnWin32Handle, c), c_off);
        let count_off = c_off + size_of::<libc::pthread_cond_t>();
        assert_eq!(offset_of!(MnWin32Handle, count), count_off);
        assert_eq!(offset_of!(MnWin32Handle, max), count_off + 4);
        assert_eq!(offset_of!(MnWin32Handle, manual), count_off + 8);
        assert_eq!(offset_of!(MnWin32Handle, fd), count_off + 12);
        assert_eq!(offset_of!(MnWin32Handle, tid), count_off + 16);
        assert_eq!(offset_of!(MnWin32Handle, relay), count_off + 24);
        assert_eq!(offset_of!(MnWin32Handle, relay_end), count_off + 32);
        assert_eq!(offset_of!(MnWin32Handle, relay_ctx), count_off + 40);
        assert_eq!(size_of::<MnWin32Handle>(), count_off + 48);
    }
}
