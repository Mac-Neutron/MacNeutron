//! Command ring producer/consumer operations (`vm/metal/ring.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{fence, Ordering};

use crate::types::{
    AlignU64, MnRec, MnRing, MnRingView, MN_OP_WRAP, MN_REC_MAX, MN_REC_SYNC, MN_RING_BYTES,
    MN_RING_DATA, MN_RING_REPLY,
};

const MASK: u64 = (MN_RING_BYTES as u64) - 1;

#[inline]
pub const fn mn_ring_rec_size(len: u32) -> u32 {
    size_of::<MnRec>() as u32 + ((len.wrapping_add(7)) & !7u32)
}

#[inline]
const fn rec_size_u64(len: u32) -> u64 {
    size_of::<MnRec>() as u64 + (((len as u64).wrapping_add(7)) & !7u64)
}

/// Initializes a `MnRingView` over `blob`.
///
/// # Safety
/// `v` must be valid for writes and `blob` must point to a valid ring blob of at least
/// `MN_RING_BLOB_BYTES` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_view_init(v: *mut MnRingView, blob: *mut c_void) {
    let base = blob.cast::<u8>();
    // SAFETY: Caller guarantees `v` and `blob` are valid.
    unsafe {
        ptr::write(
            v,
            MnRingView {
                hdr: blob.cast::<MnRing>(),
                data: base.add(MN_RING_DATA),
                reply: base.add(MN_RING_REPLY),
                seen: AlignU64(0),
                pending: 0,
                cur: MnRec::default(),
                payload: ptr::null(),
                broken: 0,
            },
        );
    }
}

/// Reserves a record of `len` payload bytes at `*head`.
///
/// # Safety
/// `v` and `head` must be valid pointers and `v` must be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_reserve(
    v: *mut MnRingView,
    head: *mut u64,
    len: u32,
) -> *mut MnRec {
    if len > MN_REC_MAX {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `v`, `v.hdr`, and `head` are valid.
    unsafe {
        let v = &mut *v;
        let hdr = &*v.hdr;
        let size = rec_size_u64(len);
        let mut h = *head;
        let mut off = h & MASK;
        let pad = if off + size > MN_RING_BYTES as u64 {
            (MN_RING_BYTES as u64) - off
        } else {
            0
        };
        if h + pad + size - v.seen.0 > MN_RING_BYTES as u64 {
            v.seen.0 = hdr.tail.0.load(Ordering::Acquire);
            if h + pad + size - v.seen.0 > MN_RING_BYTES as u64 {
                return ptr::null_mut();
            }
        }
        if pad != 0 {
            if pad >= size_of::<MnRec>() as u64 {
                let wrap = v.data.add(off as usize).cast::<MnRec>();
                ptr::addr_of_mut!((*wrap).op).write(MN_OP_WRAP);
            }
            h += pad;
            off = 0;
        }
        let r = v.data.add(off as usize).cast::<MnRec>();
        ptr::addr_of_mut!((*r).len).write(len);
        *head = h + size;
        r
    }
}

/// Publishes records up to `head` and invokes `wake(ctx)` if the consumer is parked.
///
/// # Safety
/// `v` must be initialized and `wake` (if `Some`) must be safe to call with `ctx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_publish(
    v: *mut MnRingView,
    head: u64,
    wake: Option<unsafe extern "C" fn(*mut c_void)>,
    ctx: *mut c_void,
) {
    // SAFETY: Caller guarantees `v` and `v.hdr` are valid.
    unsafe {
        let hdr = &*(*v).hdr;
        hdr.head.0.store(head, Ordering::Release);
        if let Some(wake_fn) = wake {
            fence(Ordering::SeqCst);
            if hdr.parked.0.load(Ordering::Relaxed) == 1
                && hdr
                    .parked
                    .0
                    .compare_exchange(1, 2, Ordering::SeqCst, Ordering::Relaxed)
                    .is_ok()
            {
                wake_fn(ctx);
            }
        }
    }
}

/// Reads the next record from the ring into `v.cur` and advances `*tail` past padding.
///
/// # Safety
/// `v` and `tail` must be valid pointers and `v` must be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_next(v: *mut MnRingView, tail: *mut u64) -> *const MnRec {
    // SAFETY: Caller guarantees `v`, `v.hdr`, and `tail` are valid.
    unsafe {
        let v = &mut *v;
        if v.broken != 0 {
            return ptr::null();
        }
        let hdr = &*v.hdr;
        let mut t = *tail;
        if t == v.seen.0 {
            v.seen.0 = hdr.head.0.load(Ordering::Acquire);
        }
        while t != v.seen.0 {
            let off = t & MASK;
            let room = (MN_RING_BYTES as u64) - off;
            let avail = v.seen.0 - t;
            if avail > MN_RING_BYTES as u64 {
                break;
            }
            if room >= size_of::<MnRec>() as u64 {
                ptr::copy_nonoverlapping(
                    v.data.add(off as usize),
                    (&raw mut v.cur).cast::<u8>(),
                    size_of::<MnRec>(),
                );
            }
            if room < size_of::<MnRec>() as u64 || v.cur.op == MN_OP_WRAP {
                if room > avail {
                    break;
                }
                t += room;
                *tail = t;
                continue;
            }
            let size = rec_size_u64(v.cur.len);
            if v.cur.len > MN_REC_MAX || size > room || size > avail {
                break;
            }
            *tail = t;
            v.payload = v.data.add(off as usize + size_of::<MnRec>());
            return &raw const v.cur;
        }
        *tail = t;
        if t != v.seen.0 {
            v.broken = 1;
        }
        ptr::null()
    }
}

/// Marks `v.cur` as finished and publishes `done_seq` / `tail` when required.
///
/// # Safety
/// `v` and `tail` must be valid pointers and `v` must be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_done(v: *mut MnRingView, tail: *mut u64) {
    // SAFETY: Caller guarantees `v`, `v.hdr`, and `tail` are valid.
    unsafe {
        let v = &mut *v;
        let hdr = &*v.hdr;
        let seq = v.cur.seq.0;
        let sync = (v.cur.op & MN_REC_SYNC) != 0;
        *tail += rec_size_u64(v.cur.len);
        v.pending = v.pending.wrapping_add(1);
        if !sync && v.pending < 64 && *tail != v.seen.0 {
            return;
        }
        v.pending = 0;
        hdr.done_seq.0.store(seq, Ordering::Release);
        hdr.tail.0.store(*tail, Ordering::Release);
    }
}

/// Attempts to park the consumer using the Dekker pair with `head`.
///
/// # Safety
/// `v` must be valid and initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_try_park(v: *mut MnRingView, tail: u64) -> c_int {
    // SAFETY: Caller guarantees `v` and `v.hdr` are valid.
    unsafe {
        let hdr = &*(*v).hdr;
        hdr.parked.0.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        if hdr.head.0.load(Ordering::Relaxed) != tail {
            hdr.parked.0.store(0, Ordering::Relaxed);
            return 0;
        }
        1
    }
}

/// Clears the consumer `parked` flag.
///
/// # Safety
/// `v` must be valid and initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_unpark(v: *mut MnRingView) {
    // SAFETY: Caller guarantees `v` and `v.hdr` are valid.
    unsafe {
        (*(*v).hdr).parked.0.store(0, Ordering::Relaxed);
    }
}

// G1 two-phase peek/commit: only the d3d-unix generic path (and tests) uses these;
// the 32-bit guest config builds `ring` without `d3d-unix`.
#[cfg(any(feature = "d3d-unix", test))]
/// A reserved-but-uncommitted ring slot (G1 direct packing): the producer fills `payload`
/// before any of `head`, `hdr.head`, or an `MN_OP_WRAP` marker is written, so a failed or
/// retried pack leaves the ring exactly as it was.
#[derive(Clone, Copy)]
pub(crate) struct RingSlot {
    /// Where the `MnRec` header goes on commit.
    pub rec: *mut MnRec,
    /// Where the payload goes on commit (`rec` + one `MnRec`).
    pub payload: *mut u8,
    /// Payload capacity: a multiple of 8, at most `MN_REC_MAX`.
    pub cap: u32,
    /// The producer head at peek time; commit requires it unchanged.
    pub start_head: u64,
    /// Bytes the wrap gap consumes (0 when the record does not wrap); the `MN_OP_WRAP`
    /// marker (if any) goes at `start_head & MASK` and is written only when this is
    /// `>= size_of::<MnRec>()`, exactly like `mn_ring_reserve`.
    pub wrap_pad: u64,
}

#[cfg(any(feature = "d3d-unix", test))]
/// Peeks a slot fitting at least `min_cap` payload bytes at `head`, writing nothing.
///
/// Mirrors `mn_ring_reserve`'s placement and fullness rules (single `tail` refresh of
/// `seen`, wrap only when the record cannot fit before the end of the lap) but commits
/// nothing: `head`, `hdr.head`, and any `MN_OP_WRAP` marker stay untouched until
/// [`mn_ring_commit_slot`]. Returns `None` when even a refreshed ring cannot offer
/// `min_cap` contiguous payload bytes.
///
/// # Safety
/// `v` must be initialized and `head` must be this view's current producer head.
pub(crate) unsafe fn mn_ring_peek_slot(
    v: *mut MnRingView,
    head: u64,
    min_cap: u32,
) -> Option<RingSlot> {
    if min_cap > MN_REC_MAX {
        return None;
    }
    // SAFETY: Caller guarantees `v` is initialized.
    unsafe {
        let v = &mut *v;
        let hdr = &*v.hdr;
        let mut seen = v.seen.0;
        let mut slot = peek_at(v, head, seen, min_cap);
        if slot.is_none() {
            // Same one-shot refresh `mn_ring_reserve` does when the ring looks full.
            seen = hdr.tail.0.load(Ordering::Acquire);
            v.seen.0 = seen;
            slot = peek_at(v, head, seen, min_cap);
        }
        slot
    }
}

// SAFETY: Caller guarantees `v` is initialized; `seen` is `v.seen.0` or a fresher `hdr.tail`.
#[cfg(any(feature = "d3d-unix", test))]
#[inline]
unsafe fn peek_at(v: &MnRingView, head: u64, seen: u64, min_cap: u32) -> Option<RingSlot> {
    // SAFETY: Caller guarantees `v` is initialized.
    unsafe {
        let bytes = MN_RING_BYTES as u64;
        let off = head & MASK;
        let room_lap = bytes - off;
        // Wrap only when even the minimum record cannot fit before the end of the lap
        // (the same rule `mn_ring_reserve` applies to the requested length).
        let (wrap_pad, max_by_lap) = if room_lap >= rec_size_u64(min_cap) {
            (0u64, room_lap - rec_size_u64(0))
        } else {
            (room_lap, bytes - rec_size_u64(0))
        };
        // The same fullness check `mn_ring_reserve` makes for the minimum record:
        // `head + wrap_pad + rec_size(min_cap) - seen > MN_RING_BYTES` means this
        // `seen` is stale or the ring is truly full (the caller refreshes once).
        let used = head.wrapping_add(wrap_pad).wrapping_sub(seen);
        if used.saturating_add(rec_size_u64(min_cap)) > bytes {
            return None;
        }
        // Adaptive capacity: as much contiguous payload as the lap end, the space left
        // against `seen`, and `MN_REC_MAX` allow — a multiple of 8 so `mn_wm_emit`'s
        // `n <= cap - len` check cannot admit a `pad8(n)` overflow.
        let avail = bytes - used;
        let cap = (max_by_lap.min(avail - rec_size_u64(0)).min(MN_REC_MAX as u64)) as u32 & !7u32;
        debug_assert!(cap >= min_cap, "space check must imply the minimum fits");
        let rec_off = if wrap_pad != 0 { 0u64 } else { off };
        let rec = v.data.add(rec_off as usize).cast::<MnRec>();
        Some(RingSlot {
            rec,
            payload: rec.cast::<u8>().add(size_of::<MnRec>()),
            cap,
            start_head: head,
            wrap_pad,
        })
    }
}

#[cfg(any(feature = "d3d-unix", test))]
/// Commits a [`mn_ring_peek_slot`]'d slot: writes the optional wrap marker and the record
/// header, then advances `*head`. Publishes nothing — the caller follows with
/// `mn_ring_publish` so the record and its payload become visible atomically.
///
/// # Safety
/// `v` and `head` must be valid, `head` must still equal `slot.start_head` (nothing else
/// advanced this producer's ring since the peek), and `len <= slot.cap`.
pub(crate) unsafe fn mn_ring_commit_slot(
    v: *mut MnRingView,
    head: *mut u64,
    slot: &RingSlot,
    op: u32,
    len: u32,
    seq: u64,
) {
    debug_assert_eq!(*head, slot.start_head, "ring head moved between peek and commit");
    debug_assert!(len <= slot.cap, "packed record exceeds its slot");
    // SAFETY: Caller guarantees `v`, `head`, and the slot invariants above.
    unsafe {
        let v = &mut *v;
        if slot.wrap_pad >= size_of::<MnRec>() as u64 {
            let wrap = v.data.add((slot.start_head & MASK) as usize).cast::<MnRec>();
            ptr::addr_of_mut!((*wrap).op).write(MN_OP_WRAP);
        }
        let r = slot.rec;
        ptr::addr_of_mut!((*r).op).write(op);
        ptr::addr_of_mut!((*r).len).write(len);
        ptr::addr_of_mut!((*r).seq).write(AlignU64(seq));
        *head = slot.start_head + slot.wrap_pad + rec_size_u64(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MN_OP_NOP, MN_RING_BLOB_BYTES};
    use core::sync::atomic::{AtomicUsize, Ordering as AtOrd};

    #[test]
    fn roundtrip_and_wrap() {
        let mut blob = vec![0u8; MN_RING_BLOB_BYTES];
        let mut prod = MnRingView {
            hdr: ptr::null_mut(),
            data: ptr::null_mut(),
            reply: ptr::null_mut(),
            seen: AlignU64(0),
            pending: 0,
            cur: MnRec::default(),
            payload: ptr::null(),
            broken: 0,
        };
        let mut cons = prod;
        // SAFETY: `blob` is sized to `MN_RING_BLOB_BYTES` and page-aligned enough for test.
        let mut head = 0u64;
        let mut tail = 0u64;
        unsafe {
            // Allocate 64-byte aligned blob buffer.
            let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
            let raw = std::alloc::alloc_zeroed(layout);
            assert!(!raw.is_null());
            blob.clear();
            mn_ring_view_init(&raw mut prod, raw.cast());
            mn_ring_view_init(&raw mut cons, raw.cast());

            // Reserve near end of ring to force wrap.
            let big = MN_REC_MAX;
            for i in 1..=5u64 {
                let rec = mn_ring_reserve(&raw mut prod, &raw mut head, big);
                assert!(!rec.is_null());
                (*rec).op = MN_OP_NOP | MN_REC_SYNC;
                (*rec).seq = AlignU64(i);
                let payload = rec.add(1).cast::<u8>();
                ptr::write_bytes(payload, i as u8, big as usize);
                mn_ring_publish(&raw mut prod, head, None, ptr::null_mut());

                let got = mn_ring_next(&raw mut cons, &raw mut tail);
                assert!(!got.is_null());
                assert_eq!((*got).seq.0, i);
                assert_eq!((*got).len, big);
                assert_eq!(*cons.payload, i as u8);
                mn_ring_done(&raw mut cons, &raw mut tail);
            }
            assert_eq!((*prod.hdr).done_seq.0.load(AtOrd::Acquire), 5);
            assert_eq!((*prod.hdr).tail.0.load(AtOrd::Acquire), tail);

            std::alloc::dealloc(raw, layout);
        }
    }

    #[test]
    fn park_wake_dekker() {
        static WOKEN: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn on_wake(_ctx: *mut c_void) {
            WOKEN.fetch_add(1, AtOrd::SeqCst);
        }

        let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
        // SAFETY: Aligned heap allocation freed at end of test.
        unsafe {
            let raw = std::alloc::alloc_zeroed(layout);
            let mut prod = core::mem::zeroed::<MnRingView>();
            let mut cons = core::mem::zeroed::<MnRingView>();
            mn_ring_view_init(&raw mut prod, raw.cast());
            mn_ring_view_init(&raw mut cons, raw.cast());

            let mut head = 0u64;
            let tail = 0u64;
            assert_eq!(mn_ring_try_park(&raw mut cons, tail), 1);

            let rec = mn_ring_reserve(&raw mut prod, &raw mut head, 8);
            assert!(!rec.is_null());
            (*rec).op = MN_OP_NOP;
            (*rec).seq = AlignU64(1);
            mn_ring_publish(&raw mut prod, head, Some(on_wake), ptr::null_mut());
            assert_eq!(WOKEN.load(AtOrd::SeqCst), 1);

            // Second publish while still marked woken (2) should not re-wake.
            let rec2 = mn_ring_reserve(&raw mut prod, &raw mut head, 8);
            (*rec2).op = MN_OP_NOP;
            (*rec2).seq = AlignU64(2);
            mn_ring_publish(&raw mut prod, head, Some(on_wake), ptr::null_mut());
            assert_eq!(WOKEN.load(AtOrd::SeqCst), 1);

            mn_ring_unpark(&raw mut cons);
            assert_eq!(mn_ring_try_park(&raw mut cons, tail), 0);
            std::alloc::dealloc(raw, layout);
        }
    }

    #[test]
    fn publish_without_wake_skips_parked_transition() {
        let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
        // SAFETY: Aligned heap allocation freed at end of test.
        unsafe {
            let raw = std::alloc::alloc_zeroed(layout);
            let mut prod = core::mem::zeroed::<MnRingView>();
            let mut cons = core::mem::zeroed::<MnRingView>();
            mn_ring_view_init(&raw mut prod, raw.cast());
            mn_ring_view_init(&raw mut cons, raw.cast());

            let mut head = 0u64;
            let tail = 0u64;
            assert_eq!(mn_ring_try_park(&raw mut cons, tail), 1);

            let rec = mn_ring_reserve(&raw mut prod, &raw mut head, 8);
            assert!(!rec.is_null());
            (*rec).op = MN_OP_NOP;
            (*rec).seq = AlignU64(1);
            mn_ring_publish(&raw mut prod, head, None, ptr::null_mut());

            assert_eq!((*prod.hdr).head.0.load(AtOrd::Acquire), head);
            assert_eq!((*prod.hdr).parked.0.load(AtOrd::Relaxed), 1);

            let got = mn_ring_next(&raw mut cons, &mut { tail });
            assert!(!got.is_null());
            assert_eq!((*got).seq.0, 1);
            std::alloc::dealloc(raw, layout);
        }
    }

    // ---- G1 two-phase peek/commit ----

    struct SlotBlob {
        raw: *mut u8,
        layout: std::alloc::Layout,
        prod: MnRingView,
        cons: MnRingView,
    }

    impl SlotBlob {
        fn new() -> SlotBlob {
            let layout = std::alloc::Layout::from_size_align(MN_RING_BLOB_BYTES, 64).unwrap();
            // SAFETY: Aligned heap allocation, freed in `Drop`.
            let raw = unsafe { std::alloc::alloc_zeroed(layout) };
            assert!(!raw.is_null());
            let mut prod;
            let mut cons;
            // SAFETY: `raw` is `MN_RING_BLOB_BYTES` and 64-aligned; zeroed views are
            // immediately re-initialized by `mn_ring_view_init`.
            unsafe {
                prod = core::mem::zeroed::<MnRingView>();
                cons = core::mem::zeroed::<MnRingView>();
                mn_ring_view_init(&raw mut prod, raw.cast());
                mn_ring_view_init(&raw mut cons, raw.cast());
            }
            SlotBlob { raw, layout, prod, cons }
        }
        fn dirty_data(&mut self) {
            // SAFETY: `prod.data` spans `MN_RING_BYTES` of the live blob.
            unsafe { ptr::write_bytes(self.prod.data, 0xCC, MN_RING_BYTES) };
        }
    }

    impl Drop for SlotBlob {
        fn drop(&mut self) {
            // SAFETY: `raw`/`layout` came from `SlotBlob::new`.
            unsafe { std::alloc::dealloc(self.raw, self.layout) };
        }
    }

    #[test]
    fn peek_writes_nothing_and_commit_roundtrips() {
        let mut b = SlotBlob::new();
        b.dirty_data();
        // SAFETY: `b.prod`/`b.cons` are initialized over a live blob.
        unsafe {
            let head0 = 0x1_0000_u64; // some non-zero free-running head
            b.prod.seen.0 = head0;
            let hdr_head_before = (*b.prod.hdr).head.0.load(AtOrd::Relaxed);
            let slot = mn_ring_peek_slot(&raw mut b.prod, head0, 64).expect("space");
            assert_eq!(slot.start_head, head0);
            assert_eq!(slot.wrap_pad, 0);
            assert!(slot.cap >= 64 && slot.cap <= MN_REC_MAX && slot.cap % 8 == 0);
            // Peek must not have touched the ring data or the published head.
            let data = core::slice::from_raw_parts(b.prod.data, MN_RING_BYTES);
            assert!(data.iter().all(|&x| x == 0xCC), "peek wrote into the ring");
            assert_eq!((*b.prod.hdr).head.0.load(AtOrd::Relaxed), hdr_head_before);

            // Pack a payload into the slot, then commit and read it back.
            let payload = [0x5Au8; 64];
            ptr::copy_nonoverlapping(payload.as_ptr(), slot.payload, 64);
            let mut head = head0;
            mn_ring_commit_slot(&raw mut b.prod, &raw mut head, &slot, MN_OP_NOP | MN_REC_SYNC, 64, 7);
            assert_eq!(head, head0 + 16 + 64);
            mn_ring_publish(&raw mut b.prod, head, None, ptr::null_mut());

            let mut tail = head0;
            b.cons.seen.0 = head0; // the consumer tracks the producer's pre-commit head
            let got = mn_ring_next(&raw mut b.cons, &raw mut tail);
            assert!(!got.is_null());
            assert_eq!((*got).op, MN_OP_NOP | MN_REC_SYNC);
            assert_eq!((*got).len, 64);
            assert_eq!((*got).seq.0, 7);
            assert_eq!(core::slice::from_raw_parts(b.cons.payload, 64), payload);
            mn_ring_done(&raw mut b.cons, &raw mut tail);
        }
    }

    #[test]
    fn peek_commit_wrap_marker_and_8byte_gap() {
        // Wrap with a >= 16-byte gap: the marker is written and the consumer skips it.
        let mut b = SlotBlob::new();
        b.dirty_data();
        // SAFETY: `b.prod`/`b.cons` are initialized over a live blob.
        unsafe {
            let bytes = MN_RING_BYTES as u64;
            let head0 = bytes - 24; // room_lap == 24 -> wrap_pad == 24 (8-aligned, as production heads are)
            b.prod.seen.0 = head0;
            let slot = mn_ring_peek_slot(&raw mut b.prod, head0, 64).expect("wrap space");
            assert_eq!(slot.wrap_pad, 24);
            assert_eq!(slot.cap, MN_REC_MAX);
            ptr::write_bytes(slot.payload, 0x5A, 32);
            let mut head = head0;
            mn_ring_commit_slot(&raw mut b.prod, &raw mut head, &slot, MN_OP_NOP, 32, 1);
            // The marker sits at the lap end; the record at offset 0 of the next lap.
            let marker = b.prod.data.add((head0 & (MN_RING_BYTES as u64 - 1)) as usize).cast::<MnRec>();
            assert_eq!((*marker).op, MN_OP_WRAP);
            assert_eq!(head, head0 + 24 + 16 + 32);
            mn_ring_publish(&raw mut b.prod, head, None, ptr::null_mut());
            let mut tail = head0;
            b.cons.seen.0 = head0; // the consumer tracks the producer's pre-commit head
            let got = mn_ring_next(&raw mut b.cons, &raw mut tail);
            assert!(!got.is_null());
            assert_eq!((*got).op, MN_OP_NOP);
            assert_eq!((*got).len, 32);
            assert_eq!(core::slice::from_raw_parts(b.cons.payload, 32), [0x5Au8; 32]);
            mn_ring_done(&raw mut b.cons, &raw mut tail);
        }

        // Wrap with an 8-byte gap: no marker (matches `mn_ring_reserve`), consumer skips it.
        let mut b2 = SlotBlob::new();
        b2.dirty_data();
        // SAFETY: `b2.prod`/`b2.cons` are initialized over a live blob.
        unsafe {
            let bytes = MN_RING_BYTES as u64;
            let head0 = bytes - 8; // room_lap == 8 -> wrap_pad == 8 < size_of::<MnRec>()
            b2.prod.seen.0 = head0;
            let slot = mn_ring_peek_slot(&raw mut b2.prod, head0, 64).expect("wrap space");
            assert_eq!(slot.wrap_pad, 8);
            ptr::write_bytes(slot.payload, 0x6B, 16);
            let mut head = head0;
            mn_ring_commit_slot(&raw mut b2.prod, &raw mut head, &slot, MN_OP_NOP, 16, 2);
            // The 8-byte gap stays untouched (no marker written into it).
            let gap =
                core::slice::from_raw_parts(b2.prod.data.add((head0 & (MN_RING_BYTES as u64 - 1)) as usize), 8);
            assert!(gap.iter().all(|&x| x == 0xCC), "8-byte gap must not get a marker");
            mn_ring_publish(&raw mut b2.prod, head, None, ptr::null_mut());
            let mut tail = head0;
            b2.cons.seen.0 = head0; // the consumer tracks the producer's pre-commit head
            let got = mn_ring_next(&raw mut b2.cons, &raw mut tail);
            assert!(!got.is_null());
            assert_eq!((*got).len, 16);
            assert_eq!(core::slice::from_raw_parts(b2.cons.payload, 16), [0x6Bu8; 16]);
            mn_ring_done(&raw mut b2.cons, &raw mut tail);
        }
    }

    #[test]
    fn peek_abort_leaves_ring_untouched_and_full_ring_is_none() {
        let mut b = SlotBlob::new();
        b.dirty_data();
        // SAFETY: `b.prod` is initialized over a live blob.
        unsafe {
            let bytes = MN_RING_BYTES as u64;
            let head0 = bytes - 24;
            b.prod.seen.0 = head0;
            // Peek a wrapping slot, then abort (never commit): nothing may be published.
            let slot = mn_ring_peek_slot(&raw mut b.prod, head0, 64).expect("wrap space");
            ptr::write_bytes(slot.payload, 0x5A, 32); // partial pack data
            let data = core::slice::from_raw_parts(b.prod.data, MN_RING_BYTES);
            // Only the slot payload area may hold pack data; the marker area must stay dirty.
            let marker_off = (head0 & (MN_RING_BYTES as u64 - 1)) as usize;
            assert!(
                data[marker_off..marker_off + 16].iter().all(|&x| x == 0xCC),
                "abort wrote a marker"
            );
            assert_eq!((*b.prod.hdr).head.0.load(AtOrd::Relaxed), 0, "abort published a head");

            // A truly full ring (consumer never advances) yields None even after the refresh.
            let mut full = SlotBlob::new();
            full.prod.seen.0 = 0;
            (*full.prod.hdr).tail.0.store(0, AtOrd::Relaxed);
            assert!(mn_ring_peek_slot(&raw mut full.prod, MN_RING_BYTES as u64, 64).is_none());
            assert!(mn_ring_peek_slot(&raw mut full.prod, MN_RING_BYTES as u64, MN_REC_MAX).is_none());
            // min_cap above the record maximum is rejected outright.
            assert!(mn_ring_peek_slot(&raw mut b.prod, 0, MN_REC_MAX + 1).is_none());
        }
    }

    #[test]
    fn peek_refreshes_stale_seen_from_tail() {
        let mut b = SlotBlob::new();
        // SAFETY: `b.prod` is initialized over a live blob.
        unsafe {
            // Stale `seen` (0) with the consumer having consumed a full lap: the first
            // attempt looks full, the one-shot `tail` refresh must rescue it.
            b.prod.seen.0 = 0;
            (*b.prod.hdr).tail.0.store(MN_RING_BYTES as u64, AtOrd::Relaxed);
            let head0 = MN_RING_BYTES as u64 + 104;
            let slot = mn_ring_peek_slot(&raw mut b.prod, head0, 64).expect("refresh rescues");
            assert_eq!(b.prod.seen.0, MN_RING_BYTES as u64, "refresh not persisted");
            assert!(slot.cap >= 64);
            // cap is bounded by the lap end from `head0` (offset 104).
            assert!(slot.cap <= (MN_RING_BYTES - 120) as u32);
        }
    }
}
