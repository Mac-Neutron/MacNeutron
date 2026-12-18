//! Minimal Win32 synchronization, handle, and registry primitives for guest proxies.
//!
//! On Windows (`mnd3d.dll`), forwards directly to `kernel32` / `advapi32`.
//! On macOS (`d3d-loopback`), implements the exact `mn_win32_handle` layout from
//! `win32_native.h` / `win32_native_event.h` so handles cross between guest proxies
//! and native DXMT seamlessly.

pub const INFINITE: u32 = 0xFFFF_FFFF;

#[cfg(windows)]
mod imp {
    use core::ffi::{c_char, c_void};

    pub const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
    pub const HKEY_LOCAL_MACHINE: *mut c_void = (-0x7FFF_FFFE_i32) as isize as *mut c_void;
    pub const KEY_ALL_ACCESS: u32 = 0x000F_003F;
    pub const REG_DWORD: u32 = 4;
    pub const REG_SZ: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateEventA(
            sa: *mut c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const c_char,
        ) -> *mut c_void;
        pub fn CreateEventW(
            sa: *mut c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> *mut c_void;
        pub fn SetEvent(h: *mut c_void) -> i32;
        pub fn CreateSemaphoreA(
            sa: *mut c_void,
            initial: i32,
            maximum: i32,
            name: *const c_char,
        ) -> *mut c_void;
        pub fn ReleaseSemaphore(h: *mut c_void, release_count: i32, prev: *mut i32) -> i32;
        pub fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
        pub fn CloseHandle(h: *mut c_void) -> i32;
        pub fn DuplicateHandle(
            src_proc: *mut c_void,
            src_handle: *mut c_void,
            dst_proc: *mut c_void,
            dst_handle: *mut *mut c_void,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        pub fn GetCurrentProcess() -> *mut c_void;
        pub fn CreateThread(
            sa: *mut c_void,
            stack_size: usize,
            start: unsafe extern "system" fn(*mut c_void) -> u32,
            param: *mut c_void,
            flags: u32,
            tid: *mut u32,
        ) -> *mut c_void;
        pub fn Sleep(ms: u32);
        pub fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *const c_void;
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn RegCreateKeyExW(
            key: *mut c_void,
            subkey: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            sam: u32,
            sa: *mut c_void,
            out: *mut *mut c_void,
            disp: *mut u32,
        ) -> i32;
        pub fn RegSetValueExW(
            key: *mut c_void,
            value_name: *const u16,
            reserved: u32,
            ty: u32,
            data: *const u8,
            cb: u32,
        ) -> i32;
        pub fn RegDeleteValueW(key: *mut c_void, value_name: *const u16) -> i32;
        pub fn RegCloseKey(key: *mut c_void) -> i32;
    }

    /// Returns the open kernel handle count for `h` via `ntdll!NtQueryObject`.
    ///
    /// # Safety
    /// `h` must be a valid Win32 handle.
    pub unsafe fn handle_count(h: *mut c_void) -> u32 {
        type PfnNtQueryObject =
            unsafe extern "system" fn(*mut c_void, i32, *mut c_void, u32, *mut u32) -> i32;
        static NTDLL_W: [u16; 10] = [
            b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16,
            b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        let ntdll = unsafe { GetModuleHandleW(NTDLL_W.as_ptr()) };
        if ntdll.is_null() {
            return 0;
        }
        let fp = unsafe { GetProcAddress(ntdll, c"NtQueryObject".as_ptr()) };
        if fp.is_null() {
            return 0;
        }
        let query: PfnNtQueryObject = unsafe { core::mem::transmute(fp) };
        let mut info = [0u32; 14];
        let st = unsafe {
            query(
                h,
                0,
                info.as_mut_ptr().cast::<c_void>(),
                core::mem::size_of_val(&info) as u32,
                core::ptr::null_mut(),
            )
        };
        if st == 0 {
            info[2]
        } else {
            0
        }
    }
}

#[cfg(not(windows))]
#[allow(non_snake_case)]
mod imp {
    use core::ffi::{c_char, c_int, c_void};
    use core::ptr;
    use core::sync::atomic::{AtomicI32, Ordering};

    const MN_WIN32_EVENT: u32 = 0x6e65_7665;
    const MN_WIN32_SEMAPHORE: u32 = 0x6d65_7373;
    const MN_WIN32_FILE: u32 = 0x656c_6966;
    const MN_WIN32_THREAD: u32 = 0x6472_6874;
    const MN_WIN32_RELAY: u32 = 0x7961_6c72;
    const CLOCK_UPTIME_RAW: i32 = 8;
    const ETIMEDOUT: i32 = 60;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Timespec {
        tv_sec: isize,
        tv_nsec: isize,
    }

    #[repr(C, align(8))]
    struct PthreadMutex([u8; 64]);
    #[repr(C, align(8))]
    struct PthreadCond([u8; 48]);

    /// Exact ABI match to `struct mn_win32_handle` in `win32_native_event.h`.
    #[repr(C)]
    struct MnWin32Handle {
        kind: u32,
        refs: AtomicI32,
        m: PthreadMutex,
        c: PthreadCond,
        count: i32,
        max: i32,
        manual: i32,
        fd: i32,
        tid: u64,
        relay: Option<unsafe extern "C" fn(*mut c_void)>,
        relay_end: Option<unsafe extern "C" fn(*mut c_void)>,
        relay_ctx: *mut c_void,
    }

    const _: () = {
        assert!(core::mem::size_of::<MnWin32Handle>() == 168);
        assert!(core::mem::offset_of!(MnWin32Handle, m) == 8);
        assert!(core::mem::offset_of!(MnWin32Handle, c) == 72);
        assert!(core::mem::offset_of!(MnWin32Handle, count) == 120);
        assert!(core::mem::offset_of!(MnWin32Handle, relay) == 144);
    };

    extern "C" {
        fn calloc(n: usize, size: usize) -> *mut c_void;
        fn free(p: *mut c_void);
        fn close(fd: c_int) -> c_int;
        fn usleep(usec: u32) -> c_int;
        fn clock_gettime_nsec_np(clock_id: c_int) -> u64;
        fn pthread_mutex_init(m: *mut PthreadMutex, attr: *const c_void) -> c_int;
        fn pthread_mutex_destroy(m: *mut PthreadMutex) -> c_int;
        fn pthread_mutex_lock(m: *mut PthreadMutex) -> c_int;
        fn pthread_mutex_unlock(m: *mut PthreadMutex) -> c_int;
        fn pthread_cond_init(c: *mut PthreadCond, attr: *const c_void) -> c_int;
        fn pthread_cond_destroy(c: *mut PthreadCond) -> c_int;
        fn pthread_cond_wait(c: *mut PthreadCond, m: *mut PthreadMutex) -> c_int;
        fn pthread_cond_timedwait_relative_np(
            c: *mut PthreadCond,
            m: *mut PthreadMutex,
            ts: *const Timespec,
        ) -> c_int;
        fn pthread_cond_broadcast(c: *mut PthreadCond) -> c_int;
    }

    #[inline]
    fn is_valid_handle(h: *mut c_void) -> bool {
        if h.is_null() || h == (-1_isize as *mut c_void) || h == (-2_isize as *mut c_void) {
            return false;
        }
        let kind = unsafe { (*h.cast::<MnWin32Handle>()).kind };
        matches!(
            kind,
            MN_WIN32_EVENT | MN_WIN32_SEMAPHORE | MN_WIN32_FILE | MN_WIN32_THREAD | MN_WIN32_RELAY
        )
    }

    unsafe fn new_handle(kind: u32) -> *mut MnWin32Handle {
        let p = unsafe { calloc(1, core::mem::size_of::<MnWin32Handle>()) }.cast::<MnWin32Handle>();
        if p.is_null() {
            return ptr::null_mut();
        }
        unsafe {
            (*p).kind = kind;
            (*p).refs = AtomicI32::new(1);
            (*p).fd = -1;
            if kind != MN_WIN32_FILE {
                pthread_mutex_init(&raw mut (*p).m, ptr::null());
                pthread_cond_init(&raw mut (*p).c, ptr::null());
            }
        }
        p
    }

    #[inline]
    pub unsafe fn win32_ref(h: *mut c_void) {
        if is_valid_handle(h) {
            unsafe { (*h.cast::<MnWin32Handle>()).refs.fetch_add(1, Ordering::Relaxed) };
        }
    }

    #[inline]
    pub unsafe fn win32_unref(h: *mut c_void) -> i32 {
        if !is_valid_handle(h) {
            return 0;
        }
        let o = unsafe { &mut *h.cast::<MnWin32Handle>() };
        if o.refs.fetch_sub(1, Ordering::AcqRel) != 1 {
            return 1;
        }
        match o.kind {
            MN_WIN32_FILE => unsafe {
                close(o.fd);
            },
            MN_WIN32_RELAY => {
                if let Some(end) = o.relay_end {
                    unsafe { end(o.relay_ctx) };
                }
            }
            MN_WIN32_THREAD => {}
            _ => unsafe {
                pthread_mutex_destroy(&raw mut o.m);
                pthread_cond_destroy(&raw mut o.c);
            },
        }
        o.kind = 0;
        unsafe { free(h) };
        1
    }

    pub unsafe fn CreateEventW(
        _sa: *mut c_void,
        manual_reset: i32,
        initial_state: i32,
        _name: *const u16,
    ) -> *mut c_void {
        let o = unsafe { new_handle(MN_WIN32_EVENT) };
        if !o.is_null() {
            unsafe {
                (*o).manual = manual_reset;
                (*o).count = if initial_state != 0 { 1 } else { 0 };
                (*o).max = 1;
            }
        }
        o.cast()
    }

    pub unsafe fn CreateEventA(
        sa: *mut c_void,
        manual_reset: i32,
        initial_state: i32,
        _name: *const c_char,
    ) -> *mut c_void {
        unsafe { CreateEventW(sa, manual_reset, initial_state, ptr::null()) }
    }

    pub unsafe fn SetEvent(h: *mut c_void) -> i32 {
        if h.is_null() || h == (-1_isize as *mut c_void) || h == (-2_isize as *mut c_void) {
            return 0;
        }
        let o = unsafe { &mut *h.cast::<MnWin32Handle>() };
        if o.kind == MN_WIN32_RELAY {
            if let Some(cb) = o.relay {
                unsafe { cb(o.relay_ctx) };
            }
            return 1;
        }
        if o.kind != MN_WIN32_EVENT {
            return 0;
        }
        unsafe {
            pthread_mutex_lock(&raw mut o.m);
            o.count = 1;
            pthread_cond_broadcast(&raw mut o.c);
            pthread_mutex_unlock(&raw mut o.m);
        }
        1
    }

    pub unsafe fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32 {
        if !is_valid_handle(h) {
            return WAIT_FAILED;
        }
        let o = unsafe { &mut *h.cast::<MnWin32Handle>() };
        if o.kind != MN_WIN32_EVENT && o.kind != MN_WIN32_SEMAPHORE {
            return WAIT_FAILED;
        }
        let end = unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
            .saturating_add(u64::from(ms) * 1_000_000);
        unsafe { pthread_mutex_lock(&raw mut o.m) };
        let mut r = 0;
        while o.count == 0 && r != ETIMEDOUT {
            let now = unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) };
            if ms == 0 || (ms != super::INFINITE && now >= end) {
                r = ETIMEDOUT;
            } else if ms == super::INFINITE {
                unsafe { pthread_cond_wait(&raw mut o.c, &raw mut o.m) };
            } else {
                let rem = end - now;
                let left = Timespec {
                    tv_sec: (rem / 1_000_000_000) as isize,
                    tv_nsec: (rem % 1_000_000_000) as isize,
                };
                r = unsafe { pthread_cond_timedwait_relative_np(&raw mut o.c, &raw mut o.m, &raw const left) };
            }
        }
        let got = o.count > 0;
        if got && (o.kind == MN_WIN32_SEMAPHORE || o.manual == 0) {
            o.count -= 1;
        }
        unsafe { pthread_mutex_unlock(&raw mut o.m) };
        if got {
            WAIT_OBJECT_0
        } else {
            WAIT_TIMEOUT
        }
    }

    pub unsafe fn CloseHandle(h: *mut c_void) -> i32 {
        if h == (-1_isize as *mut c_void) || h == (-2_isize as *mut c_void) {
            return 1;
        }
        unsafe { win32_unref(h) }
    }

    pub unsafe fn handle_count(h: *mut c_void) -> u32 {
        if !is_valid_handle(h) {
            return 0;
        }
        unsafe { (*h.cast::<MnWin32Handle>()).refs.load(Ordering::Relaxed).max(0) as u32 }
    }

    pub unsafe fn Sleep(ms: u32) {
        unsafe { usleep(ms.saturating_mul(1000)) };
    }
}

pub use imp::*;
