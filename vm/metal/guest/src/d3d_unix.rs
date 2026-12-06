//! Guest Unix side of Direct3D forwarding (`vm/d3d/guest/unix.c`).

use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_int, c_void, CStr};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use crate::galloc::{mn_galloc, mn_glookup, mn_wm_wow64};
use crate::ghandles::{mn_gh_alloc, mn_gh_drop, mn_gh_release};
use crate::marshal::{mn_wm_guest_handle, mn_wm_pack_call, mn_wm_unpack_call, mn_wm_unwind};
use crate::types::{
    AlignU64, MnBlob, MnD3dActionsArgs, MnD3dArena, MnD3dArgs, MnD3dBlob, MnD3dBlobArgs,
    MnD3dDisplaysArgs, MnD3dNotify, MnD3dPiece, MnD3dProxyHdr, MnD3dQuery, MnD3dQueryArgs,
    MnD3dQueryReply, MnD3dWindow, MnHandle, MnNotify, MnNotifyRec, MnRegion, MnWmOut, NtStatus,
    MN_C32_IN, MN_C32_OUT, MN_C32_STRUCT, MN_D3D_ARENA_BYTES, MN_D3D_ARG_HANDOFF, MN_D3D_ARG_SYNC,
    MN_D3D_E_NOTIMPL, MN_D3D_E_OUTOFMEMORY, MN_D3D_FIRST, MN_D3D_NEED_ARENA, MN_D3D_OP_ACTIONS,
    MN_D3D_OP_ARENA, MN_D3D_OP_BLOB, MN_D3D_OP_DISPLAYS, MN_D3D_OP_DRAWABLES, MN_D3D_OP_LISTEN,
    MN_D3D_OP_NOTIFY, MN_D3D_OP_QUERY, MN_D3D_OP_RELEASE, MN_D3D_OP_SHOWN, MN_D3D_OP_TRACE,
    MN_D3D_OP_WINDOW, MN_D3D_PROXY_MAGIC, MN_EINVAL, MN_NOTIFY_BYTES, MN_NOTIFY_EVENT,
    MN_NOTIFY_SET, MN_NOTIFY_SLOTS, MN_OP_D3D, MN_OWN_PLUS1, MN_REC_MAX, MN_REC_SUBMIT,
    MN_REPLY_BYTES, MN_STATUS_INVALID_HANDLE, MN_STATUS_UNSUCCESSFUL, MN_WM_SUBMIT,
};
#[cfg(feature = "d3d-loopback")]
use crate::types::{
    MnWin32Handle, MN_WIN32_EVENT, MN_WIN32_FILE, MN_WIN32_RELAY, MN_WIN32_SEMAPHORE,
    MN_WIN32_THREAD,
};

const MIRROR_BYTES: u64 = 1u64 << 20;

#[cfg(all(target_os = "linux", feature = "transport"))]
mod tr_api {
    pub(super) use crate::transport::{
        mn_blob_alloc, mn_blob_alloc_low, mn_call_flush, mn_drained, mn_notify_wait, mn_open,
        mn_queue,
    };
}

#[cfg(all(not(test), not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::MnBlob;
    use core::ffi::{c_int, c_void};
    extern "C" {
        pub(super) fn mn_open() -> c_int;
        pub(super) fn mn_drained() -> c_int;
        pub(super) fn mn_blob_alloc(size: u64, b: *mut MnBlob) -> c_int;
        pub(super) fn mn_blob_alloc_low(size: u64, b: *mut MnBlob) -> c_int;
        pub(super) fn mn_queue(op: u32, p: *const c_void, len: u32) -> c_int;
        pub(super) fn mn_call_flush(
            op: u32,
            p: *const c_void,
            len: u32,
            reply: *mut c_void,
            cap: u32,
            reply_len: *mut u32,
        ) -> c_int;
        pub(super) fn mn_notify_wait(blob_id: u64, seen: u64, timeout_ms: c_int) -> c_int;
    }
}

#[cfg(all(test, not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::MnBlob;
    use core::ffi::{c_int, c_void};
    pub(super) unsafe fn mn_open() -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_drained() -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_blob_alloc(_size: u64, _b: *mut MnBlob) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_blob_alloc_low(_size: u64, _b: *mut MnBlob) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_queue(_op: u32, _p: *const c_void, _len: u32) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_call_flush(
        _op: u32,
        _p: *const c_void,
        _len: u32,
        _reply: *mut c_void,
        _cap: u32,
        _reply_len: *mut u32,
    ) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_notify_wait(_blob_id: u64, _seen: u64, _timeout_ms: c_int) -> c_int {
        0
    }
}

#[cfg(not(test))]
mod d3d_tables {
    use crate::types::{MnC32Call, MnWmCall};
    extern "C" {
        static mn_d3d_calls: [MnWmCall; 0];
        static mn_d3d_calls_count: u32;
        static mn_c32_calls: [MnC32Call; 0];
    }

    #[inline]
    pub(super) fn calls_count() -> usize {
        // SAFETY: Generated `mn_d3d_calls_count` static u32.
        unsafe { mn_d3d_calls_count as usize }
    }

    #[inline]
    pub(super) unsafe fn call_at(id: usize) -> &'static MnWmCall {
        // SAFETY: Caller ensures `id < calls_count()`.
        unsafe { &*(&raw const mn_d3d_calls).cast::<MnWmCall>().add(id) }
    }

    #[inline]
    pub(super) unsafe fn c32_at(id: usize) -> &'static MnC32Call {
        // SAFETY: Caller ensures `id < calls_count()`.
        unsafe { &*(&raw const mn_c32_calls).cast::<MnC32Call>().add(id) }
    }
}

#[cfg(test)]
mod d3d_tables {
    use crate::types::{MnC32Call, MnWmCall, MN_SP_NONE, MN_WM_REFUSED};
    use core::ptr;

    static EMPTY_CALL: MnWmCall = MnWmCall {
        name: ptr::null(),
        params_size: 0,
        mode: MN_WM_REFUSED,
        special: MN_SP_NONE,
        nfields: 0,
        refuse_status: 0,
        fields: ptr::null(),
        tables: ptr::null(),
    };
    static EMPTY_C32: MnC32Call = MnC32Call {
        refuse: 0,
        n: 0,
        members: ptr::null(),
    };

    #[inline]
    pub(super) fn calls_count() -> usize {
        0
    }
    #[inline]
    pub(super) unsafe fn call_at(_id: usize) -> &'static MnWmCall {
        &EMPTY_CALL
    }
    #[inline]
    pub(super) unsafe fn c32_at(_id: usize) -> &'static MnC32Call {
        &EMPTY_C32
    }
}

#[cfg(all(
    not(feature = "d3d-loopback"),
    not(all(test, not(feature = "stub-ntdll")))
))]
extern "C" {
    fn NtSetEvent(handle: *mut c_void, prev_state: *mut c_void) -> u32;
    fn NtClose(handle: *mut c_void) -> u32;
}

#[cfg(all(not(feature = "d3d-loopback"), test, not(feature = "stub-ntdll")))]
unsafe fn NtSetEvent(_handle: *mut c_void, _prev_state: *mut c_void) -> u32 {
    0
}

#[cfg(all(not(feature = "d3d-loopback"), test, not(feature = "stub-ntdll")))]
unsafe fn NtClose(_handle: *mut c_void) -> u32 {
    0
}

#[cfg(feature = "d3d-loopback")]
unsafe fn win32_is_handle(h: *mut c_void) -> bool {
    if h.is_null() || h as isize == -1 || h as isize == -2 {
        return false;
    }
    // SAFETY: Caller passes a native `MnWin32Handle` pointer.
    let k = unsafe { (*h.cast::<MnWin32Handle>()).kind };
    matches!(
        k,
        MN_WIN32_EVENT | MN_WIN32_SEMAPHORE | MN_WIN32_FILE | MN_WIN32_THREAD | MN_WIN32_RELAY
    )
}

#[cfg(feature = "d3d-loopback")]
unsafe fn win32_set_event(h: *mut c_void) -> i32 {
    if h.is_null() || h as isize == -1 || h as isize == -2 {
        return 0;
    }
    // SAFETY: Caller passes a valid `MnWin32Handle` pointer.
    unsafe {
        let o = &mut *h.cast::<MnWin32Handle>();
        if o.kind == MN_WIN32_RELAY {
            if let Some(relay) = o.relay {
                relay(o.relay_ctx);
            }
            return 1;
        }
        if o.kind != MN_WIN32_EVENT {
            return 0;
        }
        libc::pthread_mutex_lock(&raw mut o.m);
        o.count = 1;
        libc::pthread_cond_broadcast(&raw mut o.c);
        libc::pthread_mutex_unlock(&raw mut o.m);
        1
    }
}

#[cfg(feature = "d3d-loopback")]
unsafe fn win32_unref(h: *mut c_void) -> i32 {
    // SAFETY: Caller passes a valid `MnWin32Handle` pointer.
    unsafe {
        if !win32_is_handle(h) {
            return 0;
        }
        let o = &mut *h.cast::<MnWin32Handle>();
        if o.refs.fetch_sub(1, Ordering::AcqRel) != 1 {
            return 1;
        }
        match o.kind {
            MN_WIN32_FILE => {
                libc::close(o.fd);
            }
            MN_WIN32_RELAY => {
                if let Some(end) = o.relay_end {
                    end(o.relay_ctx);
                }
            }
            MN_WIN32_THREAD => {}
            _ => {
                libc::pthread_mutex_destroy(&raw mut o.m);
                libc::pthread_cond_destroy(&raw mut o.c);
            }
        }
        o.kind = 0;
        libc::free(h);
        1
    }
}

#[derive(Clone, Copy)]
struct Arena {
    blob: u64,
    offset: u64,
    len: u64,
    ptr: *mut u8,
}

impl Arena {
    const ZERO: Self = Self {
        blob: 0,
        offset: 0,
        len: 0,
        ptr: ptr::null_mut(),
    };
}

// SAFETY: `Arena.ptr` points into process-lifetime guest-host shared blob mappings.
unsafe impl Sync for Arena {}
// SAFETY: `Arena.ptr` points into process-lifetime guest-host shared blob mappings.
unsafe impl Send for Arena {}

struct ArenaState {
    arenas: [Arena; 256],
    narenas: usize,
    arena_bytes: u64,
}

static ARENA_STATE: Mutex<ArenaState> = Mutex::new(ArenaState {
    arenas: [Arena::ZERO; 256],
    narenas: 0,
    arena_bytes: 0,
});

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: Synchronized via `Once`, `EVENTS_READY`, or `TRACE_LOCK`.
unsafe impl<T> Sync for SyncCell<T> {}
impl<T> SyncCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }
    #[inline]
    fn get(&self) -> *mut T {
        self.0.get()
    }
}

static ONCE: Once = Once::new();
static READY: AtomicI32 = AtomicI32::new(0);
static THREAD_END: SyncCell<libc::pthread_key_t> = SyncCell::new(0);
static QUEUE_BLOB: SyncCell<MnBlob> = SyncCell::new(MnBlob {
    gem: 0,
    blob_id: AlignU64(0),
    size: AlignU64(0),
    ptr: ptr::null_mut(),
    low: 0,
});
static MIRROR_BLOB: SyncCell<MnBlob> = SyncCell::new(MnBlob {
    gem: 0,
    blob_id: AlignU64(0),
    size: AlignU64(0),
    ptr: ptr::null_mut(),
    low: 0,
});
static EVENTS_READY: AtomicBool = AtomicBool::new(false);

struct SpecialIds {
    d3d12_create_fence: u32,
    d3d11_create_fence: u32,
    get_pieces: u32,
    d3d11_map: u32,
    d3d10_buf_map: u32,
    d3d10_tex1d_map: u32,
    d3d10_tex2d_map: u32,
    d3d10_tex3d_map: u32,
    d3d12_map: u32,
}

static SPECIAL_IDS: OnceLock<SpecialIds> = OnceLock::new();

struct TraceState {
    counts: Vec<AtomicU64>,
    why: Vec<AtomicU32>,
}

static TRACE_STATE: OnceLock<TraceState> = OnceLock::new();
static TRACE_EXITS: AtomicU64 = AtomicU64::new(0);
static TRACE_SUBMITS: AtomicU64 = AtomicU64::new(0);
static TRACE_LOCK: Mutex<()> = Mutex::new(());
static FOREIGN_SAID: OnceLock<Vec<AtomicU64>> = OnceLock::new();
static REFUSED32_SAID: OnceLock<Vec<AtomicU64>> = OnceLock::new();

thread_local! {
    static BUFS: Cell<(*mut u8, *mut u8)> = const { Cell::new((ptr::null_mut(), ptr::null_mut())) };
    static LAST_ARENA: Cell<usize> = const { Cell::new(usize::MAX) };
    static FOREIGN: Cell<bool> = const { Cell::new(false) };
}

fn foreign_said_vec() -> &'static [AtomicU64] {
    FOREIGN_SAID.get_or_init(|| {
        let words = d3d_tables::calls_count().div_ceil(64).max(1);
        (0..words).map(|_| AtomicU64::new(0)).collect()
    })
}

fn refused32_said_vec() -> &'static [AtomicU64] {
    REFUSED32_SAID.get_or_init(|| {
        let words = d3d_tables::calls_count().div_ceil(64).max(1);
        (0..words).map(|_| AtomicU64::new(0)).collect()
    })
}

#[inline]
unsafe fn notify_next(n: *mut MnNotify, out: &mut MnNotifyRec) -> bool {
    // SAFETY: Caller guarantees `n` points to a valid `MnNotify` ring.
    unsafe {
        let n = &*n;
        let t = n.tail.0.load(Ordering::Relaxed);
        if t == n.head.0.load(Ordering::Acquire) {
            return false;
        }
        *out = n.recs[(t as usize) % MN_NOTIFY_SLOTS];
        n.tail.0.store(t + 1, Ordering::Release);
        true
    }
}

unsafe fn add_arena(want: u64) -> i32 {
    // SAFETY: Standard `getenv` check.
    unsafe {
        let no = libc::getenv(c"MN_D3D_NO_ARENAS".as_ptr());
        if !no.is_null() && *no as u8 == b'1' {
            return -1;
        }
    }
    let mut r = MnRegion::default();
    let len = want.max(MN_D3D_ARENA_BYTES);
    let mut id = 0u64;
    let mut a = MnD3dArena::default();
    let mut st = ARENA_STATE.lock().unwrap_or_else(|p| p.into_inner());
    // SAFETY: Valid local structs and pointers.
    unsafe {
        let mut blob_id = 0u64;
        let mut offset = 0u64;
        let mut ok = st.narenas < st.arenas.len()
            && mn_galloc(len, &raw mut r) == 0
            && mn_glookup(
                r.ptr,
                r.len.0,
                &raw mut id,
                &raw mut blob_id,
                &raw mut offset,
            ) == 0;
        a.blob_id = AlignU64(blob_id);
        a.offset = AlignU64(offset);
        a.len = r.len;
        let mut n = 0u32;
        if ok {
            ok = tr_api::mn_call_flush(
                MN_OP_D3D + MN_D3D_OP_ARENA,
                (&raw const a).cast(),
                size_of::<MnD3dArena>() as u32,
                ptr::null_mut(),
                0,
                &raw mut n,
            ) == 0;
        }
        if ok {
            let idx = st.narenas;
            st.arenas[idx] = Arena {
                blob: a.blob_id.0,
                offset: a.offset.0,
                len: a.len.0,
                ptr: r.ptr.cast(),
            };
            st.narenas += 1;
            st.arena_bytes += a.len.0;
        }
        if ok {
            0
        } else {
            -1
        }
    }
}

fn arena_ptr(blob: u64, offset: u64) -> *mut c_void {
    let cached = LAST_ARENA.with(Cell::get);
    let st = ARENA_STATE.lock().unwrap_or_else(|p| p.into_inner());
    if cached < st.narenas {
        let a = st.arenas[cached];
        if a.blob == blob && offset >= a.offset && offset < a.offset + a.len {
            // SAFETY: `offset - a.offset < a.len` within mapped arena blob.
            return unsafe { a.ptr.add((offset - a.offset) as usize).cast() };
        }
    }
    for (i, &a) in st.arenas.iter().take(st.narenas).enumerate() {
        if a.blob == blob && offset >= a.offset && offset < a.offset + a.len {
            LAST_ARENA.with(|c| c.set(i));
            // SAFETY: `offset - a.offset < a.len` within mapped arena blob.
            return unsafe { a.ptr.add((offset - a.offset) as usize).cast() };
        }
    }
    ptr::null_mut()
}

unsafe extern "C" fn proxy_handle(value: u64, h: *mut MnHandle) -> c_int {
    let p = (value as usize) as *const u8;
    // SAFETY: Caller guarantees `h` is writable and `value` is null or a guest proxy pointer.
    unsafe {
        if p.is_null() {
            *h = 0;
            return 0;
        }
        let magic_off = if mn_wm_wow64.load(Ordering::Relaxed) != 0 {
            4
        } else {
            offset_of!(MnD3dProxyHdr, magic)
        };
        let mut magic = 0u32;
        ptr::copy_nonoverlapping(p.add(magic_off), (&raw mut magic).cast::<u8>(), 4);
        if magic != MN_D3D_PROXY_MAGIC {
            FOREIGN.with(|c| c.set(true));
            return -1;
        }
        ptr::copy_nonoverlapping(
            p.add(offset_of!(MnD3dProxyHdr, handle)),
            h.cast::<u8>(),
            size_of::<MnHandle>(),
        );
    }
    0
}

extern "C" fn listener(_arg: *mut c_void) -> *mut c_void {
    // SAFETY: `QUEUE_BLOB` is populated before `listener` starts or `EVENTS_READY` becomes true.
    unsafe {
        let q = (*QUEUE_BLOB.get()).ptr.cast::<MnNotify>();
        let q_blob_id = (*QUEUE_BLOB.get()).blob_id.0;
        #[cfg(not(feature = "d3d-loopback"))]
        let mut last = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        loop {
            #[cfg(not(feature = "d3d-loopback"))]
            {
                let mut now = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now);
                if now.tv_sec - last.tv_sec >= 5 {
                    last = now;
                    trace_out();
                }
            }
            let mut r = MnNotifyRec::default();
            while notify_next(q, &mut r) {
                let ev = (r.value.0 as usize) as *mut c_void;
                if r.msg_type == MN_NOTIFY_SET {
                    #[cfg(feature = "d3d-loopback")]
                    win32_set_event(ev);
                    #[cfg(not(feature = "d3d-loopback"))]
                    NtSetEvent(ev, ptr::null_mut());
                    continue;
                }
                if r.msg_type != MN_NOTIFY_EVENT {
                    continue;
                }
                #[cfg(feature = "d3d-loopback")]
                {
                    win32_set_event(ev);
                    win32_unref(ev);
                }
                #[cfg(not(feature = "d3d-loopback"))]
                {
                    NtSetEvent(ev, ptr::null_mut());
                    NtClose(ev);
                }
            }
            let seen = (*q).tail.0.load(Ordering::Relaxed);
            tr_api::mn_notify_wait(q_blob_id, seen, 1000);
        }
    }
}

unsafe fn events() {
    let mut n = 0u32;
    // SAFETY: Initializes `QUEUE_BLOB` and `MIRROR_BLOB` once during `init()`.
    unsafe {
        if tr_api::mn_blob_alloc(MN_NOTIFY_BYTES as u64, QUEUE_BLOB.get()) != 0 {
            return;
        }
        let alloc_mirror = if mn_wm_wow64.load(Ordering::Relaxed) != 0 {
            tr_api::mn_blob_alloc_low(MIRROR_BYTES, MIRROR_BLOB.get())
        } else {
            tr_api::mn_blob_alloc(MIRROR_BYTES, MIRROR_BLOB.get())
        };
        if alloc_mirror != 0 {
            return;
        }
        let qb = &*QUEUE_BLOB.get();
        let mb = &*MIRROR_BLOB.get();
        ptr::write_bytes(qb.ptr.cast::<u8>(), 0, qb.size.0 as usize);
        ptr::write_bytes(mb.ptr.cast::<u8>(), 0, mb.size.0 as usize);
        let a = MnD3dNotify {
            queue_blob: qb.blob_id,
            mirror_blob: mb.blob_id,
            mirror_len: mb.size,
        };
        if tr_api::mn_call_flush(
            MN_OP_D3D + MN_D3D_OP_NOTIFY,
            (&raw const a).cast(),
            size_of::<MnD3dNotify>() as u32,
            ptr::null_mut(),
            0,
            &raw mut n,
        ) != 0
        {
            return;
        }
        #[cfg(feature = "d3d-loopback")]
        {
            let mut t: libc::pthread_t = core::mem::zeroed();
            if libc::pthread_create(&raw mut t, ptr::null(), listener, ptr::null_mut()) != 0 {
                return;
            }
            libc::pthread_detach(t);
        }
        EVENTS_READY.store(true, Ordering::Release);
    }
}

fn trace_out() {
    let Some(tr) = TRACE_STATE.get() else {
        return;
    };
    let _guard = TRACE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let arena_bytes = ARENA_STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .arena_bytes;
    let exits = TRACE_EXITS.load(Ordering::Relaxed);
    let submits = TRACE_SUBMITS.load(Ordering::Relaxed);
    let pid = unsafe { libc::getpid() };

    #[cfg(feature = "d3d-loopback")]
    let file_res = {
        // SAFETY: Standard `getenv`.
        let p = unsafe { libc::getenv(c"MN_D3D_LOOPBACK_TRACE".as_ptr()) };
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` is a valid C string from `getenv`.
            let path = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        }
    };

    #[cfg(not(feature = "d3d-loopback"))]
    let file_res = std::fs::File::create(format!("/mnt/share/traces/d3d-guest.{pid}.txt")).ok();

    let Some(mut f) = file_res else {
        return;
    };
    use std::io::Write;
    let _ = writeln!(f, "# process {pid}");
    let _ = writeln!(f, "# arenas {arena_bytes}");
    let _ = writeln!(f, "# exits {exits}\n# submits {submits}");
    for i in 0..tr.counts.len() {
        let count = tr.counts[i].load(Ordering::Relaxed);
        if count == 0 {
            continue;
        }
        // SAFETY: `i < d3d_tables::calls_count()`.
        let c = unsafe { d3d_tables::call_at(i) };
        let name = if c.name.is_null() {
            "?"
        } else {
            // SAFETY: `c.name` is a static C string.
            unsafe { CStr::from_ptr(c.name) }.to_str().unwrap_or("?")
        };
        let why_str = match tr.why[i].load(Ordering::Relaxed) {
            1 => " refused",
            2 => " unhandled",
            3 => " answered",
            _ => "",
        };
        let _ = writeln!(f, "{i} {name} {count}{why_str}");
    }
}

extern "C" fn trace_end() {
    trace_out();
}

#[cfg(target_os = "linux")]
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".fini_array")]
pub static MN_D3D_TRACE_END_ENTRY: extern "C" fn() = trace_end;

fn lookup_special_ids() -> SpecialIds {
    let mut ids = SpecialIds {
        d3d12_create_fence: u32::MAX,
        d3d11_create_fence: u32::MAX,
        get_pieces: u32::MAX,
        d3d11_map: u32::MAX,
        d3d10_buf_map: u32::MAX,
        d3d10_tex1d_map: u32::MAX,
        d3d10_tex2d_map: u32::MAX,
        d3d10_tex3d_map: u32::MAX,
        d3d12_map: u32::MAX,
    };
    let n = d3d_tables::calls_count();
    for i in 0..n {
        // SAFETY: `i < n`.
        let c = unsafe { d3d_tables::call_at(i) };
        if c.name.is_null() {
            continue;
        }
        // SAFETY: `c.name` is a valid static C string.
        let Ok(name) = unsafe { CStr::from_ptr(c.name) }.to_str() else {
            continue;
        };
        match name {
            "ID3D12Device::CreateFence" => ids.d3d12_create_fence = i as u32,
            "ID3D11Device5::CreateFence" => ids.d3d11_create_fence = i as u32,
            "IMTLD3D11ContextExt2::GetPieces" => ids.get_pieces = i as u32,
            "ID3D11DeviceContext::Map" => ids.d3d11_map = i as u32,
            "ID3D10Buffer::Map" => ids.d3d10_buf_map = i as u32,
            "ID3D10Texture1D::Map" => ids.d3d10_tex1d_map = i as u32,
            "ID3D10Texture2D::Map" => ids.d3d10_tex2d_map = i as u32,
            "ID3D10Texture3D::Map" => ids.d3d10_tex3d_map = i as u32,
            "ID3D12Resource::Map" => ids.d3d12_map = i as u32,
            _ => {}
        }
    }
    ids
}

fn ensure_init() {
    ONCE.call_once(|| {
        let _ = SPECIAL_IDS.get_or_init(lookup_special_ids);
        // SAFETY: `getenv`, `pthread_key_create`, `atexit`, and transport init.
        unsafe {
            let t = libc::getenv(c"MACNEUTRON_VM_D3D_TRACE".as_ptr());
            if !t.is_null() && *t as u8 == b'1' {
                let n = d3d_tables::calls_count();
                let _ = TRACE_STATE.set(TraceState {
                    counts: (0..n).map(|_| AtomicU64::new(0)).collect(),
                    why: (0..n).map(|_| AtomicU32::new(0)).collect(),
                });
            }
            #[cfg(not(target_os = "linux"))]
            libc::atexit(trace_end);
            libc::pthread_key_create(THREAD_END.get(), Some(libc::free));
            mn_wm_guest_handle.store(proxy_handle as *mut c_void, Ordering::Release);
            let mut r = tr_api::mn_open();
            if r == 0 {
                r = tr_api::mn_drained();
            }
            READY.store(r, Ordering::Release);
            if r == 0 {
                events();
            }
        }
    });
}

unsafe fn buffers() -> i32 {
    let (rec, _) = BUFS.with(Cell::get);
    if !rec.is_null() {
        return 0;
    }
    // SAFETY: Allocates per-thread `rec + reply` buffer freed on thread exit via `THREAD_END`.
    unsafe {
        let rec = libc::malloc((MN_REC_MAX as usize) + MN_REPLY_BYTES).cast::<u8>();
        if rec.is_null() {
            return -libc::ENOMEM;
        }
        let reply = rec.add(MN_REC_MAX as usize);
        libc::pthread_setspecific(*THREAD_END.get(), rec.cast());
        BUFS.with(|c| c.set((rec, reply)));
    }
    0
}

unsafe fn family(id: u32, params: *mut c_void, reply: *mut u8) -> i32 {
    let mut n = 0u32;
    // SAFETY: Caller guarantees `params` matches `id` and `reply` has `MN_REPLY_BYTES` bytes.
    unsafe {
        match id {
            MN_D3D_OP_RELEASE => {
                let mut h = 0u64;
                ptr::copy_nonoverlapping(params.cast::<u8>(), (&raw mut h).cast::<u8>(), 8);
                if mn_gh_release(h) < 0 {
                    return MN_STATUS_INVALID_HANDLE as i32;
                }
                tr_api::mn_queue(MN_OP_D3D + id, (&raw const h).cast(), 8)
            }
            MN_D3D_OP_QUERY => {
                let a = &mut *params.cast::<MnD3dQueryArgs>();
                let mut q = MnD3dQuery {
                    handle: a.handle,
                    iid: a.iid,
                    out: AlignU64(mn_gh_alloc(MN_OWN_PLUS1)),
                };
                if q.out.0 == 0 {
                    return MN_STATUS_UNSUCCESSFUL as i32;
                }
                let mut r = MnD3dQueryReply::default();
                let mut s = tr_api::mn_call_flush(
                    MN_OP_D3D + id,
                    (&raw const q).cast(),
                    size_of::<MnD3dQuery>() as u32,
                    (&raw mut r).cast(),
                    size_of::<MnD3dQueryReply>() as u32,
                    &raw mut n,
                );
                if s == 0 && (n as usize) != size_of::<MnD3dQueryReply>() {
                    s = MN_STATUS_UNSUCCESSFUL as i32;
                }
                if s != 0 || r.hr < 0 {
                    mn_gh_drop(q.out.0);
                    q.out = AlignU64(0);
                }
                a.out = q.out;
                a.hr = if s != 0 { 0 } else { r.hr };
                a.ifaces = r.ifaces;
                s
            }
            MN_D3D_OP_BLOB => {
                let a = &mut *params.cast::<MnD3dBlobArgs>();
                let mut at = 0u64;
                loop {
                    let b = MnD3dBlob {
                        handle: a.handle,
                        offset: AlignU64(at),
                        len: AlignU64(a.cap.0 - at),
                    };
                    let s = tr_api::mn_call_flush(
                        MN_OP_D3D + id,
                        (&raw const b).cast(),
                        size_of::<MnD3dBlob>() as u32,
                        reply.cast(),
                        MN_REPLY_BYTES as u32,
                        &raw mut n,
                    );
                    if s != 0 {
                        return s;
                    }
                    if n < 8 {
                        return MN_EINVAL;
                    }
                    let mut sz = 0u64;
                    ptr::copy_nonoverlapping(reply, (&raw mut sz).cast::<u8>(), 8);
                    a.size = AlignU64(sz);
                    if n > 8 {
                        let dst = (a.dst.0 as usize) as *mut u8;
                        ptr::copy_nonoverlapping(
                            reply.add(8),
                            dst.add(at as usize),
                            (n - 8) as usize,
                        );
                    }
                    at += (n - 8) as u64;
                    if n == 8 || at >= a.cap.0 {
                        return 0;
                    }
                }
            }
            MN_D3D_OP_WINDOW => {
                tr_api::mn_queue(MN_OP_D3D + id, params, size_of::<MnD3dWindow>() as u32)
            }
            MN_D3D_OP_DISPLAYS => {
                let d = &*params.cast::<MnD3dDisplaysArgs>();
                tr_api::mn_queue(MN_OP_D3D + id, (d.data.0 as usize) as *const c_void, d.len)
            }
            MN_D3D_OP_ACTIONS => {
                let a = &mut *params.cast::<MnD3dActionsArgs>();
                let mut got = 0u32;
                let s = tr_api::mn_call_flush(
                    MN_OP_D3D + id,
                    ptr::null(),
                    0,
                    (a.data.0 as usize) as *mut c_void,
                    a.cap,
                    &raw mut got,
                );
                a.len = if s != 0 { 0 } else { got.min(a.cap) };
                s
            }
            MN_D3D_OP_SHOWN => tr_api::mn_call_flush(
                MN_OP_D3D + id,
                params,
                size_of::<u64>() as u32,
                ptr::null_mut(),
                0,
                &raw mut n,
            ),
            MN_D3D_OP_DRAWABLES => {
                let val = if EVENTS_READY.load(Ordering::Acquire) {
                    (*MIRROR_BLOB.get()).ptr as usize as u64
                } else {
                    0
                };
                ptr::copy_nonoverlapping((&raw const val).cast::<u8>(), params.cast::<u8>(), 8);
                0
            }
            MN_D3D_OP_LISTEN => {
                if !EVENTS_READY.load(Ordering::Acquire) {
                    return MN_EINVAL;
                }
                listener(ptr::null_mut());
                0
            }
            MN_D3D_OP_TRACE => {
                let m = params.cast::<u32>();
                let call_id = *m as usize;
                let why_arg = *m.add(1);
                if let Some(tr) = TRACE_STATE.get() {
                    if call_id < tr.counts.len() {
                        let w = match why_arg {
                            2 => 3,
                            0 => 2,
                            _ => 1,
                        };
                        tr.why[call_id].store(w, Ordering::Relaxed);
                        tr.counts[call_id].fetch_add(1, Ordering::Relaxed);
                    }
                }
                0
            }
            _ => MN_EINVAL,
        }
    }
}

#[inline]
unsafe fn fence_slot(aux: *mut [AlignU64; 2]) {
    // SAFETY: `aux` points to valid `aux[2]` inside params struct.
    unsafe {
        let idx = (*aux)[0].0;
        let mb = &*MIRROR_BLOB.get();
        (*aux)[1] = if EVENTS_READY.load(Ordering::Acquire) && idx < mb.size.0 / 8 {
            AlignU64(mb.ptr.cast::<u64>().add(idx as usize) as usize as u64)
        } else {
            AlignU64(0)
        };
    }
}

#[inline]
unsafe fn map_address(aux: *mut [AlignU64; 2]) {
    // SAFETY: `aux` points to valid `[AlignU64; 2]`.
    unsafe {
        let a0 = (*aux)[0].0;
        let a1 = (*aux)[1].0;
        if a1 != u64::MAX && (a0 != 0 || a1 != 0) {
            (*aux)[0] = AlignU64(arena_ptr(a0, a1) as usize as u64);
        }
    }
}

/// Guest entry point for Direct3D forwarding (`slot 155` of `winemetal.so`).
///
/// # Safety
/// `args` must point to a valid `MnD3dArgs` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_d3d_unix_call(args: *mut c_void) -> i32 {
    ensure_init();
    let r = READY.load(Ordering::Acquire);
    if r != 0 {
        return r;
    }
    // SAFETY: Caller passes valid `MnD3dArgs` and per-method `params`.
    unsafe {
        if buffers() != 0 {
            return -libc::ENOMEM;
        }
        let (rec, reply) = BUFS.with(Cell::get);
        let a = &*args.cast::<MnD3dArgs>();
        let params = (a.params.0 as usize) as *mut c_void;
        if a.id < MN_D3D_FIRST {
            return family(a.id, params, reply);
        }
        let call_count = d3d_tables::calls_count();
        if (a.id as usize) >= call_count {
            return MN_EINVAL;
        }
        let c = d3d_tables::call_at(a.id as usize);
        if c.name.is_null() {
            return MN_EINVAL;
        }
        if let Some(tr) = TRACE_STATE.get() {
            tr.counts[a.id as usize].fetch_add(1, Ordering::Relaxed);
        }
        let ids = SPECIAL_IDS.get().unwrap();
        let mut tries = 0i32;
        loop {
            let mut o = core::mem::zeroed::<MnWmOut>();
            o.buf = rec;
            o.cap = MN_REC_MAX;
            let mut s: NtStatus = mn_wm_pack_call(c, params, &raw mut o);
            if FOREIGN.with(|f| f.replace(false)) {
                let said = foreign_said_vec();
                let word = (a.id as usize) / 64;
                let bit = 1u64 << (a.id % 64);
                if (said[word].fetch_or(bit, Ordering::Relaxed) & bit) == 0 {
                    let name = CStr::from_ptr(c.name).to_str().unwrap_or("?");
                    eprintln!("mn-d3d: {name}: an object argument isn't a forwarded one");
                }
            }
            if s != 0 {
                return s as i32;
            }
            let submit = c.mode == MN_WM_SUBMIT || (a.flags & MN_D3D_ARG_HANDOFF) != 0;
            if o.sync == 0 && !submit && (a.flags & MN_D3D_ARG_SYNC) == 0 {
                let rc = tr_api::mn_queue(MN_OP_D3D + a.id, rec.cast(), o.len);
                if rc != 0 {
                    mn_wm_unwind(&raw const o, 0);
                }
                return rc;
            }
            let mut n = 0u32;
            if TRACE_STATE.get().is_some() {
                if submit {
                    TRACE_SUBMITS.fetch_add(1, Ordering::Relaxed);
                } else {
                    TRACE_EXITS.fetch_add(1, Ordering::Relaxed);
                }
            }
            let rc = tr_api::mn_call_flush(
                (MN_OP_D3D + a.id) | if submit { MN_REC_SUBMIT } else { 0 },
                rec.cast(),
                o.len,
                reply.cast(),
                MN_REPLY_BYTES as u32,
                &raw mut n,
            );
            if rc != 0 {
                mn_wm_unwind(
                    &raw const o,
                    i32::from(rc != -libc::EIO && rc != -libc::ENODEV),
                );
                if rc != MN_D3D_NEED_ARENA {
                    return rc;
                }
                let mut want = 0u64;
                if (n as usize) >= size_of::<u64>() {
                    ptr::copy_nonoverlapping(reply, (&raw mut want).cast::<u8>(), 8);
                }
                tries += 1;
                if tries == 8 || add_arena(want) != 0 {
                    return MN_D3D_E_OUTOFMEMORY;
                }
                continue;
            }
            if o.sync == 0 {
                return 0;
            }
            s = mn_wm_unpack_call(c, params, &raw const o, reply.cast(), n);
            if s == 0 {
                let pbytes = params.cast::<u8>();
                let aux_off = (c.params_size as usize).saturating_sub(16);
                if a.id == ids.d3d12_create_fence || a.id == ids.d3d11_create_fence {
                    fence_slot(pbytes.add(aux_off).cast());
                } else if a.id == ids.get_pieces {
                    let mut count = 0u32;
                    let mut pieces_ptr = 0u64;
                    ptr::copy_nonoverlapping(pbytes.add(28), (&raw mut count).cast::<u8>(), 4);
                    ptr::copy_nonoverlapping(pbytes.add(32), (&raw mut pieces_ptr).cast::<u8>(), 8);
                    let pieces = (pieces_ptr as usize) as *mut MnD3dPiece;
                    if !pieces.is_null() {
                        let total = if count != 0 { count } else { 1 };
                        for i in 0..total {
                            let piece = &mut *pieces.add(i as usize);
                            if piece.blob.0 != 0 || piece.offset.0 != 0 {
                                let mut pair = [piece.blob, piece.offset];
                                map_address(&raw mut pair);
                                piece.blob = pair[0];
                            }
                        }
                    }
                } else if a.id == ids.d3d11_map
                    || a.id == ids.d3d10_buf_map
                    || a.id == ids.d3d10_tex1d_map
                    || a.id == ids.d3d10_tex2d_map
                    || a.id == ids.d3d10_tex3d_map
                {
                    map_address(pbytes.add(aux_off).cast());
                } else if a.id == ids.d3d12_map {
                    let mut data_ptr = 0u64;
                    ptr::copy_nonoverlapping(pbytes.add(32), (&raw mut data_ptr).cast::<u8>(), 8);
                    let at = (data_ptr as usize) as *mut AlignU64;
                    if !at.is_null() {
                        let mapped = arena_ptr((*at).0, (*at.add(1)).0);
                        *at = AlignU64(mapped as usize as u64);
                    }
                }
            }
            return s as i32;
        }
    }
}

unsafe fn refused32(id: u32) -> i32 {
    let said = refused32_said_vec();
    let word = (id as usize) / 64;
    let bit = 1u64 << (id % 64);
    if (said[word].fetch_or(bit, Ordering::Relaxed) & bit) == 0 {
        // SAFETY: `id < d3d_tables::calls_count()`.
        let c = unsafe { d3d_tables::call_at(id as usize) };
        let name = if c.name.is_null() {
            "?"
        } else {
            // SAFETY: `c.name` is a static C string.
            unsafe { CStr::from_ptr(c.name) }.to_str().unwrap_or("?")
        };
        eprintln!("mn-d3d: {name} is refused in a 32-bit process (not converted yet)");
    }
    ensure_init();
    if let Some(tr) = TRACE_STATE.get() {
        tr.why[id as usize].store(1, Ordering::Relaxed);
        tr.counts[id as usize].fetch_add(1, Ordering::Relaxed);
    }
    MN_D3D_E_NOTIMPL
}

/// Guest 32-bit (WoW64) entry point for Direct3D forwarding.
///
/// # Safety
/// `args` must point to a valid `MnD3dArgs` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_d3d_unix_call32(args: *mut c_void) -> i32 {
    // SAFETY: Caller passes valid `MnD3dArgs` and 32-bit converted buffers.
    unsafe {
        let a = &*args.cast::<MnD3dArgs>();
        let call_count = d3d_tables::calls_count();
        if a.id < MN_D3D_FIRST || (a.id as usize) >= call_count {
            return mn_d3d_unix_call(args);
        }
        let c = d3d_tables::c32_at(a.id as usize);
        if c.n == 0 {
            return if c.refuse != 0 {
                refused32(a.id)
            } else {
                mn_d3d_unix_call(args)
            };
        }
        if c.n > 16 {
            return refused32(a.id);
        }
        let params = (a.params.0 as usize) as *mut u8;
        let mut orig = [0u64; 16];
        let mut counts = [0u64; 16];
        let mut copies = [ptr::null_mut::<u8>(); 16];
        let mut s = 0i32;

        for i in 0..(c.n as usize) {
            let m = &*c.members.add(i);
            ptr::copy_nonoverlapping(
                params.add(m.offset as usize),
                (&raw mut orig[i]).cast::<u8>(),
                8,
            );
            counts[i] = 1;
            if m.count_offset >= 0 {
                let mut n = 0u64;
                if m.count_deref != 0 {
                    let mut at = 0u64;
                    let mut v = 0u32;
                    ptr::copy_nonoverlapping(
                        params.add(m.count_offset as usize),
                        (&raw mut at).cast::<u8>(),
                        8,
                    );
                    if at != 0 {
                        ptr::copy_nonoverlapping(
                            (at as usize) as *const u8,
                            (&raw mut v).cast::<u8>(),
                            4,
                        );
                    }
                    n = v as u64;
                } else {
                    ptr::copy_nonoverlapping(
                        params.add(m.count_offset as usize),
                        (&raw mut n).cast::<u8>(),
                        m.count_width as usize,
                    );
                }
                counts[i] = n;
            }
            if orig[i] == 0 || counts[i] == 0 {
                continue;
            }
            if counts[i] > (64u64 << 20) / (m.size64 as u64) {
                s = MN_D3D_E_OUTOFMEMORY;
                break;
            }
            let buf = libc::calloc(counts[i] as usize, m.size64 as usize).cast::<u8>();
            if buf.is_null() {
                s = MN_D3D_E_OUTOFMEMORY;
                break;
            }
            copies[i] = buf;
            let src = (orig[i] as usize) as *const u8;
            if (m.dir & MN_C32_IN) != 0 {
                for k in 0..counts[i] {
                    if m.kind == MN_C32_STRUCT {
                        if let Some(in_fn) = m.in_fn {
                            in_fn(
                                src.add((k * m.size32 as u64) as usize),
                                copies[i].add((k * m.size64 as u64) as usize),
                            );
                        }
                    } else {
                        let mut v = 0u32;
                        ptr::copy_nonoverlapping(
                            src.add((k * 4) as usize),
                            (&raw mut v).cast::<u8>(),
                            4,
                        );
                        let w = v as u64;
                        ptr::copy_nonoverlapping(
                            (&raw const w).cast::<u8>(),
                            copies[i].add((k * 8) as usize),
                            8,
                        );
                    }
                }
            }
            let to = copies[i] as usize as u64;
            ptr::copy_nonoverlapping(
                (&raw const to).cast::<u8>(),
                params.add(m.offset as usize),
                8,
            );
        }

        if s == 0 {
            s = mn_d3d_unix_call(args);
        }

        for i in 0..(c.n as usize) {
            let m = &*c.members.add(i);
            if copies[i].is_null() {
                continue;
            }
            if s == 0 && (m.dir & MN_C32_OUT) != 0 {
                for k in 0..counts[i] {
                    let to32 = ((orig[i] as usize) as *mut u8).add((k * m.size32 as u64) as usize);
                    if m.kind == MN_C32_STRUCT {
                        if let Some(out_fn) = m.out_fn {
                            out_fn(copies[i].add((k * m.size64 as u64) as usize), to32);
                        }
                    } else {
                        ptr::copy_nonoverlapping(copies[i].add((k * 8) as usize), to32, 4);
                    }
                }
            }
            ptr::copy_nonoverlapping(
                (&raw const orig[i]).cast::<u8>(),
                params.add(m.offset as usize),
                8,
            );
            libc::free(copies[i].cast());
        }
        s
    }
}
