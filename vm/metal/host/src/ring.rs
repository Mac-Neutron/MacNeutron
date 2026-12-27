//! Pure-Rust port of `vm/metal/proto.h` and `vm/metal/ring.{h,c}`.
//!
//! One producer (a guest thread) and one consumer (its host thread) share a ring blob.
//! Positions are free-running byte counts; records are 8-byte aligned and never straddle
//! the end of the record area. The `parked` flag and `head` form a Dekker pair with
//! `SeqCst` fences so a wake is never lost.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{fence, AtomicI32, AtomicU32, AtomicU64, Ordering};

pub const MN_CAPSET_DXMT: u32 = 24;
pub const MN_PAGE: usize = 16384;

pub const MN_RING_BYTES: usize = 1 << 20;
pub const MN_REPLY_BYTES: usize = 64 << 10;
pub const MN_RING_DATA: usize = 4096;
pub const MN_RING_REPLY: usize = MN_RING_DATA + MN_RING_BYTES;
pub const MN_RING_BLOB_BYTES: usize = (MN_RING_REPLY + MN_REPLY_BYTES).div_ceil(MN_PAGE) * MN_PAGE;
pub const MN_REC_MAX: u32 = (MN_RING_BYTES / 4) as u32;
pub const MN_MAX_RINGS: usize = 256;
pub const MN_ATTACHED: u32 = 0x4154_5441;

pub const MN_REC_SYNC: u32 = 0x8000_0000;
pub const MN_REC_SUBMIT: u32 = 0x4000_0000;
pub const MN_TRAP_BLOB_ID: u64 = 1u64 << 63;

pub const MN_CTRL_RING_ATTACH: u32 = 1;
pub const MN_CTRL_RING_DETACH: u32 = 2;
pub const MN_CTRL_WAKE: u32 = 3;
pub const MN_CTRL_WAIT: u32 = 4;
pub const MN_CTRL_PEEK: u32 = 5;
pub const MN_CTRL_NOTIFY_WAIT: u32 = 6;

pub const MN_OP_WRAP: u32 = 0;
pub const MN_OP_NOP: u32 = 1;
pub const MN_OP_BLOB_RELEASE: u32 = 2;
pub const MN_OP_TEST_ECHO: u32 = 0x100;
pub const MN_OP_TEST_SET: u32 = 0x101;
pub const MN_OP_TEST_GET: u32 = 0x102;
pub const MN_OP_TEST_FILL: u32 = 0x103;
pub const MN_OP_TEST_SUM: u32 = 0x104;
pub const MN_OP_TEST_DELAY: u32 = 0x105;
pub const MN_OP_TEST_ERRORS: u32 = 0x106;
pub const MN_OP_TEST_HOLD: u32 = 0x107;

pub const MN_E2BIG: i32 = -7;
pub const MN_EINVAL: i32 = -22;
pub const MN_ENOSYS: i32 = -38;

pub const MN_PROBE_MAGIC: u64 = 0x4d4e_4458_4d54_0001;

const MASK: usize = MN_RING_BYTES - 1;

#[repr(C, align(128))]
pub struct MnRing {
    pub head: AtomicU64,
    _pad0: [u8; 120],
    pub tail: AtomicU64,
    _pad1: [u8; 120],
    pub done_seq: AtomicU64,
    _pad2: [u8; 120],
    pub parked: AtomicU32,
    _pad3: [u8; 124],
    pub reply_len: AtomicU32,
    pub reply_status: AtomicI32,
    _pad4: [u8; 120],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnRec {
    pub op: u32,
    pub len: u32,
    pub seq: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnCtrl {
    pub msg_type: u32,
    pub reserved: u32,
    pub ring_blob: u64,
    pub arg: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnTestFill {
    pub blob_id: u64,
    pub offset: u64,
    pub len: u64,
    pub byte: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnTestSum {
    pub blob_id: u64,
    pub offset: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnTestHold {
    pub blob_id: u64,
    pub ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnMark {
    pub ring: *mut c_void,
    pub pos: u64,
    pub serial: u64,
}

// Compile-time ABI layout checks matching proto.h _Static_asserts.
const _: () = {
    assert!(size_of::<MnRec>() == 16);
    assert!(size_of::<MnCtrl>() == 24);
    assert!(offset_of!(MnRing, head) == 0);
    assert!(offset_of!(MnRing, tail) == 128);
    assert!(offset_of!(MnRing, done_seq) == 256);
    assert!(offset_of!(MnRing, parked) == 384);
    assert!(offset_of!(MnRing, reply_len) == 512);
    assert!(offset_of!(MnRing, reply_status) == 516);
    assert!(size_of::<MnRing>() == 640);
    assert!(size_of::<MnRing>() <= MN_RING_DATA);
    assert!(size_of::<MnTestFill>() == 32);
    assert!(size_of::<MnTestSum>() == 24);
    assert!(size_of::<MnTestHold>() == 16);
};

#[inline]
pub const fn mn_ring_rec_size(len: u32) -> u32 {
    size_of::<MnRec>() as u32 + ((len.wrapping_add(7)) & !7u32)
}

#[inline]
const fn rec_size_u64(len: u32) -> u64 {
    size_of::<MnRec>() as u64 + (((len as u64) + 7) & !7u64)
}

pub struct MnRingView {
    pub hdr: *mut MnRing,
    pub data: *mut u8,
    pub reply: *mut u8,
    pub seen: u64,
    pub pending: u32,
    pub cur: MnRec,
    pub payload: *const u8,
    pub broken: bool,
}

// SAFETY: `MnRingView` only holds raw pointers into a page-aligned shared ring blob
// whose lifetime outlives the view (managed by executor blob hold / ring lifecycle).
unsafe impl Send for MnRingView {}

impl MnRingView {
    /// Initializes a view over a ring blob of at least `MN_RING_BLOB_BYTES` bytes.
    ///
    /// # Safety
    /// `blob` must point to a valid, page-aligned allocation of at least `MN_RING_BLOB_BYTES`
    /// bytes that remains mapped for the lifetime of this view.
    pub unsafe fn init(blob: *mut u8) -> Self {
        // SAFETY: Caller guarantees `blob` spans `MN_RING_BLOB_BYTES`, which exceeds
        // `MN_RING_REPLY + MN_REPLY_BYTES`.
        unsafe {
            Self {
                hdr: blob.cast::<MnRing>(),
                data: blob.add(MN_RING_DATA),
                reply: blob.add(MN_RING_REPLY),
                seen: 0,
                pending: 0,
                cur: MnRec::default(),
                payload: ptr::null(),
                broken: false,
            }
        }
    }

    #[inline]
    pub fn hdr(&self) -> &MnRing {
        // SAFETY: `self.hdr` points to the valid `MnRing` header at offset 0 of the ring blob.
        unsafe { &*self.hdr }
    }

    /// Consumer: returns the next record (`cur` updated, `payload` pointing to `cur.len` bytes),
    /// advancing `*tail` past any wrap padding, or `None` if caught up or broken.
    pub fn next(&mut self, tail: &mut u64) -> Option<MnRec> {
        if self.broken {
            return None;
        }
        if *tail == self.seen {
            self.seen = self.hdr().head.load(Ordering::Acquire);
        }
        while *tail != self.seen {
            let off = (*tail as usize) & MASK;
            let room = (MN_RING_BYTES - off) as u64;
            let avail = self.seen.wrapping_sub(*tail);
            if avail > MN_RING_BYTES as u64 {
                break;
            }
            if room >= size_of::<MnRec>() as u64 {
                // SAFETY: `off + size_of::<MnRec>() <= MN_RING_BYTES`, so the header lies inside
                // the ring data region; byte copy avoids alignment assumptions on guest memory.
                unsafe {
                    ptr::copy_nonoverlapping(
                        self.data.add(off),
                        (&raw mut self.cur).cast::<u8>(),
                        size_of::<MnRec>(),
                    );
                }
            }
            if room < size_of::<MnRec>() as u64 || self.cur.op == MN_OP_WRAP {
                if room > avail {
                    break;
                }
                *tail += room;
                continue;
            }
            if self.cur.len > MN_REC_MAX {
                break;
            }
            let size = rec_size_u64(self.cur.len);
            if size > room || size > avail {
                break;
            }
            // SAFETY: `size <= room` ensures `off + size_of::<MnRec>() + cur.len <= MN_RING_BYTES`.
            self.payload = unsafe { self.data.add(off + size_of::<MnRec>()) };
            return Some(self.cur);
        }
        if *tail != self.seen {
            self.broken = true;
        }
        None
    }

    /// Consumer: finishes `cur` (after any reply was written), advancing `*tail` and publishing
    /// `done_seq` and `tail` on sync records, every 64 records, or when caught up to `seen`.
    /// Returns `true` iff `done_seq` and `tail` were published — callers gate their
    /// completion-fence / waiter check on this (H4: ~63/64 async records publish nothing).
    pub fn done(&mut self, tail: &mut u64) -> bool {
        let seq = self.cur.seq;
        let sync = (self.cur.op & MN_REC_SYNC) != 0;
        *tail += rec_size_u64(self.cur.len);
        if !sync {
            self.pending += 1;
            if self.pending < 64 && *tail != self.seen {
                return false;
            }
        }
        self.pending = 0;
        let hdr = self.hdr();
        hdr.done_seq.store(seq, Ordering::Release);
        hdr.tail.store(*tail, Ordering::Release);
        true
    }

    /// Consumer: returns `true` if parked and no record arrived after `tail`; `false` if work arrived.
    pub fn try_park(&self, tail: u64) -> bool {
        let hdr = self.hdr();
        hdr.parked.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        if hdr.head.load(Ordering::Relaxed) != tail {
            hdr.parked.store(0, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Consumer: clears the parked state after waking.
    pub fn unpark(&self) {
        self.hdr().parked.store(0, Ordering::Relaxed);
    }

    /// Producer (used in tests): reserves space for `len` payload bytes, advancing `*head`.
    #[cfg(test)]
    pub fn reserve(&mut self, head: &mut u64, len: u32) -> Option<*mut MnRec> {
        if len > MN_REC_MAX {
            return None;
        }
        let size = rec_size_u64(len);
        let mut off = (*head as usize) & MASK;
        let pad = if off as u64 + size > MN_RING_BYTES as u64 {
            (MN_RING_BYTES - off) as u64
        } else {
            0
        };
        if head.wrapping_add(pad + size).wrapping_sub(self.seen) > MN_RING_BYTES as u64 {
            self.seen = self.hdr().tail.load(Ordering::Acquire);
            if head.wrapping_add(pad + size).wrapping_sub(self.seen) > MN_RING_BYTES as u64 {
                return None;
            }
        }
        if pad != 0 {
            if pad >= size_of::<MnRec>() as u64 {
                // SAFETY: `off` has at least `size_of::<MnRec>()` bytes remaining before wrap.
                unsafe {
                    let wrap = self.data.add(off).cast::<MnRec>();
                    ptr::write(&raw mut (*wrap).op, MN_OP_WRAP);
                }
            }
            *head += pad;
            off = 0;
        }
        // SAFETY: `off + size <= MN_RING_BYTES` is guaranteed by the wrap check above.
        let r = unsafe { self.data.add(off).cast::<MnRec>() };
        // SAFETY: `r` points inside the reserved region of the ring data buffer.
        unsafe {
            (*r).len = len;
        }
        *head += size;
        Some(r)
    }

    /// Producer (used in tests): publishes `head` and wakes the consumer once per park.
    #[cfg(test)]
    pub fn publish<F: FnOnce()>(&self, head: u64, wake: Option<F>) {
        let hdr = self.hdr();
        hdr.head.store(head, Ordering::Release);
        fence(Ordering::SeqCst);
        if hdr.parked.load(Ordering::Relaxed) == 1
            && hdr
                .parked
                .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            if let Some(w) = wake {
                w();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::{Arc, Condvar, Mutex};

    struct TestBlob(*mut u8);

    impl TestBlob {
        fn new() -> Self {
            // SAFETY: Anonymous private mapping of `MN_RING_BLOB_BYTES` for ring tests.
            let p = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    MN_RING_BLOB_BYTES,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_ANON | libc::MAP_PRIVATE,
                    -1,
                    0,
                )
            };
            assert_ne!(p, libc::MAP_FAILED);
            Self(p.cast::<u8>())
        }

        fn reset(&self) {
            // SAFETY: Zeroes the `MnRing` header at the start of the valid ring blob.
            unsafe {
                ptr::write_bytes(self.0, 0, size_of::<MnRing>());
            }
        }
    }

    impl Drop for TestBlob {
        fn drop(&mut self) {
            // SAFETY: Unmaps the allocation created in `TestBlob::new`.
            unsafe {
                libc::munmap(self.0.cast::<c_void>(), MN_RING_BLOB_BYTES);
            }
        }
    }

    fn now_ns() -> u64 {
        // SAFETY: `CLOCK_UPTIME_RAW` is a valid clock id on macOS.
        unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) }
    }

    extern "C" {
        fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
    }

    fn len_of(i: u64) -> u32 {
        ((i * 7919) % 4097) as u32
    }

    #[test]
    fn ring_records_and_park_and_corrupt() {
        const N_RECORDS: u64 = 1_000_000;
        let blob = TestBlob::new();
        let blob_addr = blob.0 as usize;

        // 1. records: 1M records of 0..=4096 payload bytes across >100 wraps.
        {
            blob.reset();
            // SAFETY: `blob.0` is a valid ring blob.
            let mut pv = unsafe { MnRingView::init(blob.0) };
            let stop = Arc::new(AtomicBool::new(false));
            let consumed = Arc::new(AtomicU64::new(0));
            let stop_c = Arc::clone(&stop);
            let consumed_c = Arc::clone(&consumed);

            let t = std::thread::spawn(move || {
                // SAFETY: `blob_addr` remains mapped until `t.join()`.
                let mut cv = unsafe { MnRingView::init(blob_addr as *mut u8) };
                let mut tail = 0u64;
                let mut prev = 0u64;
                loop {
                    if let Some(r) = cv.next(&mut tail) {
                        assert_eq!(r.seq, prev + 1);
                        assert_eq!(r.op, 0x100 + (r.seq % 7) as u32);
                        // SAFETY: `cv.payload` points to `r.len` valid bytes inside the ring.
                        let slice =
                            unsafe { std::slice::from_raw_parts(cv.payload, r.len as usize) };
                        for (j, &b) in slice.iter().enumerate() {
                            assert_eq!(b, (r.seq.wrapping_add(j as u64)) as u8);
                        }
                        prev = r.seq;
                        consumed_c.store(prev, Ordering::Relaxed);
                        cv.done(&mut tail);
                        continue;
                    }
                    if stop_c.load(Ordering::Acquire) && cv.next(&mut tail).is_none() {
                        return;
                    }
                }
            });

            let mut head = 0u64;
            for i in 1..=N_RECORDS {
                let len = len_of(i);
                let r = loop {
                    if let Some(r) = pv.reserve(&mut head, len) {
                        break r;
                    }
                    std::thread::yield_now();
                };
                // SAFETY: `r` points to reserved space for `MnRec` + `len` payload bytes.
                unsafe {
                    (*r).op = 0x100 + (i % 7) as u32;
                    (*r).seq = i;
                    let pay = r.add(1).cast::<u8>();
                    for j in 0..len as usize {
                        *pay.add(j) = i.wrapping_add(j as u64) as u8;
                    }
                }
                pv.publish::<fn()>(head, None);
            }
            while pv.hdr().done_seq.load(Ordering::Acquire) != N_RECORDS {
                std::thread::yield_now();
            }
            stop.store(true, Ordering::Release);
            t.join().unwrap();
            assert_eq!(consumed.load(Ordering::Relaxed), N_RECORDS);
            assert!(head > 100 * MN_RING_BYTES as u64);
        }

        // 2. park: 200 bursts with 0..3 ms gaps; one wake per park.
        {
            blob.reset();
            // SAFETY: `blob.0` is a valid ring blob.
            let mut pv = unsafe { MnRingView::init(blob.0) };
            let stop = Arc::new(AtomicBool::new(false));
            let wake_state = Arc::new((Mutex::new(false), Condvar::new()));
            let wakes = Arc::new(AtomicUsize::new(0));

            let stop_c = Arc::clone(&stop);
            let wake_c = Arc::clone(&wake_state);
            let t = std::thread::spawn(move || {
                // SAFETY: `blob_addr` remains mapped until `t.join()`.
                let mut cv = unsafe { MnRingView::init(blob_addr as *mut u8) };
                let mut tail = 0u64;
                let mut idle = now_ns();
                let mut prev = 0u64;
                loop {
                    if let Some(r) = cv.next(&mut tail) {
                        assert_eq!(r.seq, prev + 1);
                        prev = r.seq;
                        cv.done(&mut tail);
                        idle = now_ns();
                        continue;
                    }
                    if stop_c.load(Ordering::Acquire) && cv.next(&mut tail).is_none() {
                        return;
                    }
                    if now_ns().wrapping_sub(idle) < 500_000 {
                        continue;
                    }
                    if !cv.try_park(tail) {
                        continue;
                    }
                    let (mu, cv_cond) = &*wake_c;
                    let mut pending = mu.lock().unwrap();
                    while !*pending && !stop_c.load(Ordering::Acquire) {
                        pending = cv_cond.wait(pending).unwrap();
                    }
                    *pending = false;
                    drop(pending);
                    cv.unpark();
                    idle = now_ns();
                }
            });

            let wake_fn = || {
                let (mu, cv_cond) = &*wake_state;
                let mut pending = mu.lock().unwrap();
                *pending = true;
                wakes.fetch_add(1, Ordering::Relaxed);
                cv_cond.notify_one();
            };

            let mut head = 0u64;
            let mut seq = 0u64;
            let mut rng: u32 = 7;
            for _ in 0..200 {
                rng = rng.wrapping_mul(1103515245).wrapping_add(12345);
                let n = 1 + ((rng >> 16) % 50);
                for _ in 0..n {
                    seq += 1;
                    let len = len_of(seq) % 512;
                    let r = loop {
                        if let Some(r) = pv.reserve(&mut head, len) {
                            break r;
                        }
                        std::thread::yield_now();
                    };
                    // SAFETY: `r` points to reserved space.
                    unsafe {
                        (*r).op = 0x100 + (seq % 7) as u32;
                        (*r).seq = seq;
                        let pay = r.add(1).cast::<u8>();
                        for j in 0..len as usize {
                            *pay.add(j) = seq.wrapping_add(j as u64) as u8;
                        }
                    }
                    pv.publish(head, Some(wake_fn));
                }
                rng = rng.wrapping_mul(1103515245).wrapping_add(12345);
                let us = ((rng >> 16) % 3000) as u64;
                std::thread::sleep(std::time::Duration::from_micros(us));
            }
            let t0 = now_ns();
            while pv.hdr().done_seq.load(Ordering::Acquire) != seq
                && now_ns().wrapping_sub(t0) < 100_000_000
            {
                std::thread::sleep(std::time::Duration::from_micros(100));
            }
            assert_eq!(pv.hdr().done_seq.load(Ordering::Acquire), seq);
            stop.store(true, Ordering::Release);
            wake_fn();
            t.join().unwrap();
            let w = wakes.load(Ordering::Relaxed);
            assert!(w > 0 && w <= 400);
        }

        // 3. corrupt: header rewritten after publish & padding past head.
        {
            blob.reset();
            // SAFETY: `blob.0` is a valid ring blob.
            let mut pv = unsafe { MnRingView::init(blob.0) };
            // SAFETY: `blob.0` is a valid ring blob.
            let mut cv = unsafe { MnRingView::init(blob.0) };
            let mut head = 0u64;
            let mut tail = 0u64;

            let r = pv.reserve(&mut head, 64).unwrap();
            // SAFETY: `r` points to reserved record.
            unsafe {
                (*r).op = 0x101;
                (*r).seq = 1;
            }
            pv.publish::<fn()>(head, None);
            // SAFETY: Corrupting `len` to simulate malicious guest memory.
            unsafe {
                (*r).len = 0x7fff_ffff;
            }
            assert!(cv.next(&mut tail).is_none());
            assert!(cv.broken);

            blob.reset();
            // SAFETY: `blob.0` is a valid ring blob.
            let mut pv = unsafe { MnRingView::init(blob.0) };
            // SAFETY: `blob.0` is a valid ring blob.
            let mut cv = unsafe { MnRingView::init(blob.0) };
            head = 0;
            tail = 0;
            let r = pv.reserve(&mut head, 0).unwrap();
            // SAFETY: `r` points to reserved record.
            unsafe {
                (*r).op = MN_OP_WRAP;
            }
            pv.publish::<fn()>(head, None);
            assert!(cv.next(&mut tail).is_none());
            assert!(cv.broken);
        }
    }

    #[test]
    fn ring_done_publish_gating() {
        let blob = TestBlob::new();
        blob.reset();
        // SAFETY: `blob.0` is a valid ring blob for producer and consumer views.
        let mut pv = unsafe { MnRingView::init(blob.0) };
        // SAFETY: `blob.0` is a valid ring blob for the consumer view.
        let mut cv = unsafe { MnRingView::init(blob.0) };

        // Publish 100 async records up front so the consumer falls behind `seen` and the
        // every-64 / catch-up publish rules are exercised deterministically (H4).
        let mut head = 0u64;
        for i in 1..=100u32 {
            let r = pv.reserve(&mut head, 0).unwrap();
            // SAFETY: `r` points to reserved ring record space.
            unsafe {
                (*r).op = MN_OP_NOP;
                (*r).len = 0;
                (*r).seq = i as u64;
            }
        }
        pv.publish::<fn()>(head, None);

        let mut tail = 0u64;
        for i in 1..=100u64 {
            let rec = cv.next(&mut tail).expect("record");
            assert_eq!(rec.seq, i);
            let published = cv.done(&mut tail);
            // Records 1..63 defer (pending < 64, behind `seen`); record 64 publishes on the
            // counter; 65..99 defer again; record 100 publishes on catch-up (`tail == seen`).
            assert_eq!(published, i == 64 || i == 100, "record {i}");
        }

        // A sync record publishes immediately regardless of `pending`.
        let r = pv.reserve(&mut head, 0).unwrap();
        // SAFETY: `r` points to reserved ring record space.
        unsafe {
            (*r).op = MN_OP_NOP | MN_REC_SYNC;
            (*r).len = 0;
            (*r).seq = 101;
        }
        pv.publish::<fn()>(head, None);
        let rec = cv.next(&mut tail).expect("sync record");
        assert_eq!(rec.seq, 101);
        assert!(cv.done(&mut tail));
        assert_eq!(cv.hdr().done_seq.load(Ordering::Acquire), 101);
    }
}
