//! Guest Unix side of Direct3D forwarding (`vm/d3d/guest/unix.c`).

use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_int, c_void, CStr};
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
    MnD3dQueryReply, MnD3dWindow, MnHandle, MnNotify, MnNotifyRec, MnRegion, MnWmCall, MnWmOut,
    NtStatus, MN_C32_IN, MN_C32_OUT, MN_C32_STRUCT, MN_D3D_ARENA_BYTES, MN_D3D_ARG_HANDOFF,
    MN_D3D_ARG_SYNC, MN_D3D_E_NOTIMPL, MN_D3D_E_OUTOFMEMORY, MN_D3D_FIRST, MN_D3D_NEED_ARENA,
    MN_D3D_OP_ACTIONS, MN_D3D_OP_ARENA, MN_D3D_OP_BLOB, MN_D3D_OP_DISPLAYS, MN_D3D_OP_DRAWABLES,
    MN_D3D_OP_LISTEN, MN_D3D_OP_NOTIFY, MN_D3D_OP_QUERY, MN_D3D_OP_RELEASE, MN_D3D_OP_SHOWN,
    MN_D3D_OP_TRACE, MN_D3D_OP_WINDOW, MN_D3D_PROXY_MAGIC, MN_EINVAL, MN_HK_D3D, MN_NOTIFY_BYTES,
    MN_NOTIFY_EVENT, MN_NOTIFY_SET, MN_NOTIFY_SLOTS, MN_OP_D3D, MN_OWN_PLUS1, MN_REC_MAX,
    MN_REC_SUBMIT, MN_REPLY_BYTES, MN_SP_NONE, MN_STATUS_INVALID_HANDLE, MN_STATUS_UNSUCCESSFUL,
    MN_WM_QUEUED, MN_WM_SUBMIT, WMF_HANDLE_IN,
};
#[cfg(feature = "d3d-loopback")]
use crate::types::{
    MnWin32Handle, MN_WIN32_EVENT, MN_WIN32_FILE, MN_WIN32_RELAY, MN_WIN32_SEMAPHORE,
    MN_WIN32_THREAD,
};

const MIRROR_BYTES: u64 = 1u64 << 20;

#[cfg(all(target_os = "linux", feature = "transport"))]
mod tr_api {
    use core::ffi::c_int;
    pub(super) use crate::transport::{
        mn_blob_alloc, mn_blob_alloc_low, mn_call_flush, mn_drained, mn_notify_wait, mn_open,
        mn_queue,
    };

    #[inline]
    pub(super) unsafe fn mn_queue_fast<F: FnOnce(*mut u8)>(op: u32, len: u32, fill: F) -> c_int {
        // SAFETY: Caller guarantees `fill` initializes `len` payload bytes in the reserved slot.
        unsafe { crate::transport::mn_queue_with(op, len, fill) }
    }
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

    #[inline]
    pub(super) unsafe fn mn_queue_fast<F: FnOnce(*mut u8)>(op: u32, len: u32, fill: F) -> c_int {
        let mut buf = [core::mem::MaybeUninit::<u8>::uninit(); super::FAST_CALL_MAX_PARAMS as usize];
        fill(buf.as_mut_ptr().cast::<u8>());
        // SAFETY: `fill` initialized `len <= FAST_CALL_MAX_PARAMS` bytes in `buf`.
        unsafe { mn_queue(op, buf.as_ptr().cast(), len) }
    }
}

#[cfg(all(test, not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::MnBlob;
    use core::cell::Cell;
    use core::ffi::{c_int, c_void};
    use core::ptr;

    #[cfg(feature = "ring")]
    pub(super) struct TestRingSink {
        pub v: crate::types::MnRingView,
        pub head: u64,
        pub seq: u64,
        pub on_full: Option<fn(&mut crate::types::MnRingView)>,
        pub flushes: u32,
        pub sync_calls: u32,
        pub last_sync_op: u32,
    }

    #[cfg(feature = "ring")]
    thread_local! {
        pub(super) static TEST_SINK: Cell<*mut TestRingSink> = const { Cell::new(ptr::null_mut()) };
    }

    pub(super) unsafe fn mn_open() -> c_int {
        0
    }
    pub(super) unsafe fn mn_drained() -> c_int {
        0
    }
    pub(super) unsafe fn mn_blob_alloc(_size: u64, _b: *mut MnBlob) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_blob_alloc_low(_size: u64, _b: *mut MnBlob) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_queue(op: u32, p: *const c_void, len: u32) -> c_int {
        // SAFETY: Caller guarantees `p` has `len` readable bytes if `len > 0`.
        unsafe {
            mn_queue_fast(op, len, |dst| {
                if len != 0 {
                    ptr::copy_nonoverlapping(p.cast::<u8>(), dst, len as usize);
                }
            })
        }
    }
    pub(super) unsafe fn mn_queue_fast<F: FnOnce(*mut u8)>(op: u32, len: u32, fill: F) -> c_int {
        #[cfg(feature = "ring")]
        {
            let sink = TEST_SINK.with(Cell::get);
            if !sink.is_null() {
                // SAFETY: `sink` points to an active `TestRingSink` for the duration of the test.
                let s = unsafe { &mut *sink };
                let mut rec;
                loop {
                    // SAFETY: `s.v` and `s.head` are valid.
                    rec = unsafe { crate::ring::mn_ring_reserve(&raw mut s.v, &raw mut s.head, len) };
                    if !rec.is_null() {
                        break;
                    }
                    s.flushes += 1;
                    let Some(on_full) = s.on_full else {
                        return -libc::ENOSPC;
                    };
                    on_full(&mut s.v);
                }
                s.seq += 1;
                // SAFETY: `rec` points to reserved slot of `len` bytes.
                unsafe {
                    (*rec).op = op;
                    (*rec).seq = crate::types::AlignU64(s.seq);
                    if len != 0 {
                        fill(rec.add(1).cast::<u8>());
                    }
                    crate::ring::mn_ring_publish(&raw mut s.v, s.head, None, ptr::null_mut());
                }
                return 0;
            }
        }
        let _ = (op, len, fill);
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_call_flush(
        op: u32,
        _p: *const c_void,
        _len: u32,
        _reply: *mut c_void,
        _cap: u32,
        reply_len: *mut u32,
    ) -> c_int {
        #[cfg(feature = "ring")]
        {
            let sink = TEST_SINK.with(Cell::get);
            if !sink.is_null() {
                // SAFETY: `sink` points to an active `TestRingSink`.
                let s = unsafe { &mut *sink };
                s.sync_calls += 1;
                s.last_sync_op = op;
                if !reply_len.is_null() {
                    // SAFETY: Caller guarantees `reply_len` is writable.
                    unsafe { *reply_len = 0 };
                }
                return 0;
            }
        }
        let _ = (op, reply_len);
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
    use crate::types::{
        MnC32Call, MnWmCall, MnWmField, MnWmTables, MN_D3D_FIRST, MN_HK_D3D, MN_SP_D3D, MN_SP_NONE,
        MN_WM_QUEUED, MN_WM_REFUSED, MN_WM_SUBMIT, MN_WM_SYNC, WMF_HANDLE_IN, WMF_HANDLE_OUT,
        WMF_IN,
    };
    use core::ptr;

    const MOCK_N: usize = (MN_D3D_FIRST as usize) + 9;

    pub(super) static MOCK_TABLES: MnWmTables = MnWmTables {
        nested: ptr::null(),
        unions: ptr::null(),
    };

    static MOCK_FIELDS_2_IN: [MnWmField; 2] = [
        MnWmField {
            offset: 0,
            kind: WMF_HANDLE_IN,
            hkind: MN_HK_D3D as u8,
            own: 0,
            flags: 0,
            size: 0,
            count_offset: 0,
            count_width: 0,
            nested: 0,
        },
        MnWmField {
            offset: 8,
            kind: WMF_HANDLE_IN,
            hkind: MN_HK_D3D as u8,
            own: 0,
            flags: 0,
            size: 0,
            count_offset: 0,
            count_width: 0,
            nested: 0,
        },
    ];

    static MOCK_FIELDS_1_IN: [MnWmField; 1] = [MnWmField {
        offset: 0,
        kind: WMF_HANDLE_IN,
        hkind: MN_HK_D3D as u8,
        own: 0,
        flags: 0,
        size: 0,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    }];

    static MOCK_FIELDS_PTR_IN: [MnWmField; 1] = [MnWmField {
        offset: 8,
        kind: WMF_IN,
        hkind: 0,
        own: 0,
        flags: 0,
        size: 16,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    }];

    static MOCK_FIELDS_OUT: [MnWmField; 1] = [MnWmField {
        offset: 8,
        kind: WMF_HANDLE_OUT,
        hkind: MN_HK_D3D as u8,
        own: 0,
        flags: 0,
        size: 0,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    }];

    static MOCK_FIELDS_5_IN: [MnWmField; 5] = [MOCK_FIELDS_1_IN[0]; 5];

    const fn empty_call() -> MnWmCall {
        MnWmCall {
            name: ptr::null(),
            params_size: 0,
            mode: MN_WM_REFUSED,
            special: MN_SP_NONE,
            nfields: 0,
            refuse_status: 0,
            fields: ptr::null(),
            tables: ptr::null(),
        }
    }

    static MOCK_CALLS: [MnWmCall; MOCK_N] = {
        let mut c = [empty_call(); MOCK_N];
        let base = MN_D3D_FIRST as usize;
        // +0: FastCall eligible (2 WMF_HANDLE_IN, 32B, queued)
        c[base] = MnWmCall {
            name: c"ID3D12GraphicsCommandList::DrawInstanced".as_ptr(),
            params_size: 32,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 2,
            refuse_status: 0,
            fields: MOCK_FIELDS_2_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +1: FastCall eligible with non-8-byte-aligned params_size (28B -> padded 32B)
        c[base + 1] = MnWmCall {
            name: c"ID3D12GraphicsCommandList::IASetPrimitiveTopology".as_ptr(),
            params_size: 28,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_1_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +2: excluded (MN_WM_SYNC)
        c[base + 2] = MnWmCall {
            name: c"ID3D12Device::SyncCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_1_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +3: excluded (WMF_IN pointer)
        c[base + 3] = MnWmCall {
            name: c"ID3D12GraphicsCommandList::PtrCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_PTR_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +4: excluded (params_size > 64)
        c[base + 4] = MnWmCall {
            name: c"ID3D12GraphicsCommandList::BigCall".as_ptr(),
            params_size: 72,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_1_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +5: excluded (WMF_HANDLE_OUT)
        c[base + 5] = MnWmCall {
            name: c"ID3D12Device::OutCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_OUT.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +6: excluded (nfields > 4)
        c[base + 6] = MnWmCall {
            name: c"ID3D12GraphicsCommandList::FiveHandles".as_ptr(),
            params_size: 40,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 5,
            refuse_status: 0,
            fields: MOCK_FIELDS_5_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +7: excluded (MN_WM_SUBMIT + MN_SP_D3D)
        c[base + 7] = MnWmCall {
            name: c"ID3D12CommandQueue::SubmitCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_SUBMIT,
            special: MN_SP_D3D,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_1_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +8: FastCall eligible with 0 fields (0B)
        c[base + 8] = MnWmCall {
            name: c"ID3D12Device::ZeroFields".as_ptr(),
            params_size: 16,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 0,
            refuse_status: 0,
            fields: ptr::null(),
            tables: &raw const MOCK_TABLES,
        };
        c
    };
    static EMPTY_C32: MnC32Call = MnC32Call {
        refuse: 0,
        n: 0,
        members: ptr::null(),
    };

    #[inline]
    pub(super) fn calls_count() -> usize {
        MOCK_N
    }
    #[inline]
    pub(super) unsafe fn call_at(id: usize) -> &'static MnWmCall {
        &MOCK_CALLS[id]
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

const FAST_CALL_MAX_PARAMS: u32 = 64;
const FAST_CALL_MAX_FIELDS: usize = 4;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct FastCall {
    ok: bool,
    nfields: u8,
    params_size: u8,
    padded_size: u8,
    offs: [u16; FAST_CALL_MAX_FIELDS],
}

fn classify_fast_call(c: &MnWmCall) -> FastCall {
    if c.name.is_null()
        || c.mode != MN_WM_QUEUED
        || c.special != MN_SP_NONE
        || c.params_size > FAST_CALL_MAX_PARAMS
        || usize::from(c.nfields) > FAST_CALL_MAX_FIELDS
    {
        return FastCall::default();
    }
    // SAFETY: `c.name` is a valid non-null static C string.
    if unsafe { *c.name as u8 } == b':' {
        return FastCall::default();
    }
    let nfields = usize::from(c.nfields);
    if nfields != 0 && (c.fields.is_null() || c.tables.is_null()) {
        return FastCall::default();
    }
    let mut offs = [0u16; FAST_CALL_MAX_FIELDS];
    if nfields != 0 {
        // SAFETY: `c.fields` is non-null and holds `c.nfields` static descriptor entries.
        let fields = unsafe { core::slice::from_raw_parts(c.fields, nfields) };
        for (j, f) in fields.iter().enumerate() {
            if f.kind != WMF_HANDLE_IN
                || u32::from(f.hkind) != MN_HK_D3D
                || usize::from(f.offset) + size_of::<MnHandle>() > c.params_size as usize
            {
                return FastCall::default();
            }
            offs[j] = f.offset;
        }
    }
    FastCall {
        ok: true,
        nfields: c.nfields as u8,
        params_size: c.params_size as u8,
        padded_size: ((c.params_size + 7) & !7) as u8,
        offs,
    }
}

static FAST_CALLS: OnceLock<Vec<FastCall>> = OnceLock::new();

fn build_fast_calls() -> Vec<FastCall> {
    let n = d3d_tables::calls_count();
    let mut v = vec![FastCall::default(); n];
    for (i, slot) in v.iter_mut().enumerate().skip(MN_D3D_FIRST as usize) {
        // SAFETY: `i < d3d_tables::calls_count()`.
        let c = unsafe { d3d_tables::call_at(i) };
        *slot = classify_fast_call(c);
    }
    v
}

unsafe fn report_foreign(id: u32, name_ptr: *const c_char) {
    let said = foreign_said_vec();
    let word = (id as usize) / 64;
    let bit = 1u64 << (id % 64);
    if (said[word].fetch_or(bit, Ordering::Relaxed) & bit) == 0 {
        // SAFETY: `name_ptr` is a static C string from `MnWmCall`.
        let name = unsafe { CStr::from_ptr(name_ptr) }.to_str().unwrap_or("?");
        eprintln!("mn-d3d: {name}: an object argument isn't a forwarded one");
    }
}

#[inline]
unsafe fn fast_queued_call(id: u32, c: &MnWmCall, fc: &FastCall, params: *mut c_void) -> i32 {
    let pbytes = params.cast::<u8>();
    let mut handles = [0u64; FAST_CALL_MAX_FIELDS];
    // SAFETY: `fc.ok` guarantees every `fc.offs[j] + 8 <= fc.params_size` and `params` is valid for `fc.params_size` bytes.
    unsafe {
        for (j, &off) in fc.offs[..usize::from(fc.nfields)].iter().enumerate() {
            let mut v = 0u64;
            ptr::copy_nonoverlapping(pbytes.add(usize::from(off)), (&raw mut v).cast::<u8>(), 8);
            if proxy_handle(v, &raw mut handles[j]) != 0 {
                if FOREIGN.with(|f| f.replace(false)) {
                    report_foreign(id, c.name);
                }
                return MN_STATUS_INVALID_HANDLE as i32;
            }
        }
        tr_api::mn_queue_fast(MN_OP_D3D + id, u32::from(fc.padded_size), |dst| {
            let n = usize::from(fc.params_size);
            if n != 0 {
                ptr::copy_nonoverlapping(pbytes, dst, n);
            }
            let pad = usize::from(fc.padded_size) - n;
            if pad != 0 {
                ptr::write_bytes(dst.add(n), 0, pad);
            }
            for (j, &off) in fc.offs[..usize::from(fc.nfields)].iter().enumerate() {
                ptr::copy_nonoverlapping(
                    (&raw const handles[j]).cast::<u8>(),
                    dst.add(usize::from(off)),
                    size_of::<MnHandle>(),
                );
            }
        })
    }
}

fn ensure_init() {
    ONCE.call_once(|| {
        let _ = SPECIAL_IDS.get_or_init(lookup_special_ids);
        let _ = FAST_CALLS.get_or_init(build_fast_calls);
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
        let a = &*args.cast::<MnD3dArgs>();
        let params = (a.params.0 as usize) as *mut c_void;
        if a.id < MN_D3D_FIRST {
            if buffers() != 0 {
                return -libc::ENOMEM;
            }
            let (_, reply) = BUFS.with(Cell::get);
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
        let fc = FAST_CALLS
            .get_or_init(build_fast_calls)
            .get(a.id as usize)
            .copied()
            .unwrap_or_default();
        if fc.ok && (a.flags & (MN_D3D_ARG_HANDOFF | MN_D3D_ARG_SYNC)) == 0 {
            return fast_queued_call(a.id, c, &fc, params);
        }
        if buffers() != 0 {
            return -libc::ENOMEM;
        }
        let (rec, reply) = BUFS.with(Cell::get);
        let ids = SPECIAL_IDS.get().unwrap();
        let mut tries = 0i32;
        loop {
            let mut o = MnWmOut::new(rec, MN_REC_MAX);
            let mut s: NtStatus = mn_wm_pack_call(c, params, &raw mut o);
            if FOREIGN.with(|f| f.replace(false)) {
                report_foreign(a.id, c.name);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        MnWmField, MN_SP_D3D, MN_WM_REFUSED, MN_WM_SYNC, WMF_HANDLE_OUT, WMF_IN,
    };

    #[test]
    fn fast_call_classification_enforces_all_preconditions() {
        let base = MN_D3D_FIRST as usize;
        let fast = build_fast_calls();
        assert_eq!(
            fast[base],
            FastCall {
                ok: true,
                nfields: 2,
                params_size: 32,
                padded_size: 32,
                offs: [0, 8, 0, 0],
            }
        );
        assert_eq!(
            fast[base + 1],
            FastCall {
                ok: true,
                nfields: 1,
                params_size: 28,
                padded_size: 32,
                offs: [0, 0, 0, 0],
            }
        );
        assert!(!fast[base + 2].ok, "MN_WM_SYNC must be excluded");
        assert!(!fast[base + 3].ok, "WMF_IN must be excluded");
        assert!(!fast[base + 4].ok, "params_size > 64 must be excluded");
        assert!(!fast[base + 5].ok, "WMF_HANDLE_OUT must be excluded");
        assert!(!fast[base + 6].ok, "nfields > 4 must be excluded");
        assert!(!fast[base + 7].ok, "MN_WM_SUBMIT / special must be excluded");
        assert_eq!(
            fast[base + 8],
            FastCall {
                ok: true,
                nfields: 0,
                params_size: 16,
                padded_size: 16,
                offs: [0, 0, 0, 0],
            }
        );

        let f_other_hkind = MnWmField {
            offset: 0,
            kind: WMF_HANDLE_IN,
            hkind: 1,
            own: 0,
            flags: 0,
            size: 0,
            count_offset: 0,
            count_width: 0,
            nested: 0,
        };
        let mut c = MnWmCall {
            name: c"::ExportedQueued".as_ptr(),
            params_size: 16,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: &raw const f_other_hkind,
            tables: &raw const d3d_tables::MOCK_TABLES,
        };
        assert!(!classify_fast_call(&c).ok, "::Export must be excluded");
        c.name = c"ID3D12Device::NonD3dHandle".as_ptr();
        assert!(!classify_fast_call(&c).ok, "non-MN_HK_D3D must be excluded");

        let f_d3d = MnWmField {
            hkind: MN_HK_D3D as u8,
            ..f_other_hkind
        };
        c.fields = &raw const f_d3d;
        c.tables = ptr::null();
        assert!(
            !classify_fast_call(&c).ok,
            "null tables with WMF_HANDLE_IN must be excluded"
        );
        c.tables = &raw const d3d_tables::MOCK_TABLES;
        c.mode = MN_WM_REFUSED;
        assert!(!classify_fast_call(&c).ok, "MN_WM_REFUSED must be excluded");
        c.mode = MN_WM_SYNC;
        assert!(!classify_fast_call(&c).ok, "MN_WM_SYNC must be excluded");
        c.mode = MN_WM_QUEUED;
        c.special = MN_SP_D3D;
        assert!(!classify_fast_call(&c).ok, "MN_SP_D3D must be excluded");
        c.special = MN_SP_NONE;
        c.params_size = 4;
        assert!(
            !classify_fast_call(&c).ok,
            "handle offset + 8 > params_size must be excluded"
        );
        let _ = (WMF_HANDLE_OUT, WMF_IN);
    }

    #[cfg(feature = "ring")]
    #[test]
    fn fast_call_ring_matches_mn_wm_pack_call_and_handles_wrap_and_full_flush() {
        use crate::ring::{mn_ring_done, mn_ring_next, mn_ring_try_park, mn_ring_view_init};
        use crate::types::{MN_OP_WRAP, MN_RING_BLOB_BYTES, MN_RING_BYTES};

        #[repr(C)]
        struct TwoHandleParams {
            self_proxy: u64,
            arg_proxy: u64,
            count: u32,
            instance_count: u32,
            start_vertex: u32,
            start_instance: u32,
        }

        #[repr(C)]
        struct UnalignedParams {
            self_proxy: u64,
            topology: u32,
            flag: u32,
            val0: u64,
            val1: u32,
            trailing_garbage: u32,
        }

        #[repr(C)]
        struct ZeroFieldParams {
            a: u64,
            b: u64,
        }

        #[repr(C)]
        struct FakeProxy {
            vtbl: *const c_void,
            magic: u32,
            iface: i32,
            handle: u64,
            obj: *mut c_void,
        }

        let proxy_a = FakeProxy {
            vtbl: ptr::null(),
            magic: MN_D3D_PROXY_MAGIC,
            iface: 1,
            handle: 0x1111_2222_3333_4444,
            obj: ptr::null_mut(),
        };
        let proxy_b = FakeProxy {
            vtbl: ptr::null(),
            magic: MN_D3D_PROXY_MAGIC,
            iface: 2,
            handle: 0x5555_6666_7777_8888,
            obj: ptr::null_mut(),
        };

        let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
        // SAFETY: Aligned ring blob freed at end of test.
        unsafe {
            let raw = std::alloc::alloc_zeroed(layout);
            assert!(!raw.is_null());

            let mut sink = tr_api::TestRingSink {
                v: core::mem::zeroed(),
                head: 0,
                seq: 0,
                on_full: None,
                flushes: 0,
                sync_calls: 0,
                last_sync_op: 0,
            };
            mn_ring_view_init(&raw mut sink.v, raw.cast());
            // Dirty the ring data region so unwritten tail padding bytes are caught immediately.
            ptr::write_bytes(sink.v.data, 0xCC, MN_RING_BYTES);
            let mut cons = core::mem::zeroed::<crate::types::MnRingView>();
            mn_ring_view_init(&raw mut cons, raw.cast());
            let mut cons_tail = 0u64;

            assert_eq!(mn_ring_try_park(&raw mut cons, cons_tail), 1);

            struct SinkGuard;
            impl Drop for SinkGuard {
                fn drop(&mut self) {
                    tr_api::TEST_SINK.with(|c| c.set(ptr::null_mut()));
                }
            }
            tr_api::TEST_SINK.with(|c| c.set(&raw mut sink));
            let _guard = SinkGuard;

            // 1. Two-handle queued FastCall vs mn_wm_pack_call byte-for-byte comparison.
            let mut p1 = TwoHandleParams {
                self_proxy: (&raw const proxy_a).expose_provenance() as u64,
                arg_proxy: (&raw const proxy_b).expose_provenance() as u64,
                count: 36,
                instance_count: 4,
                start_vertex: 12,
                start_instance: 1,
            };
            let p1_ptr = &raw mut p1;
            let mut args1 = MnD3dArgs {
                id: MN_D3D_FIRST,
                flags: 0,
                params: AlignU64(p1_ptr.expose_provenance() as u64),
            };
            assert_eq!(mn_d3d_unix_call((&raw mut args1).cast()), 0);

            let mut slow_buf1 = [0xAAu8; 64];
            let mut slow_out1 = MnWmOut::new(slow_buf1.as_mut_ptr(), 64);
            assert_eq!(
                mn_wm_pack_call(
                    d3d_tables::call_at(MN_D3D_FIRST as usize),
                    p1_ptr.cast(),
                    &raw mut slow_out1,
                ),
                0
            );
            assert_eq!(slow_out1.len, 32);

            let got1 = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got1.is_null());
            assert_eq!((*got1).op, MN_OP_D3D + MN_D3D_FIRST);
            assert_eq!((*got1).len, slow_out1.len);
            assert_eq!((*got1).seq.0, 1);
            assert_eq!(
                core::slice::from_raw_parts(cons.payload, (*got1).len as usize),
                &slow_buf1[..slow_out1.len as usize]
            );
            assert_eq!(
                (*sink.v.hdr).parked.0.load(Ordering::Relaxed),
                1,
                "drained publish must not touch parked"
            );
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 2. Unaligned 28-byte params_size + null optional handle + zero-padded tail.
            let mut p2 = UnalignedParams {
                self_proxy: (&raw const proxy_a).expose_provenance() as u64,
                topology: 4,
                flag: 1,
                val0: 0xDEAD_BEEF_CAFE_BABE,
                val1: 77,
                trailing_garbage: 0xFFFF_FFFF,
            };
            let p2_ptr = &raw mut p2;
            let mut args2 = MnD3dArgs {
                id: MN_D3D_FIRST + 1,
                flags: 0,
                params: AlignU64(p2_ptr.expose_provenance() as u64),
            };
            assert_eq!(mn_d3d_unix_call((&raw mut args2).cast()), 0);

            let mut slow_buf2 = [0xAAu8; 64];
            let mut slow_out2 = MnWmOut::new(slow_buf2.as_mut_ptr(), 64);
            assert_eq!(
                mn_wm_pack_call(
                    d3d_tables::call_at((MN_D3D_FIRST + 1) as usize),
                    p2_ptr.cast(),
                    &raw mut slow_out2,
                ),
                0
            );
            assert_eq!(slow_out2.len, 32);

            let got2 = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got2.is_null());
            assert_eq!((*got2).op, MN_OP_D3D + MN_D3D_FIRST + 1);
            assert_eq!((*got2).len, 32);
            assert_eq!((*got2).seq.0, 2);
            let wire2 = core::slice::from_raw_parts(cons.payload, 32);
            assert_eq!(wire2, &slow_buf2[..32]);
            assert_eq!(&wire2[28..32], &[0, 0, 0, 0]);
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 3. Null handle in optional arg + zero-field FastCall.
            (*p1_ptr).arg_proxy = 0;
            assert_eq!(mn_d3d_unix_call((&raw mut args1).cast()), 0);
            let got3 = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got3.is_null());
            assert_eq!((*got3).seq.0, 3);
            let mut translated_null = 1u64;
            ptr::copy_nonoverlapping(cons.payload.add(8), (&raw mut translated_null).cast::<u8>(), 8);
            assert_eq!(translated_null, 0);
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            let mut p8 = ZeroFieldParams { a: 42, b: 99 };
            let mut args8 = MnD3dArgs {
                id: MN_D3D_FIRST + 8,
                flags: 0,
                params: AlignU64((&raw mut p8).expose_provenance() as u64),
            };
            assert_eq!(mn_d3d_unix_call((&raw mut args8).cast()), 0);
            let got4 = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got4.is_null());
            assert_eq!((*got4).seq.0, 4);
            assert_eq!((*got4).len, 16);
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 4. Ring wrap: advance head/tail to 32 bytes before MN_RING_BYTES so 32-byte payload (48B rec) wraps.
            let near_end = (MN_RING_BYTES as u64) - 32;
            sink.head = near_end;
            cons_tail = near_end;
            (*sink.v.hdr).tail.0.store(near_end, Ordering::Release);
            (*sink.v.hdr).head.0.store(near_end, Ordering::Release);
            sink.v.seen.0 = near_end;
            cons.seen.0 = near_end;

            (*p1_ptr).arg_proxy = (&raw const proxy_b).expose_provenance() as u64;
            assert_eq!(mn_d3d_unix_call((&raw mut args1).cast()), 0);
            let wrap_hdr = &*sink.v.data.add(near_end as usize).cast::<crate::types::MnRec>();
            assert_eq!(wrap_hdr.op, MN_OP_WRAP);

            let got_wrap = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got_wrap.is_null());
            assert_eq!((*got_wrap).op, MN_OP_D3D + MN_D3D_FIRST);
            assert_eq!((*got_wrap).seq.0, 5);
            assert_eq!(
                core::slice::from_raw_parts(cons.payload, 32),
                &slow_buf1[..32]
            );
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 5. Ring full -> flush fallback advances tail and retries without dropping/reordering.
            fn drain_on_full(v: &mut crate::types::MnRingView) {
                // SAFETY: `v.hdr` is valid; test helper advances consumer tail to current head.
                unsafe {
                    let h = (*v.hdr).head.0.load(Ordering::Acquire);
                    (*v.hdr).tail.0.store(h, Ordering::Release);
                }
            }
            sink.on_full = Some(drain_on_full);
            let full_head = cons_tail + (MN_RING_BYTES as u64) - 16;
            sink.head = full_head;
            sink.v.seen.0 = cons_tail;
            (*sink.v.hdr).tail.0.store(cons_tail, Ordering::Release);
            (*sink.v.hdr).head.0.store(full_head, Ordering::Release);

            assert_eq!(mn_d3d_unix_call((&raw mut args1).cast()), 0);
            assert_eq!(sink.flushes, 1);
            assert_eq!(sink.seq, 6);

            // Advance consumer past the simulated full gap to read seq 6.
            cons_tail = full_head;
            cons.seen.0 = full_head;
            let got_after_flush = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got_after_flush.is_null());
            assert_eq!((*got_after_flush).seq.0, 6);
            assert_eq!(
                core::slice::from_raw_parts(cons.payload, 32),
                &slow_buf1[..32]
            );
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 6. MN_D3D_ARG_SYNC / MN_D3D_ARG_HANDOFF bypass FastCall to slow path.
            args1.flags = MN_D3D_ARG_SYNC;
            assert_eq!(mn_d3d_unix_call((&raw mut args1).cast()), 0);
            assert_eq!(sink.sync_calls, 1);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST);

            args1.flags = MN_D3D_ARG_HANDOFF;
            assert_eq!(mn_d3d_unix_call((&raw mut args1).cast()), 0);
            assert_eq!(sink.sync_calls, 2);
            assert_eq!(sink.last_sync_op, (MN_OP_D3D + MN_D3D_FIRST) | MN_REC_SUBMIT);

            // 7. Foreign (non-proxy) handle returns MN_STATUS_INVALID_HANDLE without advancing head/seq.
            let head_before = sink.head;
            let seq_before = sink.seq;
            let mut foreign = 0xDEAD_BEEFu64;
            (*p1_ptr).self_proxy = (&raw mut foreign).expose_provenance() as u64;
            args1.flags = 0;
            assert_eq!(
                mn_d3d_unix_call((&raw mut args1).cast()),
                MN_STATUS_INVALID_HANDLE as i32
            );
            assert_eq!(sink.head, head_before);
            assert_eq!(sink.seq, seq_before);

            std::alloc::dealloc(raw, layout);
        }
    }
}
