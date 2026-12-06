use super::*;
use core::sync::atomic::AtomicBool;
use std::collections::HashMap;
use std::sync::Arc;

struct MockBlob {
    mem: Vec<u8>,
    released: Arc<AtomicBool>,
}

struct MockHold {
    released: Arc<AtomicBool>,
}

static MOCK_BLOBS: Mutex<Option<HashMap<u64, MockBlob>>> = Mutex::new(None);

pub(super) fn mock_blob_hold(
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    let mut guard = MOCK_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let Some(b) = map.get_mut(&blob_id) else {
        return ptr::null_mut();
    };
    let end = offset.saturating_add(len) as usize;
    if end > b.mem.len() {
        return ptr::null_mut();
    }
    let h = Box::new(MockHold {
        released: Arc::clone(&b.released),
    });
    // SAFETY: Caller passes valid `hold` out pointer.
    unsafe { *hold = Box::into_raw(h).cast::<c_void>() };
    // SAFETY: `offset < b.mem.len()` verified above.
    unsafe { b.mem.as_mut_ptr().add(offset as usize).cast::<c_void>() }
}

pub(super) fn mock_blob_release(hold: *mut c_void) {
    if hold.is_null() {
        return;
    }
    // SAFETY: `hold` came from `Box::into_raw` in `mock_blob_hold`.
    let h = unsafe { Box::from_raw(hold.cast::<MockHold>()) };
    h.released.store(true, Ordering::SeqCst);
}

fn register_blob(blob_id: u64, size: usize) -> Arc<AtomicBool> {
    let released = Arc::new(AtomicBool::new(false));
    let mut guard = MOCK_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.insert(
        blob_id,
        MockBlob {
            mem: vec![0xA5u8; size],
            released: Arc::clone(&released),
        },
    );
    released
}

fn clear_blobs() {
    let mut guard = MOCK_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = guard.as_mut() {
        map.clear();
    }
}

#[test]
fn arena_add_coalescing_zeroing_and_reap() {
    let _g = crate::test_lock();
    clear_blobs();

    // Rejects zero, unaligned, and unknown blobs.
    assert_eq!(mn_d3d_arena_add(10, 1, 0, 0), -1);
    assert_eq!(mn_d3d_arena_add(10, 1, 1, PIECE), -1);
    assert_eq!(mn_d3d_arena_add(10, 1, 0, PIECE + 1), -1);
    assert_eq!(mn_d3d_arena_add(10, 999, 0, PIECE), -1);

    let rel1 = register_blob(1, (4 * PIECE) as usize);
    assert_eq!(mn_d3d_arena_add(10, 1, 0, 4 * PIECE), 0);
    assert_eq!(mn_d3d_arena_free(10), 4 * PIECE);
    assert_eq!(mn_d3d_arena_fits(10, 4 * PIECE), 1);
    assert_eq!(mn_d3d_arena_fits(10, 5 * PIECE), 0);

    // Carve 3 pieces during a creation call, dirty and free middle/sides to test coalescing.
    mn_d3d_memory_begin(10, 1);
    // SAFETY: Calling our own `hook_alloc` inside a test.
    let p0 = unsafe { hook_alloc(100, ptr::null_mut()) };
    // SAFETY: Calling our own `hook_alloc` inside a test.
    let p1 = unsafe { hook_alloc(PIECE + 1, ptr::null_mut()) };
    // SAFETY: Calling our own `hook_alloc` inside a test.
    let p2 = unsafe { hook_alloc(PIECE, ptr::null_mut()) };
    assert!(!p0.is_null() && !p1.is_null() && !p2.is_null());
    assert_eq!(mn_d3d_memory_largest(), 2 * PIECE);
    assert_eq!(mn_d3d_memory_end(), 0);
    assert_eq!(mn_d3d_arena_free(10), 0);

    // Verify zeroed on allocation from dirty mock blob.
    // SAFETY: `p0` is `PIECE` bytes inside arena 1.
    assert_eq!(unsafe { *p0.cast::<u8>() }, 0);
    // SAFETY: Dirty `p0` before freeing to confirm zeroing on reuse.
    unsafe { ptr::write_bytes(p0.cast::<u8>(), 0x5Au8, PIECE as usize) };

    // Free p2 (rightmost), p0 (leftmost), then p1 (middle) -> coalesces back to one 4*PIECE span.
    // SAFETY: All three pointers were allocated by `hook_alloc`.
    unsafe {
        hook_free(p2, ptr::null_mut());
        hook_free(p0, ptr::null_mut());
        hook_free(p1, ptr::null_mut());
    }
    assert_eq!(mn_d3d_arena_free(10), 4 * PIECE);
    assert_eq!(mn_d3d_arena_fits(10, 4 * PIECE), 1);
    {
        let state = lock_state();
        let a = state.arenas.iter().find(|a| a.ctx_id == 10).unwrap();
        assert_eq!(a.free.len(), 1);
        assert_eq!((a.free[0].off, a.free[0].len), (0, 4 * PIECE));
    }

    // Reallocate 4*PIECE: must succeed and zero the previously dirtied first piece.
    mn_d3d_memory_begin(10, 1);
    // SAFETY: Valid allocation in test.
    let whole = unsafe { hook_alloc(4 * PIECE, ptr::null_mut()) };
    assert!(!whole.is_null());
    // SAFETY: `whole` spans `4 * PIECE` bytes.
    assert_eq!(unsafe { *whole.cast::<u8>() }, 0);
    assert_eq!(mn_d3d_memory_end(), 0);

    // Context ends while `whole` is still out -> deferred reap.
    mn_d3d_arenas_end(10);
    assert!(!rel1.load(Ordering::SeqCst));
    assert_eq!(mn_d3d_arena_free(10), 0);
    let mut b = 0u64;
    let mut off = 0u64;
    // Dead arena must not appear in snapshot.
    // SAFETY: Valid pointers.
    assert_eq!(
        unsafe { mn_d3d_arena_of(whole, &raw mut b, &raw mut off) },
        -1
    );

    // Freeing last piece triggers reap and releases blob hold.
    // SAFETY: `whole` was allocated by `hook_alloc`.
    unsafe { hook_free(whole, ptr::null_mut()) };
    assert!(rel1.load(Ordering::SeqCst));
    clear_blobs();
}

#[test]
fn arena_of_snapshot_seqlock_and_want_fallback() {
    let _g = crate::test_lock();
    clear_blobs();

    let _rel2 = register_blob(2, (4 * PIECE) as usize);
    let _rel3 = register_blob(3, (4 * PIECE) as usize);
    assert_eq!(mn_d3d_arena_add(11, 2, PIECE, 2 * PIECE), 0);
    assert_eq!(mn_d3d_arena_add(11, 3, 0, 2 * PIECE), 0);

    mn_d3d_memory_begin(11, 1);
    // SAFETY: Allocates from arena 3 (newest first).
    let a = unsafe { hook_alloc(PIECE, ptr::null_mut()) };
    // Oversized allocation falls back to `owns` mmap and records `need`.
    // SAFETY: Valid `hook_alloc`.
    let own_p = unsafe { hook_alloc(3 * PIECE, ptr::null_mut()) };
    mn_d3d_memory_want(5000);
    assert_eq!(mn_d3d_memory_largest(), 3 * PIECE);
    assert_eq!(mn_d3d_memory_end(), 4 * PIECE);

    let mut b = 0u64;
    let mut off = 0u64;
    // SAFETY: Valid `a` + 123 inside arena 3.
    assert_eq!(
        unsafe { mn_d3d_arena_of(a.cast::<u8>().add(123).cast(), &raw mut b, &raw mut off) },
        0
    );
    assert_eq!((b, off), (3, 123));

    // `own_p` is not in any arena.
    // SAFETY: Valid pointers.
    assert_eq!(
        unsafe { mn_d3d_arena_of(own_p, &raw mut b, &raw mut off) },
        -1
    );

    // Concurrent seqlock reads while adding/removing another context's arenas.
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    struct SendPtr(*const c_void);
    // SAFETY: Points into live arena 3 until after `reader.join()`.
    unsafe impl Send for SendPtr {}
    // SAFETY: `a` spans at least `PIECE` bytes.
    let target = SendPtr(unsafe { a.cast::<u8>().add(77).cast() });
    let reader = std::thread::spawn(move || {
        let mut rb = 0u64;
        let mut roff = 0u64;
        let target = target;
        while !stop_c.load(Ordering::Relaxed) {
            // SAFETY: `target.0` points into live arena 3 until after `reader.join()`.
            let rc = unsafe { mn_d3d_arena_of(target.0, &raw mut rb, &raw mut roff) };
            assert_eq!(rc, 0);
            assert_eq!((rb, roff), (3, 77));
        }
    });

    for k in 0..8u64 {
        let _r = register_blob(100 + k, (2 * PIECE) as usize);
        assert_eq!(mn_d3d_arena_add(12, 100 + k, 0, PIECE), 0);
    }
    mn_d3d_arenas_end(12);
    stop.store(true, Ordering::Release);
    reader.join().unwrap();

    // SAFETY: `a` and `own_p` were allocated by `hook_alloc`.
    unsafe {
        hook_free(a, ptr::null_mut());
        hook_free(own_p, ptr::null_mut());
    }
    mn_d3d_arenas_end(11);
    clear_blobs();
}
