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
}
