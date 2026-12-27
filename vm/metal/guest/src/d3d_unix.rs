//! Guest Unix side of Direct3D forwarding (`vm/d3d/guest/unix.c`).

use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_int, c_void, CStr};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::galloc::{mn_galloc, mn_glookup, mn_wm_wow64};
use crate::ghandles::{mn_gh_alloc, mn_gh_drop, mn_gh_release};
use crate::marshal::{mn_wm_guest_handle, mn_wm_pack_call, mn_wm_unpack_call, mn_wm_unwind};
use crate::types::{
    AlignU64, MnBlob, MnD3dActionsArgs, MnD3dArena, MnD3dArgs, MnD3dBlob, MnD3dBlobArgs,
    MnD3dDisplaysArgs, MnD3dNotify, MnD3dPiece, MnD3dProxyHdr, MnD3dQuery, MnD3dQueryArgs,
    MnD3dQueryReply, MnD3dWindow, MnHandle, MnNotify, MnNotifyRec, MnRegion, MnWmCall, MnWmOut,
    NtStatus, MN_C32_IN, MN_C32_OUT, MN_C32_STRUCT, MN_D3D_ARENA_BYTES, MN_D3D_ARG_ASYNC,
    MN_D3D_ARG_HANDOFF, MN_D3D_ARG_SYNC, MN_D3D_E_NOTIMPL, MN_D3D_E_OUTOFMEMORY, MN_D3D_FIRST,
    MN_D3D_NEED_ARENA, MN_D3D_OP_ACTIONS, MN_D3D_OP_ARENA, MN_D3D_OP_BLOB, MN_D3D_OP_DISPLAYS,
    MN_D3D_OP_DRAWABLES, MN_D3D_OP_LISTEN, MN_D3D_OP_NOTIFY, MN_D3D_OP_QUERY, MN_D3D_OP_RELEASE,
    MN_D3D_OP_SHOWN, MN_D3D_OP_TRACE, MN_D3D_OP_WINDOW, MN_D3D_PROXY_MAGIC, MN_EINVAL, MN_HK_D3D,
    MN_NOTIFY_BYTES, MN_NOTIFY_EVENT, MN_NOTIFY_SET, MN_NOTIFY_SLOTS, MN_OP_D3D, MN_OWN_PLUS1,
    MN_REC_MAX, MN_REC_SUBMIT, MN_REPLY_BYTES, MN_SP_NONE, MN_STATUS_INVALID_HANDLE,
    MN_STATUS_UNSUCCESSFUL, MN_WM_LOCAL, MN_WM_QUEUED, MN_WM_REFUSED, MN_WM_SUBMIT, MN_WM_SYNC,
    WMF_HANDLE_IN,
};
use crate::types::{
    MnRingView, MN_REC_SYNC, MN_STATUS_BUFFER_TOO_SMALL, WMF_BLOB_PTR, WMF_IN, WMF_INOUT,
    WMF_OUT, WMF_STR_IN, WMF_UNION, WMF_WSTR_IN,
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
    // G1: two-phase direct packing over the real thread ring.
    pub(super) use crate::transport::mn_pack_send;

    #[inline]
    pub(super) unsafe fn mn_queue_fast<F: FnOnce(*mut u8)>(op: u32, len: u32, fill: F) -> c_int {
        // SAFETY: Caller guarantees `fill` initializes `len` payload bytes in the reserved slot.
        unsafe { crate::transport::mn_queue_with(op, len, fill) }
    }
}

#[cfg(all(not(test), not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::{MnBlob, MnRingView};
    use core::ffi::{c_int, c_void};
    use core::ptr;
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
        pub(super) fn mn_flush();
        /// G1 loopback-only accessor (`vm/d3d/tests/loopback.c`): the calling thread's
        /// ring view, producer head, and record counter (nulls without a ring).
        pub(super) fn mn_loopback_ring(
            v: *mut *mut MnRingView,
            head: *mut *mut u64,
            seq: *mut *mut u64,
        ) -> c_int;
    }

    #[inline]
    pub(super) unsafe fn mn_queue_fast<F: FnOnce(*mut u8)>(op: u32, len: u32, fill: F) -> c_int {
        let mut buf = [core::mem::MaybeUninit::<u8>::uninit(); super::FAST_CALL_MAX_PARAMS as usize];
        fill(buf.as_mut_ptr().cast::<u8>());
        // SAFETY: `fill` initialized `len <= FAST_CALL_MAX_PARAMS` bytes in `buf`.
        unsafe { mn_queue(op, buf.as_ptr().cast(), len) }
    }

    /// G1: two-phase direct packing over the loopback transport. The loopback rings are
    /// drained (`mn_flush` runs the ring synchronously), so a sync record's reply is
    /// available right after the flush — mirroring `loopback.c`'s `mn_call_flush`.
    pub(super) unsafe fn mn_pack_send<F>(min_cap: u32, mut pack: F) -> c_int
    where
        F: FnMut(*mut u8, u32) -> super::PackDecision,
    {
        let mut v: *mut MnRingView = ptr::null_mut();
        let mut head: *mut u64 = ptr::null_mut();
        let mut seq: *mut u64 = ptr::null_mut();
        // SAFETY: The accessor writes valid out-params; it leaves them null without a ring.
        unsafe { mn_loopback_ring(&raw mut v, &raw mut head, &raw mut seq) };
        if v.is_null() || head.is_null() || seq.is_null() {
            return -libc::ENODEV;
        }        super::pack_send_proto(
            v,
            head,
            seq,
            min_cap,
            || {
                // SAFETY: `mn_flush` runs this thread's loopback ring (a no-op without one).
                unsafe { mn_flush() };
                true
            },
            |v, head| {
                // SAFETY: `v` is the loopback ring view; drained publish (no wake).
                unsafe { crate::ring::mn_ring_publish(v, head, None, ptr::null_mut()) };
            },
            |v, seq, _op| {
                // SAFETY: `v` is the loopback ring view; the flush ran the ring
                // synchronously, so `done_seq` is final for this record.
                unsafe {
                    mn_flush();
                    (*(*v).hdr).done_seq.0.load(core::sync::atomic::Ordering::Acquire) >= seq
                }
            },
            &mut pack,
        )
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
        pub sync_reply_len: u32,
    }

    #[cfg(feature = "ring")]
    thread_local! {
        pub(super) static TEST_SINK: Cell<*mut TestRingSink> = const { Cell::new(ptr::null_mut()) };
    }

    /// Commits one record to the sink's ring (reserve → fill → publish), like the real
    /// transport's `put_with`. Returns `-ENOSPC` when the ring is full without an
    /// `on_full` drain hook.
    #[cfg(feature = "ring")]
    unsafe fn sink_commit(s: &mut TestRingSink, op: u32, p: *const c_void, len: u32) -> c_int {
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
        // SAFETY: `rec` points to a reserved slot of `len` bytes; `p` has `len` readable bytes.
        unsafe {
            (*rec).op = op;
            (*rec).seq = crate::types::AlignU64(s.seq);
            if len != 0 {
                ptr::copy_nonoverlapping(p.cast::<u8>(), rec.add(1).cast::<u8>(), len as usize);
            }
            crate::ring::mn_ring_publish(&raw mut s.v, s.head, None, ptr::null_mut());
        }
        0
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
        p: *const c_void,
        len: u32,
        reply: *mut c_void,
        cap: u32,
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
                // G1 parity: production's `mn_call_flush` commits `op | MN_REC_SYNC` with
                // the record payload to the ring — the shim must too, so the legacy path's
                // ring output matches the direct-pack path's byte for byte.
                // SAFETY: `p` has `len` readable bytes when `len > 0`.
                let rc = unsafe { sink_commit(s, op | crate::types::MN_REC_SYNC, p, len) };
                if rc != 0 {
                    return rc;
                }
                let n = if !reply.is_null() && s.sync_reply_len != 0 {
                    let bytes = (s.sync_reply_len as usize).min(cap as usize);
                    // SAFETY: `reply` is writable for `cap` bytes and `bytes <= cap`.
                    unsafe { ptr::write_bytes(reply.cast::<u8>(), 0, bytes) };
                    bytes as u32
                } else {
                    0
                };
                if !reply_len.is_null() {
                    // SAFETY: Caller guarantees `reply_len` is writable.
                    unsafe { *reply_len = n };
                }
                return 0;
            }
        }
        let _ = (op, p, len, reply, cap, reply_len);
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_notify_wait(_blob_id: u64, _seen: u64, _timeout_ms: c_int) -> c_int {
        0
    }

    /// G1: two-phase direct packing over the `TestRingSink`, exercising the real
    /// `mn_ring_peek_slot`/`mn_ring_commit_slot` path. Sync records simulate the host
    /// the way `mn_call_flush` does (a zeroed `sync_reply_len`-byte reply, status 0).
    pub(super) unsafe fn mn_pack_send<F>(min_cap: u32, mut pack: F) -> c_int
    where
        F: FnMut(*mut u8, u32) -> super::PackDecision,
    {
        #[cfg(feature = "ring")]
        {
            let sp = TEST_SINK.with(Cell::get);
            if !sp.is_null() {
                // SAFETY: `sp` points to an active `TestRingSink` for the duration of the test.
                return unsafe {
                    super::pack_send_proto(
                        &raw mut (*sp).v,
                        &raw mut (*sp).head,
                        &raw mut (*sp).seq,
                        min_cap,
                        || {
                            // SAFETY: `sp` is valid; mirrors `mn_queue_fast`'s full handling.
                            (*sp).flushes += 1;
                            match (*sp).on_full {
                                Some(on_full) => {
                                    on_full(&mut (*sp).v);
                                    true
                                }
                                None => false,
                            }
                        },
                        |v, head| {
                            // SAFETY: `v` is the sink's ring view; drained publish (no wake).
                            crate::ring::mn_ring_publish(v, head, None, ptr::null_mut());
                        },
                        |v, _seq, op| {
                            // SAFETY: `sp`/`v` are valid; publishes the simulated reply the
                            // protocol copies out (same bytes `mn_call_flush` would write).
                            let s = &mut *sp;
                            s.sync_calls += 1;
                            s.last_sync_op = op;
                            let hdr = &*(*v).hdr;
                            hdr.reply_len
                                .store(s.sync_reply_len, core::sync::atomic::Ordering::Relaxed);
                            hdr.reply_status
                                .store(0, core::sync::atomic::Ordering::Relaxed);
                            if s.sync_reply_len != 0 {
                                ptr::write_bytes((*v).reply, 0, s.sync_reply_len as usize);
                            }
                            true
                        },
                        &mut pack,
                    )
                };
            }
        }
        let _ = (min_cap, pack);
        -libc::ENOSYS
    }
}

/// G1: what the generic path's pack closure decided after `mn_wm_pack_call` filled a
/// peeked ring slot. The two-phase protocol in [`pack_send_proto`] acts on it without
/// ever committing a failed or retried pack.
pub(crate) enum PackDecision {
    /// The record did not fit; repack into a slot of at least `MN_REC_MAX` bytes.
    RetryMax,
    /// Packing failed (`pack_inner` already unwound); return `rc`, ring untouched.
    Abort(c_int),
    /// Commit the slot as an async record of `len` payload bytes under `op`.
    CommitAsync { op: u32, len: u32 },
    /// Commit the slot as a sync record; copy up to `cap` reply bytes to `reply`.
    CommitSync {
        op: u32,
        len: u32,
        reply: *mut c_void,
        cap: u32,
        reply_len: *mut u32,
    },
}

/// G1: the two-phase direct-pack protocol shared by every `tr_api` configuration.
///
/// Peeks an uncommitted slot fitting `min_cap` payload bytes (calling `on_full` when
/// the ring is full — a trap flush, a yield, or a test hook; `on_full` returning
/// `false` aborts with `-ENOSPC`), lets `pack` fill it, and commits + publishes only
/// on success: a failed or retried pack leaves `*head`, `hdr.head`, and any
/// `MN_OP_WRAP` marker untouched, so the consumer never sees a dead record. Sync
/// decisions additionally run `sync_wait` (the configuration's flush/fence wait) and
/// copy the reply out of the ring before returning the host's status — mirroring
/// `mn_call_flush`/`mn_call` byte for byte.
///
/// # Safety
/// `v`/`head`/`seq` must be this thread's ring (initialized view, producer head, and
/// record counter); the hooks must be safe to call; `pack` must only write the `cap`
/// bytes it is given and must not call back into this thread's ring.
pub(crate) unsafe fn pack_send_proto<F, OF, PF, WF>(
    v: *mut MnRingView,
    head: *mut u64,
    seq: *mut u64,
    min_cap: u32,
    mut on_full: OF,
    mut publish: PF,
    mut sync_wait: WF,
    pack: &mut F,
) -> c_int
where
    F: FnMut(*mut u8, u32) -> PackDecision,
    OF: FnMut() -> bool,
    PF: FnMut(*mut MnRingView, u64),
    WF: FnMut(*mut MnRingView, u64, u32) -> bool,
{
    // SAFETY: Caller guarantees the ring pointers, hooks, and `pack` contract above.
    unsafe {
        let mut want = min_cap;
        loop {
            let slot = match crate::ring::mn_ring_peek_slot(v, *head, want) {
                Some(s) => s,
                None => {
                    if !on_full() {
                        return -libc::ENOSPC;
                    }
                    continue;
                }
            };
            match pack(slot.payload, slot.cap) {
                PackDecision::RetryMax if want < MN_REC_MAX => {
                    // The failed pack's unwind may have freed retired scratch blobs
                    // through the ring; re-peek reads the fresh `*head`.
                    want = MN_REC_MAX;
                }
                PackDecision::RetryMax => return MN_STATUS_BUFFER_TOO_SMALL as i32,
                PackDecision::Abort(rc) => return rc,
                PackDecision::CommitAsync { op, len } => {
                    debug_assert_eq!(*head, slot.start_head, "ring head moved under the pack");
                    *seq += 1;
                    crate::ring::mn_ring_commit_slot(v, head, &slot, op, len, *seq);
                    publish(v, *head);
                    return 0;
                }
                PackDecision::CommitSync {
                    op,
                    len,
                    reply,
                    cap,
                    reply_len,
                } => {
                    debug_assert_eq!(*head, slot.start_head, "ring head moved under the pack");
                    *seq += 1;
                    crate::ring::mn_ring_commit_slot(v, head, &slot, op | MN_REC_SYNC, len, *seq);
                    publish(v, *head);
                    if !sync_wait(v, *seq, op) {
                        return -libc::EIO;
                    }
                    let hdr = &*(*v).hdr;
                    let n = hdr.reply_len.load(Ordering::Relaxed);
                    if !reply.is_null() && n != 0 {
                        ptr::copy_nonoverlapping(
                            (*v).reply,
                            reply.cast::<u8>(),
                            (n as usize).min(cap as usize),
                        );
                    }
                    if !reply_len.is_null() {
                        *reply_len = n;
                    }
                    return hdr.reply_status.load(Ordering::Relaxed);
                }
            }
        }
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
        MN_WM_QUEUED, MN_WM_REFUSED, MN_WM_SCRATCH_IN, MN_WM_SUBMIT, MN_WM_SYNC, WMF_ARRAY,
        WMF_HANDLE_IN, WMF_HANDLE_OUT, WMF_IN, WMF_OUT,
    };
    use core::ptr;

    const MOCK_N: usize = (MN_D3D_FIRST as usize) + 14;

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

    static MOCK_FIELDS_PTR_OUT: [MnWmField; 1] = [MnWmField {
        offset: 8,
        kind: WMF_OUT,
        hkind: 0,
        own: 0,
        flags: 0,
        size: 16,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    }];

    static MOCK_FIELDS_SCRATCH_IN: [MnWmField; 1] = [MnWmField {
        offset: 8,
        kind: WMF_IN,
        hkind: 0,
        own: 0,
        flags: 0,
        size: (MN_WM_SCRATCH_IN as u32) + 64,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    }];

    /// G1 retry-path vehicle: an array of `count` 1 KiB elements at `params[8]`, with the
    /// count read as a u32 at `params[0]`. `count = 8` packs an 8 KiB inline region (over
    /// the 4 KiB initial peek cap → one `MN_REC_MAX` retry); `count = 300` needs 300 KiB
    /// (over `MN_REC_MAX` → `MN_STATUS_BUFFER_TOO_SMALL` abort with the ring untouched).
    static MOCK_FIELDS_BIG_IN: [MnWmField; 1] = [MnWmField {
        offset: 8,
        kind: WMF_IN,
        hkind: 0,
        own: 0,
        flags: WMF_ARRAY,
        size: 1024,
        count_offset: 0,
        count_width: 4,
        nested: 0,
    }];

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
        // +9: MN_WM_SYNC with inline WMF_IN (not FastCall; slow-path async_ok)
        c[base + 9] = MnWmCall {
            name: c"ID3D12Device::SyncInlineInCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_PTR_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +10: MN_WM_SYNC with inline WMF_OUT (slow path must keep o.sync = 1)
        c[base + 10] = MnWmCall {
            name: c"ID3D12Device::SyncInlineOutCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_PTR_OUT.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +11: MN_WM_SYNC with WMF_HANDLE_OUT (slow path must keep o.sync = 1)
        c[base + 11] = MnWmCall {
            name: c"ID3D12Device::SyncHandleOutCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_OUT.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +12: MN_WM_SYNC with scratch-sized WMF_IN (marshal sets o.sync = 1)
        c[base + 12] = MnWmCall {
            name: c"ID3D12Device::SyncScratchInCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_SYNC,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_SCRATCH_IN.as_ptr(),
            tables: &raw const MOCK_TABLES,
        };
        // +13: G1 retry/abort vehicle — queued call with a count-scaled 1 KiB-element array
        c[base + 13] = MnWmCall {
            name: c"ID3D12GraphicsCommandList::BigArrayCall".as_ptr(),
            params_size: 16,
            mode: MN_WM_QUEUED,
            special: MN_SP_NONE,
            nfields: 1,
            refuse_status: 0,
            fields: MOCK_FIELDS_BIG_IN.as_ptr(),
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
#[allow(non_snake_case)]
unsafe fn NtSetEvent(_handle: *mut c_void, _prev_state: *mut c_void) -> u32 {
    0
}

#[cfg(all(not(feature = "d3d-loopback"), test, not(feature = "stub-ntdll")))]
#[allow(non_snake_case)]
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
// SAFETY: Synchronized via `UNIX_INIT`, `EVENTS_READY`, or `TRACE_LOCK`.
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
    /// G1 test hook: forces the legacy TLS record-buffer path even when direct packing
    /// is enabled, so parity tests can run both paths in one process. Test-only.
    #[cfg(test)]
    static FORCE_LEGACY: Cell<bool> = const { Cell::new(false) };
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
    // G3: the exported C ABI (stored in `mn_wm_guest_handle`) loads the WoW64 flag per
    // call; the fast path hoists it once and uses `proxy_handle_at` directly.
    proxy_handle_at(value, h, mn_wm_wow64.load(Ordering::Relaxed) != 0)
}

#[inline]
unsafe fn proxy_handle_at(value: u64, h: *mut MnHandle, wow64: bool) -> c_int {
    let p = (value as usize) as *const u8;
    // SAFETY: Caller guarantees `h` is writable and `value` is null or a guest proxy pointer.
    unsafe {
        if p.is_null() {
            *h = 0;
            return 0;
        }
        let magic_off = if wow64 {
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
        // G5: `TRACE_STATE` is finalized in `ensure_init()` before the listener starts (or
        // `EVENTS_READY` is set), so hoist the check out of the loop — with tracing off this
        // skips a `clock_gettime` on every iteration.
        #[cfg(not(feature = "d3d-loopback"))]
        let tracing = TRACE_STATE.get().is_some();
        loop {
            #[cfg(not(feature = "d3d-loopback"))]
            if tracing {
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
    async_ok: bool,
    nfields: u8,
    params_size: u8,
    padded_size: u8,
    offs: [u16; FAST_CALL_MAX_FIELDS],
}

fn classify_fast_call(c: &MnWmCall) -> FastCall {
    if c.name.is_null()
        || (c.mode != MN_WM_QUEUED && c.mode != MN_WM_SYNC)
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
        ok: c.mode == MN_WM_QUEUED,
        async_ok: true,
        nfields: c.nfields as u8,
        params_size: c.params_size as u8,
        padded_size: ((c.params_size + 7) & !7) as u8,
        offs,
    }
}

// G3: one `OnceLock` consolidates the former `ONCE`/`READY`/`SPECIAL_IDS`/`FAST_CALLS`
// statics so each D3D call pays a single acquire load instead of four, and borrows the
// `FastCall` in place instead of copying it.
struct UnixInit {
    ready: i32,
    fast_calls: Box<[FastCall]>,
    special_ids: SpecialIds,
    trace: Option<&'static TraceState>,
    /// G1 kill switch (`MN_TRANSPORT_DIRECT_PACK`, default ON): pack generic-path
    /// records directly into ring slots instead of the TLS record buffer.
    direct_pack: bool,
    /// G1: per-call "has a pointer field" precomputation — picks the initial peek
    /// capacity (`pad8(params_size).max(4096)` vs the exact padded size).
    has_ptr: Box<[bool]>,
}

static UNIX_INIT: OnceLock<UnixInit> = OnceLock::new();

const FAST_CALL_DEFAULT: FastCall = FastCall {
    ok: false,
    async_ok: false,
    nfields: 0,
    params_size: 0,
    padded_size: 0,
    offs: [0; FAST_CALL_MAX_FIELDS],
};

/// G1 kill-switch parsing: default ON; only an explicit leading `0` disables direct
/// packing (the repo's default-ON kill-switch convention).
unsafe fn parse_direct_pack_env() -> bool {
    // SAFETY: Standard libc `getenv`.
    unsafe {
        let s = libc::getenv(c"MN_TRANSPORT_DIRECT_PACK".as_ptr());
        s.is_null() || *s as u8 != b'0'
    }
}

/// G1: whether a call's descriptor tree contains any field kind that emits bytes for a
/// pointer argument (the kinds `pack_fields` turns into region headers/payloads).
/// Conservative: union variants are all scanned, and an unresolvable nested table
/// counts as a pointer, so `min_cap` is never too small for a pointer-bearing call.
fn call_has_ptr(c: &MnWmCall) -> bool {
    // SAFETY: `c.fields`/`c.tables` follow the generated-table contract `pack_fields`
    // relies on (same lifetime: static descriptors).
    unsafe { has_ptr_fields(c.tables, c.fields, c.nfields as usize, 0) }
}

unsafe fn has_ptr_fields(
    t: *const crate::types::MnWmTables,
    fields: *const crate::types::MnWmField,
    n: usize,
    depth: usize,
) -> bool {
    if depth > 8 || n == 0 || fields.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `fields` spans `n` valid descriptors and `depth` bounds recursion.
    unsafe {
        for i in 0..n {
            let f = &*fields.add(i);
            if matches!(
                f.kind,
                WMF_IN | WMF_OUT | WMF_INOUT | WMF_STR_IN | WMF_WSTR_IN | WMF_BLOB_PTR
            ) {
                return true;
            }
            if f.nested == 0 {
                continue;
            }
            if t.is_null() || (*t).nested.is_null() {
                // Unresolvable descriptor tree: assume the worst (conservative cap).
                return true;
            }
            if f.kind == WMF_UNION {
                if (*t).unions.is_null() {
                    return true;
                }
                let u = &*(*t).unions.add((f.nested - 1) as usize);
                if u.nested.is_null() {
                    return true;
                }
                for j in 0..(u.nvalues as usize) {
                    let idx = *u.nested.add(j);
                    if idx == 0 {
                        continue;
                    }
                    let nest = &*(*t).nested.add((idx - 1) as usize);
                    if has_ptr_fields(t, nest.fields, nest.nfields as usize, depth + 1) {
                        return true;
                    }
                }
            } else {
                let nest = &*(*t).nested.add((f.nested - 1) as usize);
                if has_ptr_fields(t, nest.fields, nest.nfields as usize, depth + 1) {
                    return true;
                }
            }
        }
        false
    }
}

fn build_has_ptr() -> Box<[bool]> {
    let n = d3d_tables::calls_count();
    let mut v = vec![false; n];
    for (i, slot) in v.iter_mut().enumerate().skip(MN_D3D_FIRST as usize) {
        // SAFETY: `i < d3d_tables::calls_count()`.
        *slot = call_has_ptr(unsafe { d3d_tables::call_at(i) });
    }
    v.into_boxed_slice()
}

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
    // G3: load the WoW64 flag once per call instead of per handle field.
    let wow64 = mn_wm_wow64.load(Ordering::Relaxed) != 0;
    // SAFETY: `fc.ok || fc.async_ok` guarantees every `fc.offs[j] + 8 <= fc.params_size` and `params` is valid for `fc.params_size` bytes.
    unsafe {
        if fc.nfields == 1 && fc.offs[0] == 0 {
            // G3: dominant COM shape (`self_` at offset 0): validate the handle first,
            // then write the converted handle straight into the record — no double-write
            // of `dst[0..8]` and no second pass over the fields.
            let mut v = 0u64;
            ptr::copy_nonoverlapping(pbytes, (&raw mut v).cast::<u8>(), 8);
            if proxy_handle_at(v, &raw mut handles[0], wow64) != 0 {
                if FOREIGN.with(|f| f.replace(false)) {
                    report_foreign(id, c.name);
                }
                return MN_STATUS_INVALID_HANDLE as i32;
            }
            let h0 = handles[0];
            return tr_api::mn_queue_fast(MN_OP_D3D + id, u32::from(fc.padded_size), move |dst| {
                // SAFETY: `fc.nfields == 1 && fc.offs[0] == 0` implies `fc.params_size >= 8`;
                // `dst` spans `fc.padded_size` bytes reserved by `mn_queue_fast`.
                ptr::copy_nonoverlapping((&raw const h0).cast::<u8>(), dst, size_of::<MnHandle>());
                let n = usize::from(fc.params_size);
                if n > size_of::<MnHandle>() {
                    ptr::copy_nonoverlapping(
                        pbytes.add(size_of::<MnHandle>()),
                        dst.add(size_of::<MnHandle>()),
                        n - size_of::<MnHandle>(),
                    );
                }
                let pad = usize::from(fc.padded_size) - n;
                if pad != 0 {
                    ptr::write_bytes(dst.add(n), 0, pad);
                }
            });
        }
        for (j, &off) in fc.offs[..usize::from(fc.nfields)].iter().enumerate() {
            let mut v = 0u64;
            ptr::copy_nonoverlapping(pbytes.add(usize::from(off)), (&raw mut v).cast::<u8>(), 8);
            if proxy_handle_at(v, &raw mut handles[j], wow64) != 0 {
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

#[inline]
fn ensure_init() -> &'static UnixInit {
    // G3: fast path is one acquire load; the cold path initializes once.
    match UNIX_INIT.get() {
        Some(init) => init,
        None => init_once(),
    }
}

#[cold]
fn init_once() -> &'static UnixInit {
    UNIX_INIT.get_or_init(|| {
        let special_ids = lookup_special_ids();
        let fast_calls: Box<[FastCall]> = build_fast_calls().into_boxed_slice();
        let (direct_pack, has_ptr) = unsafe { (parse_direct_pack_env(), build_has_ptr()) };
        // SAFETY: `getenv`, `pthread_key_create`, `atexit`, and transport init.
        let (ready, trace) = unsafe {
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
            // G3: `TRACE_STATE` is finalized before `events()` (which may start the
            // listener), so caching it here is stable for every consumer.
            let trace = TRACE_STATE.get();
            if r == 0 {
                events();
            }
            (r, trace)
        };
        UnixInit {
            ready,
            fast_calls,
            special_ids,
            trace,
            direct_pack,
            has_ptr,
        }
    })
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
    let init = ensure_init();
    if init.ready != 0 {
        return init.ready;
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
        if let Some(tr) = init.trace {
            tr.counts[a.id as usize].fetch_add(1, Ordering::Relaxed);
        }
        // G1: refused/local calls never touch the ring or the buffers — `pack_inner`
        // would return `refuse_status` without side effects anyway.
        if c.mode == MN_WM_REFUSED || c.mode == MN_WM_LOCAL {
            return c.refuse_status as i32;
        }
        // G3: borrow the classification in place (no per-call copy); out-of-range is
        // unreachable because the `a.id` bounds check above matches `fast_calls.len()`.
        let fc = init
            .fast_calls
            .get(a.id as usize)
            .unwrap_or(&FAST_CALL_DEFAULT);
        let want_async = (a.flags & MN_D3D_ARG_ASYNC) != 0;
        let force_sync_or_handoff = (a.flags & (MN_D3D_ARG_HANDOFF | MN_D3D_ARG_SYNC)) != 0;
        if !force_sync_or_handoff && (fc.ok || (want_async && fc.async_ok)) {
            return fast_queued_call(a.id, c, &fc, params);
        }
        if buffers() != 0 {
            return -libc::ENOMEM;
        }
        let (rec, reply) = BUFS.with(Cell::get);
        let ids = &init.special_ids;
        let mut tries = 0i32;
        loop {
            let mut o = MnWmOut::new(rec, MN_REC_MAX);
            let mut c_pack;
            let pack_async = want_async && !force_sync_or_handoff && c.mode == MN_WM_SYNC;
            let call_for_pack = if pack_async {
                c_pack = *c;
                c_pack.mode = MN_WM_QUEUED;
                &raw const c_pack
            } else {
                c
            };
            let submit = c.mode == MN_WM_SUBMIT || (a.flags & MN_D3D_ARG_HANDOFF) != 0;
            let mut n = 0u32;
            // G1: set once the pack succeeded and the record is committed — a failed
            // pack is already unwound by `pack_inner`, so the shared post-send path
            // must not unwind it twice.
            let mut packed = false;
            let rc: c_int;
            #[cfg(test)]
            let direct = init.direct_pack && !FORCE_LEGACY.with(Cell::get);
            #[cfg(not(test))]
            let direct = init.direct_pack;
            if direct {
                // G1: pack straight into the ring slot — no TLS record-buffer copy.
                let base = (c.params_size + 7) & !7;
                let min_cap = if init.has_ptr.get(a.id as usize).copied().unwrap_or(true) {
                    base.max(4096)
                } else {
                    base
                };
                rc = tr_api::mn_pack_send(min_cap, &mut |payload: *mut u8, cap: u32| {
                    // SAFETY: `payload` spans `cap` bytes of the uncommitted slot; `o`
                    // and `n` belong to this loop iteration and outlive the call.
                    o.buf = payload;
                    o.cap = cap;
                    let s: NtStatus = mn_wm_pack_call(call_for_pack, params, &raw mut o);
                    if FOREIGN.with(|f| f.replace(false)) {
                        report_foreign(a.id, c.name);
                    }
                    if s == MN_STATUS_BUFFER_TOO_SMALL && cap < MN_REC_MAX {
                        return PackDecision::RetryMax;
                    }
                    if s != 0 {
                        return PackDecision::Abort(s as i32);
                    }
                    if pack_async && (o.nouts != 0 || o.nregions != 0) {
                        o.sync = 1;
                    }
                    packed = true;
                    if o.sync == 0 && !submit && (a.flags & MN_D3D_ARG_SYNC) == 0 {
                        PackDecision::CommitAsync {
                            op: MN_OP_D3D + a.id,
                            len: o.len,
                        }
                    } else {
                        if init.trace.is_some() {
                            if submit {
                                TRACE_SUBMITS.fetch_add(1, Ordering::Relaxed);
                            } else {
                                TRACE_EXITS.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        PackDecision::CommitSync {
                            op: (MN_OP_D3D + a.id) | if submit { MN_REC_SUBMIT } else { 0 },
                            len: o.len,
                            reply: reply.cast(),
                            cap: MN_REPLY_BYTES as u32,
                            reply_len: &raw mut n,
                        }
                    }
                });
            } else {
                let s: NtStatus = mn_wm_pack_call(call_for_pack, params, &raw mut o);
                if FOREIGN.with(|f| f.replace(false)) {
                    report_foreign(a.id, c.name);
                }
                if s != 0 {
                    return s as i32;
                }
                if pack_async && (o.nouts != 0 || o.nregions != 0) {
                    o.sync = 1;
                }
                packed = true;
                if o.sync == 0 && !submit && (a.flags & MN_D3D_ARG_SYNC) == 0 {
                    rc = tr_api::mn_queue(MN_OP_D3D + a.id, rec.cast(), o.len);
                    if rc != 0 {
                        mn_wm_unwind(&raw const o, 0);
                    }
                    return rc;
                }
                if init.trace.is_some() {
                    if submit {
                        TRACE_SUBMITS.fetch_add(1, Ordering::Relaxed);
                    } else {
                        TRACE_EXITS.fetch_add(1, Ordering::Relaxed);
                    }
                }
                rc = tr_api::mn_call_flush(
                    (MN_OP_D3D + a.id) | if submit { MN_REC_SUBMIT } else { 0 },
                    rec.cast(),
                    o.len,
                    reply.cast(),
                    MN_REPLY_BYTES as u32,
                    &raw mut n,
                );
            }
            if rc != 0 {
                if packed {
                    mn_wm_unwind(
                        &raw const o,
                        i32::from(rc != -libc::EIO && rc != -libc::ENODEV),
                    );
                }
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
            let s = mn_wm_unpack_call(c, params, &raw const o, reply.cast(), n);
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
    let init = ensure_init();
    if let Some(tr) = init.trace {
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
    use crate::types::{MnWmField, MN_SP_D3D, MN_WM_REFUSED, WMF_HANDLE_OUT, WMF_IN};

    #[test]
    fn fast_call_classification_enforces_all_preconditions() {
        let base = MN_D3D_FIRST as usize;
        let fast = build_fast_calls();
        assert_eq!(
            fast[base],
            FastCall {
                ok: true,
                async_ok: true,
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
                async_ok: true,
                nfields: 1,
                params_size: 28,
                padded_size: 32,
                offs: [0, 0, 0, 0],
            }
        );
        assert_eq!(
            fast[base + 2],
            FastCall {
                ok: false,
                async_ok: true,
                nfields: 1,
                params_size: 16,
                padded_size: 16,
                offs: [0, 0, 0, 0],
            },
            "MN_WM_SYNC with WMF_HANDLE_IN only must be async_ok without ok"
        );
        assert!(!fast[base + 3].ok && !fast[base + 3].async_ok, "WMF_IN must be excluded");
        assert!(!fast[base + 4].ok && !fast[base + 4].async_ok, "params_size > 64 must be excluded");
        assert!(!fast[base + 5].ok && !fast[base + 5].async_ok, "WMF_HANDLE_OUT must be excluded");
        assert!(!fast[base + 6].ok && !fast[base + 6].async_ok, "nfields > 4 must be excluded");
        assert!(!fast[base + 7].ok && !fast[base + 7].async_ok, "MN_WM_SUBMIT / special must be excluded");
        assert_eq!(
            fast[base + 8],
            FastCall {
                ok: true,
                async_ok: true,
                nfields: 0,
                params_size: 16,
                padded_size: 16,
                offs: [0, 0, 0, 0],
            }
        );
        assert!(!fast[base + 9].ok && !fast[base + 9].async_ok, "WMF_IN must not be async_ok");
        assert!(!fast[base + 10].ok && !fast[base + 10].async_ok, "WMF_OUT must not be async_ok");
        assert!(!fast[base + 11].ok && !fast[base + 11].async_ok, "MN_WM_SYNC + WMF_HANDLE_OUT must not be async_ok");
        assert!(!fast[base + 12].ok && !fast[base + 12].async_ok, "scratch WMF_IN must not be async_ok");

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
        assert!(!classify_fast_call(&c).ok && !classify_fast_call(&c).async_ok, "::Export must be excluded");
        c.name = c"ID3D12Device::NonD3dHandle".as_ptr();
        assert!(!classify_fast_call(&c).ok && !classify_fast_call(&c).async_ok, "non-MN_HK_D3D must be excluded");

        let f_d3d = MnWmField {
            hkind: MN_HK_D3D as u8,
            ..f_other_hkind
        };
        c.fields = &raw const f_d3d;
        c.tables = ptr::null();
        let fc_null_tables = classify_fast_call(&c);
        assert!(
            !fc_null_tables.ok && !fc_null_tables.async_ok,
            "null tables with WMF_HANDLE_IN must be excluded"
        );
        c.tables = &raw const d3d_tables::MOCK_TABLES;
        c.mode = MN_WM_REFUSED;
        let fc_refused = classify_fast_call(&c);
        assert!(!fc_refused.ok && !fc_refused.async_ok, "MN_WM_REFUSED must be excluded");
        c.mode = MN_WM_SYNC;
        let fc_sync = classify_fast_call(&c);
        assert!(!fc_sync.ok && fc_sync.async_ok, "MN_WM_SYNC must set async_ok only");
        c.mode = MN_WM_QUEUED;
        c.special = MN_SP_D3D;
        let fc_special = classify_fast_call(&c);
        assert!(!fc_special.ok && !fc_special.async_ok, "MN_SP_D3D must be excluded");
        c.special = MN_SP_NONE;
        c.params_size = 4;
        let fc_oob = classify_fast_call(&c);
        assert!(
            !fc_oob.ok && !fc_oob.async_ok,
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
                sync_reply_len: 0,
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

    #[cfg(feature = "ring")]
    #[test]
    fn mn_d3d_arg_async_fast_and_slow_paths() {
        use crate::ring::{mn_ring_done, mn_ring_next, mn_ring_try_park, mn_ring_view_init};
        use crate::types::{MN_RING_BLOB_BYTES, MN_WM_SCRATCH_IN};

        #[repr(C)]
        struct SyncHandleParams {
            self_proxy: u64,
            value: u64,
        }

        #[repr(C)]
        struct PtrOrOutParams {
            self_val: u64,
            ptr_or_out: u64,
        }

        #[repr(C)]
        struct FakeProxy {
            vtbl: *const c_void,
            magic: u32,
            iface: i32,
            handle: u64,
            obj: *mut c_void,
        }

        let proxy = FakeProxy {
            vtbl: ptr::null(),
            magic: MN_D3D_PROXY_MAGIC,
            iface: 1,
            handle: 0xDEAD_C0DE_0000_0001,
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
                sync_reply_len: 24,
            };
            mn_ring_view_init(&raw mut sink.v, raw.cast());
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

            // 1. MN_WM_SYNC + async_ok (+2): flags=0 -> sync flush; MN_D3D_ARG_ASYNC -> fast_queued_call.
            let mut p_fast = SyncHandleParams {
                self_proxy: (&raw const proxy).expose_provenance() as u64,
                value: 0x1234_5678,
            };
            let p_fast_ptr = &raw mut p_fast;
            let mut args = MnD3dArgs {
                id: MN_D3D_FIRST + 2,
                flags: 0,
                params: AlignU64(p_fast_ptr.expose_provenance() as u64),
            };
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 1);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST + 2);
            // G1: the sync record is committed to the ring like production's `mn_call_flush`.
            assert_eq!(sink.seq, 1);

            // Sync unpack copies the zeroed mock reply into `p_fast`; restore inputs before the async call.
            (*p_fast_ptr).self_proxy = (&raw const proxy).expose_provenance() as u64;
            (*p_fast_ptr).value = 0x1234_5678;
            args.flags = MN_D3D_ARG_ASYNC;
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 1);
            assert_eq!(sink.seq, 2);
            // The sync record (#1) precedes the async one (#2): assert both.
            let got_sync = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got_sync.is_null());
            assert_eq!((*got_sync).op, (MN_OP_D3D + MN_D3D_FIRST + 2) | MN_REC_SYNC);
            assert_eq!((*got_sync).len, 16);
            assert_eq!((*got_sync).seq.0, 1);
            mn_ring_done(&raw mut cons, &raw mut cons_tail);
            let got = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got.is_null());
            assert_eq!((*got).op, MN_OP_D3D + MN_D3D_FIRST + 2);
            assert_eq!((*got).len, 16);
            assert_eq!((*got).seq.0, 2);
            let mut translated = 0u64;
            ptr::copy_nonoverlapping(cons.payload, (&raw mut translated).cast::<u8>(), 8);
            assert_eq!(translated, proxy.handle);
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 2. MN_D3D_ARG_SYNC and MN_D3D_ARG_HANDOFF override MN_D3D_ARG_ASYNC on fast path.
            args.flags = MN_D3D_ARG_ASYNC | MN_D3D_ARG_SYNC;
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 2);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST + 2);
            assert_eq!(sink.seq, 3);

            (*p_fast_ptr).self_proxy = (&raw const proxy).expose_provenance() as u64;
            args.flags = MN_D3D_ARG_ASYNC | MN_D3D_ARG_HANDOFF;
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 3);
            assert_eq!(
                sink.last_sync_op,
                (MN_OP_D3D + MN_D3D_FIRST + 2) | MN_REC_SUBMIT
            );
            assert_eq!(sink.seq, 4);

            // 3. Slow-path MN_WM_SYNC + inline WMF_IN (+9): MN_D3D_ARG_ASYNC packs with MN_WM_QUEUED and queues.
            let in_bytes = [0x5Au8; 16];
            let mut p_in = PtrOrOutParams {
                self_val: 0xABCD,
                ptr_or_out: in_bytes.as_ptr().expose_provenance() as u64,
            };
            let p_in_ptr = &raw mut p_in;
            args.id = MN_D3D_FIRST + 9;
            args.flags = 0;
            args.params = AlignU64(p_in_ptr.expose_provenance() as u64);
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 4);
            assert_eq!(sink.seq, 5);

            (*p_in_ptr).self_val = 0xABCD;
            (*p_in_ptr).ptr_or_out = in_bytes.as_ptr().expose_provenance() as u64;
            args.flags = MN_D3D_ARG_ASYNC;
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 4);
            assert_eq!(sink.seq, 6);
            // G1: drain the pending sync records (#3, #4 from section 2 and #5) before
            // the async record (#6) this section is about.
            let sync_expect = [
                (MN_OP_D3D + MN_D3D_FIRST + 2) | MN_REC_SYNC,
                (MN_OP_D3D + MN_D3D_FIRST + 2) | MN_REC_SUBMIT | MN_REC_SYNC,
                (MN_OP_D3D + MN_D3D_FIRST + 9) | MN_REC_SYNC,
            ];
            for (i, expected_op) in sync_expect.iter().enumerate() {
                let got = mn_ring_next(&raw mut cons, &raw mut cons_tail);
                assert!(!got.is_null(), "pending sync record {i} missing");
                assert_eq!((*got).op, *expected_op);
                assert_eq!((*got).seq.0, (3 + i) as u64);
                mn_ring_done(&raw mut cons, &raw mut cons_tail);
            }
            let got_in = mn_ring_next(&raw mut cons, &raw mut cons_tail);
            assert!(!got_in.is_null());
            assert_eq!((*got_in).op, MN_OP_D3D + MN_D3D_FIRST + 9);
            assert_eq!((*got_in).len, 40);
            assert_eq!((*got_in).seq.0, 6);
            assert_eq!(
                core::slice::from_raw_parts(cons.payload.add(24), 16),
                &in_bytes
            );
            mn_ring_done(&raw mut cons, &raw mut cons_tail);

            // 3b. MN_D3D_ARG_SYNC / MN_D3D_ARG_HANDOFF override MN_D3D_ARG_ASYNC on slow path.
            args.flags = MN_D3D_ARG_ASYNC | MN_D3D_ARG_SYNC;
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 5);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST + 9);
            assert_eq!(sink.seq, 7);

            args.flags = MN_D3D_ARG_ASYNC | MN_D3D_ARG_HANDOFF;
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 6);
            assert_eq!(
                sink.last_sync_op,
                (MN_OP_D3D + MN_D3D_FIRST + 9) | MN_REC_SUBMIT
            );
            assert_eq!(sink.seq, 8);

            // 4. Slow-path MN_WM_SYNC + inline WMF_OUT (+10): o.nregions != 0 keeps o.sync = 1 (flush, not queue).
            let mut out_bytes = [0u8; 16];
            let mut p_out = PtrOrOutParams {
                self_val: 0x1111,
                ptr_or_out: out_bytes.as_mut_ptr().expose_provenance() as u64,
            };
            args.id = MN_D3D_FIRST + 10;
            args.flags = MN_D3D_ARG_ASYNC;
            args.params = AlignU64((&raw mut p_out).expose_provenance() as u64);
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 7);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST + 10);
            assert_eq!(sink.seq, 9);

            // 5. Slow-path MN_WM_SYNC + WMF_HANDLE_OUT (+11): o.nouts != 0 keeps o.sync = 1 (flush, not queue).
            let mut p_hout = PtrOrOutParams {
                self_val: 0x2222,
                ptr_or_out: 0,
            };
            args.id = MN_D3D_FIRST + 11;
            args.flags = MN_D3D_ARG_ASYNC;
            args.params = AlignU64((&raw mut p_hout).expose_provenance() as u64);
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 8);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST + 11);
            assert_eq!(sink.seq, 10);

            // 6. Slow-path MN_WM_SYNC + scratch-sized WMF_IN (+12): marshal sets o.sync = 1 (flush, not queue).
            let scratch_in = vec![0x33u8; (MN_WM_SCRATCH_IN as usize) + 64];
            let mut p_scratch = PtrOrOutParams {
                self_val: 0x3333,
                ptr_or_out: scratch_in.as_ptr().expose_provenance() as u64,
            };
            args.id = MN_D3D_FIRST + 12;
            args.flags = MN_D3D_ARG_ASYNC;
            args.params = AlignU64((&raw mut p_scratch).expose_provenance() as u64);
            assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0);
            assert_eq!(sink.sync_calls, 9);
            assert_eq!(sink.last_sync_op, MN_OP_D3D + MN_D3D_FIRST + 12);
            assert_eq!(sink.seq, 11);

            std::alloc::dealloc(raw, layout);
        }
    }

    // ---- G1: two-phase direct packing (peek/commit) ----

    #[cfg(feature = "ring")]
    #[test]
    fn direct_pack_matches_legacy_byte_for_byte() {
        use crate::ring::{mn_ring_done, mn_ring_next, mn_ring_view_init};
        use crate::types::{MN_RING_BLOB_BYTES, MN_RING_BYTES, MN_WM_SCRATCH_IN};

        #[repr(C)]
        struct P {
            a: u64,
            ptr_or_out: u64,
        }

        #[repr(C)]
        struct FakeProxy {
            vtbl: *const c_void,
            magic: u32,
            iface: i32,
            handle: u64,
            obj: *mut c_void,
        }

        type Rec = (u32, u32, u64, Vec<u8>);

        /// Drains every published record from `cons` into `out`.
        unsafe fn drain(cons: &mut crate::types::MnRingView, tail: &mut u64, out: &mut Vec<Rec>) {
            loop {
                // SAFETY: `cons`/`tail` are valid and the ring is producer-quiescent here.
                let got = unsafe { mn_ring_next(cons, tail) };
                if got.is_null() {
                    return;
                }
                // SAFETY: `got` is a published record; `cons.payload` spans `len` bytes.
                out.push((
                    (*got).op,
                    (*got).len,
                    (*got).seq.0,
                    core::slice::from_raw_parts(cons.payload, (*got).len as usize).to_vec(),
                ));
                unsafe { mn_ring_done(cons, tail) };
            }
        }

        let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
        // SAFETY: Two aligned ring blobs freed at the end of the test.
        unsafe {
            let raw_d = std::alloc::alloc_zeroed(layout);
            let raw_l = std::alloc::alloc_zeroed(layout);
            assert!(!raw_d.is_null() && !raw_l.is_null());

            let mut sink_d = tr_api::TestRingSink {
                v: core::mem::zeroed(),
                head: 0,
                seq: 0,
                on_full: None,
                flushes: 0,
                sync_calls: 0,
                last_sync_op: 0,
                sync_reply_len: 24,
            };
            let mut sink_l = tr_api::TestRingSink {
                v: core::mem::zeroed(),
                head: 0,
                seq: 0,
                on_full: None,
                flushes: 0,
                sync_calls: 0,
                last_sync_op: 0,
                sync_reply_len: 24,
            };
            mn_ring_view_init(&raw mut sink_d.v, raw_d.cast());
            mn_ring_view_init(&raw mut sink_l.v, raw_l.cast());
            ptr::write_bytes(sink_d.v.data, 0xCC, MN_RING_BYTES);
            ptr::write_bytes(sink_l.v.data, 0xCC, MN_RING_BYTES);
            let mut cons_d = core::mem::zeroed::<crate::types::MnRingView>();
            let mut cons_l = core::mem::zeroed::<crate::types::MnRingView>();
            mn_ring_view_init(&raw mut cons_d, raw_d.cast());
            mn_ring_view_init(&raw mut cons_l, raw_l.cast());

            struct Guard;
            impl Drop for Guard {
                fn drop(&mut self) {
                    tr_api::TEST_SINK.with(|c| c.set(ptr::null_mut()));
                    FORCE_LEGACY.with(|c| c.set(false));
                }
            }
            let _guard = Guard;

            let proxy = FakeProxy {
                vtbl: ptr::null(),
                magic: MN_D3D_PROXY_MAGIC,
                iface: 1,
                handle: 0xDEAD_C0DE_0000_0001,
                obj: ptr::null_mut(),
            };
            let in_bytes = [0x5Au8; 16];
            let big = [0xC3u8; 8192];
            let scratch_in = vec![0x33u8; (MN_WM_SCRATCH_IN as usize) + 64];

            // (id, flags, volatile payload ranges): the same call through both paths.
            let base = MN_D3D_FIRST as usize;
            const B3: usize = MN_D3D_FIRST as usize + 3;
            const B7: usize = MN_D3D_FIRST as usize + 7;
            const B9: usize = MN_D3D_FIRST as usize + 9;
            const B12: usize = MN_D3D_FIRST as usize + 12;
            const B13: usize = MN_D3D_FIRST as usize + 13;
            let shapes: [(usize, u32, &'static [(usize, usize)]); 7] = [
                (base + 3, 0, &[]),                            // async WMF_IN 16B
                (base + 3, MN_D3D_ARG_SYNC, &[]),              // sync WMF_IN
                (base + 9, 0, &[]),                            // sync-mode WMF_IN
                (base + 13, 0, &[]),                           // MN_REC_MAX retry (8 KiB inline)
                (base + 12, MN_D3D_ARG_ASYNC, &[(24, 40)]),    // scratch spill (blob_id/off volatile)
                (base + 5, 0, &[(8, 16)]),                     // handle-out (handle volatile)
                (base + 7, 0, &[]),                            // submit
            ];

            // Consumer positions persist across shapes (the rings accumulate records).
            let mut tail_d = 0u64;
            let mut tail_l = 0u64;
            for &(id, flags, masks) in shapes.iter() {
                let mut p = P {
                    a: 0x1234_5678,
                    ptr_or_out: 0,
                };
                match id {
                    B3 | B9 => p.ptr_or_out = (&raw const in_bytes) as u64,
                    B13 => {
                        p.a = 8; // count: 8 × 1 KiB = 8 KiB inline region
                        p.ptr_or_out = (&raw const big) as u64;
                    }
                    B12 => p.ptr_or_out = scratch_in.as_ptr() as u64,
                    B7 => p.a = (&raw const proxy) as u64,
                    _ => {}
                }
                let p_ptr = &raw mut p;
                let mut args = MnD3dArgs {
                    id: id as u32,
                    flags,
                    params: AlignU64(p_ptr.expose_provenance() as u64),
                };

                let mut recs_d = Vec::new();
                let mut recs_l = Vec::new();

                // Direct-pack run.
                tr_api::TEST_SINK.with(|c| c.set(&raw mut sink_d));
                FORCE_LEGACY.with(|c| c.set(false));
                assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "direct id {id}");
                drain(&mut cons_d, &mut tail_d, &mut recs_d);

                // Legacy run (TLS record buffer + `mn_queue`/`mn_call_flush`).
                tr_api::TEST_SINK.with(|c| c.set(&raw mut sink_l));
                FORCE_LEGACY.with(|c| c.set(true));
                (*p_ptr).a = 0x1234_5678;
                match id {
                    B3 | B9 => (*p_ptr).ptr_or_out = (&raw const in_bytes) as u64,
                    B13 => {
                        (*p_ptr).a = 8;
                        (*p_ptr).ptr_or_out = (&raw const big) as u64;
                    }
                    B12 => (*p_ptr).ptr_or_out = scratch_in.as_ptr() as u64,
                    B7 => (*p_ptr).a = (&raw const proxy) as u64,
                    _ => {}
                }
                assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "legacy id {id}");
                drain(&mut cons_l, &mut tail_l, &mut recs_l);
                FORCE_LEGACY.with(|c| c.set(false));

                // Byte-for-byte parity (modulo the documented volatile ranges).
                assert_eq!(recs_d.len(), 1, "id {id} flags {flags}: direct record count");
                assert_eq!(recs_l.len(), recs_d.len(), "id {id} flags {flags}: legacy record count");
                let (rd, rl) = (&recs_d[0], &recs_l[0]);
                assert_eq!(rd.0, rl.0, "id {id} flags {flags}: op");
                assert_eq!(rd.1, rl.1, "id {id} flags {flags}: len");
                assert_eq!(rd.2, rl.2, "id {id} flags {flags}: seq");
                assert_eq!(rd.3.len(), rl.3.len(), "id {id} flags {flags}: payload len");
                for (j, (&x, &y)) in rd.3.iter().zip(&rl.3).enumerate() {
                    if masks.iter().any(|&(s, e)| j >= s && j < e) {
                        continue;
                    }
                    assert_eq!(x, y, "id {id} flags {flags}: payload[{j}]");
                }
            }

            std::alloc::dealloc(raw_d, layout);
            std::alloc::dealloc(raw_l, layout);
        }
    }

    #[cfg(feature = "ring")]
    #[test]
    fn direct_pack_wrap_boundary_and_abort_invariants() {
        use crate::ring::{mn_ring_done, mn_ring_next, mn_ring_view_init};
        use crate::types::{MN_OP_WRAP, MN_RING_BLOB_BYTES, MN_RING_BYTES, MN_WM_SCRATCH_IN};

        #[repr(C)]
        struct P {
            a: u64,
            ptr_or_out: u64,
        }

        #[repr(C)]
        struct FakeProxy {
            vtbl: *const c_void,
            magic: u32,
            iface: i32,
            handle: u64,
            obj: *mut c_void,
        }

        let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
        // SAFETY: Aligned ring blob freed at the end of the test.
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
                sync_reply_len: 24,
            };
            mn_ring_view_init(&raw mut sink.v, raw.cast());
            ptr::write_bytes(sink.v.data, 0xCC, MN_RING_BYTES);

            struct Guard;
            impl Drop for Guard {
                fn drop(&mut self) {
                    tr_api::TEST_SINK.with(|c| c.set(ptr::null_mut()));
                }
            }
            tr_api::TEST_SINK.with(|c| c.set(&raw mut sink));
            let _guard = Guard;

            let proxy = FakeProxy {
                vtbl: ptr::null(),
                magic: MN_D3D_PROXY_MAGIC,
                iface: 1,
                handle: 0xDEAD_C0DE_0000_0001,
                obj: ptr::null_mut(),
            };
            let bytes = MN_RING_BYTES as u64;
            let base = MN_D3D_FIRST as usize;

            // Wrap boundaries for +4 (no pointer fields: `min_cap` = pad8(72) = 72, so
            // `rec_size` = 88): room < 88 wraps (marker iff room >= 16), room >= 88 does not.
            for &room in [8u64, 16, 64, 88, 96, 4096].iter() {
                // Fresh ring + consumer state per boundary case.
                sink.head = bytes - room;
                sink.seq = 0;
                sink.v.seen.0 = sink.head;
                (*sink.v.hdr).head.0.store(0, Ordering::Relaxed);
                (*sink.v.hdr).tail.0.store(0, Ordering::Relaxed);
                ptr::write_bytes(sink.v.data, 0xCC, MN_RING_BYTES);
                let mut cons = core::mem::zeroed::<crate::types::MnRingView>();
                mn_ring_view_init(&raw mut cons, raw.cast());

                let mut p = P {
                    a: (&raw const proxy) as u64, // +4's WMF_HANDLE_IN at offset 0
                    ptr_or_out: 0xdead_beef,
                };
                let p_ptr = &raw mut p;
                let mut args = MnD3dArgs {
                    id: (base + 4) as u32,
                    flags: 0,
                    params: AlignU64(p_ptr.expose_provenance() as u64),
                };
                assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "room {room}");

                let head0 = bytes - room;
                let wraps = room < 88;
                let expect_head = if wraps {
                    head0 + room + 16 + 72
                } else {
                    head0 + 16 + 72
                };
                assert_eq!(sink.head, expect_head, "room {room}: head advance");
                let marker_off = (head0 & (MN_RING_BYTES as u64 - 1)) as usize;
                if wraps {
                    if room >= 16 {
                        // SAFETY: the commit wrote the wrap marker at the lap end.
                        let marker = sink.v.data.add(marker_off).cast::<crate::types::MnRec>();
                        assert_eq!((*marker).op, MN_OP_WRAP, "room {room}: marker");
                    } else {
                        // The 8-byte gap stays untouched (no marker, matching `mn_ring_reserve`).
                        let gap =
                            core::slice::from_raw_parts(sink.v.data.add(marker_off), room as usize);
                        assert!(gap.iter().all(|&x| x == 0xCC), "room {room}: stray marker bytes");
                    }
                }
                // The consumer reads the record across the wrap (or not).
                let mut tail = head0;
                cons.seen.0 = head0;
                let got = mn_ring_next(&raw mut cons, &raw mut tail);
                assert!(!got.is_null(), "room {room}: record missing");
                assert_eq!((*got).op, MN_OP_D3D + (base + 4) as u32, "room {room}: op");
                assert_eq!((*got).len, 72, "room {room}: len");
                mn_ring_done(&raw mut cons, &raw mut tail);
            }

            // MN_REC_MAX retry: the producer's `seen` sits BYTES-5000 behind head, so the
            // first peek offers a 4984-byte slot — too small for the 8 KiB record — and the
            // retry must drain via `on_full` and repack into a MN_REC_MAX slot.
            {
                fn drain_on_full(v: &mut crate::types::MnRingView) {
                    // SAFETY: `v.hdr` is valid; test helper advances the consumer tail to head.
                    unsafe {
                        let h = (*(*v).hdr).head.0.load(Ordering::Acquire);
                        (*(*v).hdr).tail.0.store(h, Ordering::Release);
                    }
                }
                let head0 = 1024u64;
                sink.head = head0;
                sink.seq = 0;
                sink.on_full = Some(drain_on_full);
                let stale = head0.wrapping_sub((MN_RING_BYTES as u64) - 5000);
                sink.v.seen.0 = stale;
                (*sink.v.hdr).tail.0.store(stale, Ordering::Release);
                (*sink.v.hdr).head.0.store(head0, Ordering::Relaxed);
                ptr::write_bytes(sink.v.data, 0xCC, MN_RING_BYTES);

                let big = [0xC3u8; 8192];
                let mut p = P {
                    a: 8, // count: 8 × 1 KiB = 8 KiB inline region
                    ptr_or_out: (&raw const big) as u64,
                };
                let p_ptr = &raw mut p;
                let mut args = MnD3dArgs {
                    id: (base + 13) as u32,
                    flags: 0,
                    params: AlignU64(p_ptr.expose_provenance() as u64),
                };
                assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "retry call");
                // Record len = 16 (params) + 8 (region header) + 8192 (inline data);
                // the head advances by rec_size = MnRec header + len.
                assert_eq!(sink.head, head0 + 16 + (16 + 8 + 8192), "retry: head advance");
                assert!(sink.flushes >= 1, "retry: on_full not called");

                let mut cons = core::mem::zeroed::<crate::types::MnRingView>();
                mn_ring_view_init(&raw mut cons, raw.cast());
                let mut tail = head0;
                cons.seen.0 = head0;
                let got = mn_ring_next(&raw mut cons, &raw mut tail);
                assert!(!got.is_null(), "retry: record missing");
                assert_eq!((*got).op, MN_OP_D3D + (base + 13) as u32);
                assert_eq!((*got).len, 16 + 8 + 8192);
                assert_eq!(
                    core::slice::from_raw_parts(cons.payload.add(24), 8192),
                    &big
                );
                mn_ring_done(&raw mut cons, &raw mut tail);
                sink.on_full = None;
            }

            // Abort invariant: an invalid handle must leave head/seq/the published head/
            // the lap-end area untouched (the pack failed before anything was committed).
            {
                let head0 = bytes - 20; // a wrapping position: an abort must not write a marker
                sink.head = head0;
                sink.seq = 0;
                sink.v.seen.0 = head0;
                (*sink.v.hdr).head.0.store(0, Ordering::Relaxed);
                ptr::write_bytes(sink.v.data, 0xCC, MN_RING_BYTES);

                let mut foreign = 0xC0DE_DEADu64;
                let mut p = P {
                    a: (&raw mut foreign) as u64, // +2's WMF_HANDLE_IN at offset 0: not a proxy
                    ptr_or_out: 0,
                };
                let p_ptr = &raw mut p;
                let mut args = MnD3dArgs {
                    id: (base + 2) as u32,
                    flags: 0,
                    params: AlignU64(p_ptr.expose_provenance() as u64),
                };
                assert_eq!(
                    mn_d3d_unix_call((&raw mut args).cast()),
                    MN_STATUS_INVALID_HANDLE as i32
                );
                assert_eq!(sink.head, head0, "abort moved head");
                assert_eq!(sink.seq, 0, "abort bumped seq");
                assert_eq!(
                    (*sink.v.hdr).head.0.load(Ordering::Relaxed),
                    0,
                    "abort published a head"
                );
                let marker_off = (head0 & (MN_RING_BYTES as u64 - 1)) as usize;
                let area = core::slice::from_raw_parts(sink.v.data.add(marker_off), 16);
                assert!(area.iter().all(|&x| x == 0xCC), "abort wrote a marker");
            }

            // Scratch under direct packing: +12 spills a >128 KiB region (sync record),
            // then +13 with a 5 MiB region grows past the retained scratch blob — the
            // superseded blob must be retired (not freed mid-pack) and released by
            // `mn_wm_scratch_done` after the record completes.
            {
                let scratch_in = vec![0x33u8; (MN_WM_SCRATCH_IN as usize) + 64];
                let mut p = P {
                    a: 0,
                    ptr_or_out: scratch_in.as_ptr() as u64,
                };
                let p_ptr = &raw mut p;
                let mut args = MnD3dArgs {
                    id: (base + 12) as u32,
                    flags: 0,
                    params: AlignU64(p_ptr.expose_provenance() as u64),
                };
                assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "scratch spill call");

                let big = vec![0x77u8; 5 * 1024 * 1024];
                let mut p2 = P {
                    a: 5120, // 5120 × 1 KiB = 5 MiB > the retained 4 MiB scratch blob
                    ptr_or_out: big.as_ptr() as u64,
                };
                let p2_ptr = &raw mut p2;
                args.id = (base + 13) as u32;
                args.params = AlignU64(p2_ptr.expose_provenance() as u64);
                assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "scratch growth call");
            }

            std::alloc::dealloc(raw, layout);
        }
    }
    /// G1 concurrency: 4 threads record a deterministic mix of fast, generic async,
    /// retry-sized, sync, and submit calls into their own drained rings (each starting
    /// at a different position near the lap end, so wraps land at different points),
    /// then verify exact sequence/payload integrity and no broken rings.
    #[cfg(feature = "ring")]
    #[test]
    fn direct_pack_concurrent_recorders_keep_ring_integrity() {
        use crate::ring::{mn_ring_done, mn_ring_next, mn_ring_view_init};
        use crate::types::{MN_RING_BLOB_BYTES, MN_RING_BYTES};

        #[repr(C)]
        struct P64 {
            a: u64,
            b: u64,
            c: u64,
            d: u64,
        }

        #[repr(C)]
        struct FakeProxy {
            vtbl: *const c_void,
            magic: u32,
            iface: i32,
            handle: u64,
            obj: *mut c_void,
        }

        const THREADS: usize = 4;
        const CALLS: usize = 100;

        let mut handles = Vec::new();
        for tid in 0..THREADS {
            handles.push(std::thread::spawn(move || {
                let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
                // SAFETY: The thread owns its ring blob and sink for its whole lifetime.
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
                        sync_reply_len: 24,
                    };
                    mn_ring_view_init(&raw mut sink.v, raw.cast());
                    // Dirty the ring so unwritten payload bytes are caught by the checks below.
                    ptr::write_bytes(sink.v.data, 0xCC, MN_RING_BYTES);
                    // A different near-lap-end start per thread (8-aligned, like every
                    // production head): the first record wraps at a different point in
                    // each ring.
                    let head0 = (MN_RING_BYTES as u64) - (tid as u64 * 104 + 40);
                    sink.head = head0;
                    sink.v.seen.0 = head0;
                    (*sink.v.hdr).head.0.store(head0, Ordering::Relaxed);
                    (*sink.v.hdr).tail.0.store(head0, Ordering::Relaxed);
                    tr_api::TEST_SINK.with(|c| c.set(&raw mut sink));

                    let proxy_a = FakeProxy {
                        vtbl: ptr::null(),
                        magic: MN_D3D_PROXY_MAGIC,
                        iface: 1,
                        handle: 0xAAAA_0000_0000_0000 | tid as u64,
                        obj: ptr::null_mut(),
                    };
                    let proxy_b = FakeProxy {
                        vtbl: ptr::null(),
                        magic: MN_D3D_PROXY_MAGIC,
                        iface: 2,
                        handle: 0xBBBB_0000_0000_0000 | tid as u64,
                        obj: ptr::null_mut(),
                    };
                    let in_bytes = [0x5Au8; 16];
                    let big = [0xC3u8; 8192];

                    // (id, flags, expected op, expected len, payload spot-check offset+len)
                    let base = MN_D3D_FIRST as usize;
                    let mut expected: Vec<(u32, u32, u64, usize, usize)> = Vec::new();
                    let mut p = P64 { a: 0, b: 0, c: 0, d: 0 };
                    let p_ptr = &raw mut p;
                    let mut seq = 0u64;
                    for i in 0..CALLS {
                        seq += 1;
                        // Sync shapes get their params clobbered by the simulated reply's
                        // unpack, so every call rewrites them from scratch.
                        (*p_ptr).a = 0;
                        (*p_ptr).b = 0;
                        (*p_ptr).c = 0xdead;
                        (*p_ptr).d = 0xbeef;
                        let (id, flags, op, len, spot) = match i % 5 {
                            0 => {
                                (*p_ptr).a = (&raw const proxy_a) as u64;
                                (*p_ptr).b = (&raw const proxy_b) as u64;
                                (base, 0u32, MN_OP_D3D + base as u32, 32usize, 0usize)
                            }
                            1 => {
                                (*p_ptr).b = (&raw const in_bytes) as u64;
                                (base + 3, 0, MN_OP_D3D + (base + 3) as u32, 40, 24)
                            }
                            2 => {
                                (*p_ptr).a = 8; // count: 8 × 1 KiB inline
                                (*p_ptr).b = (&raw const big) as u64;
                                (base + 13, 0, MN_OP_D3D + (base + 13) as u32, 16 + 8 + 8192, 24)
                            }
                            3 => {
                                (*p_ptr).b = (&raw const in_bytes) as u64;
                                (
                                    base + 9,
                                    0,
                                    MN_OP_D3D + (base + 9) as u32 | MN_REC_SYNC,
                                    40,
                                    24,
                                )
                            }
                            _ => {
                                (*p_ptr).a = (&raw const proxy_a) as u64;
                                (
                                    base + 7,
                                    0,
                                    MN_OP_D3D + (base + 7) as u32 | MN_REC_SUBMIT | MN_REC_SYNC,
                                    16,
                                    0,
                                )
                            }
                        };
                        let mut args = MnD3dArgs {
                            id: id as u32,
                            flags,
                            params: AlignU64(p_ptr.expose_provenance() as u64),
                        };
                        assert_eq!(mn_d3d_unix_call((&raw mut args).cast()), 0, "thread {tid} call {i}");
                        expected.push((op, len as u32, seq, spot, spot + if id == base + 13 { 8192 } else { 16 }));
                    }
                    tr_api::TEST_SINK.with(|c| c.set(ptr::null_mut()));

                    // Verify the ring: exact op/len/seq order, payload spot-checks, no breaks.
                    let mut cons = core::mem::zeroed::<crate::types::MnRingView>();
                    mn_ring_view_init(&raw mut cons, raw.cast());
                    let mut tail = head0;
                    cons.seen.0 = head0;
                    for (k, &(op, len, sq, spot, spot_end)) in expected.iter().enumerate() {
                        let got = mn_ring_next(&raw mut cons, &raw mut tail);
                        assert!(!got.is_null(), "thread {tid}: record {k} missing");
                        assert_eq!((*got).op, op, "thread {tid}: record {k} op");
                        assert_eq!((*got).len, len, "thread {tid}: record {k} len");
                        assert_eq!((*got).seq.0, sq, "thread {tid}: record {k} seq");
                        let payload = core::slice::from_raw_parts(cons.payload, len as usize);
                        assert!(
                            payload[spot..spot_end].iter().all(|&x| x != 0xCC),
                            "thread {tid}: record {k} payload not written"
                        );
                        // Handle-in shapes carry the converted proxy handle at offset 0.
                        if k % 5 == 0 || k % 5 == 4 {
                            let mut h = 0u64;
                            ptr::copy_nonoverlapping(cons.payload, (&raw mut h).cast::<u8>(), 8);
                            assert_eq!(h, proxy_a.handle, "thread {tid}: record {k} handle");
                        }
                        mn_ring_done(&raw mut cons, &raw mut tail);
                    }
                    assert!(
                        mn_ring_next(&raw mut cons, &raw mut tail).is_null(),
                        "thread {tid}: extra records"
                    );
                    assert_eq!(cons.broken, 0, "thread {tid}: broken ring");
                    assert_eq!(sink.seq, CALLS as u64, "thread {tid}: seq count");
                    std::alloc::dealloc(raw, layout);
                }
            }));
        }
        for h in handles {
            h.join().expect("stress thread panicked");
        }
    }
}
