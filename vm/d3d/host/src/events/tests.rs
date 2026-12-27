use super::*;
use core::sync::atomic::AtomicUsize;

struct MockNotifyq {
    refs: AtomicI32,
    last_type: AtomicU32,
    last_event: AtomicU64,
    posts: AtomicUsize,
}

static G_NOTIFYQ: AtomicPtr<MockNotifyq> = AtomicPtr::new(ptr::null_mut());
static G_POSTS: AtomicUsize = AtomicUsize::new(0);
static G_COMPLETED_VAL: AtomicU64 = AtomicU64::new(77);
static mut G_MIRROR: [u64; 1024] = [0; 1024];

pub(super) fn mock_notifyq_new(_c: *mut MnWmCtx, _blob_id: u64) -> *mut MnNotifyq {
    let q = Box::into_raw(Box::new(MockNotifyq {
        refs: AtomicI32::new(1),
        last_type: AtomicU32::new(0),
        last_event: AtomicU64::new(0),
        posts: AtomicUsize::new(0),
    }));
    G_NOTIFYQ.store(q, Ordering::SeqCst);
    q.cast::<MnNotifyq>()
}

pub(super) fn mock_notifyq_post(q: *mut MnNotifyq, msg_type: u32, value: u64) {
    if q.is_null() {
        return;
    }
    // SAFETY: `q` is a live `MockNotifyq` owned by test `Events`.
    let mq = unsafe { &*q.cast::<MockNotifyq>() };
    mq.last_type.store(msg_type, Ordering::SeqCst);
    mq.last_event.store(value, Ordering::SeqCst);
    mq.posts.fetch_add(1, Ordering::SeqCst);
    G_POSTS.fetch_add(1, Ordering::SeqCst);
}

pub(super) fn mock_notifyq_put(q: *mut MnNotifyq) {
    if q.is_null() {
        return;
    }
    let mq = q.cast::<MockNotifyq>();
    // SAFETY: `mq` is valid while refcount > 0.
    if unsafe { (*mq).refs.fetch_sub(1, Ordering::SeqCst) } == 1 {
        let _ = G_NOTIFYQ.compare_exchange(mq, ptr::null_mut(), Ordering::SeqCst, Ordering::SeqCst);
        // SAFETY: Last ref dropped.
        unsafe { drop(Box::from_raw(mq)) };
    }
}

pub(super) fn mock_blob_hold(
    _ctx_id: u32,
    _blob_id: u64,
    _offset: u64,
    _len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: `hold` is a valid out pointer and `G_MIRROR` is guarded by `crate::test_lock()`.
    unsafe {
        *hold = G_NOTIFYQ.load(Ordering::SeqCst).cast::<c_void>();
        (&raw mut G_MIRROR).cast::<c_void>()
    }
}

pub(super) fn mock_blob_release(_hold: *mut c_void) {}

pub(super) fn mock_fence_completed(_obj: *mut c_void) -> u64 {
    G_COMPLETED_VAL.load(Ordering::SeqCst)
}

fn mn_win32_set_event(h: *mut c_void) -> c_int {
    if h.is_null() || h.addr() == usize::MAX || h.addr() == usize::MAX - 1 {
        return 0;
    }
    // SAFETY: Caller passes a valid `MnWin32Handle` relay handle.
    let o = unsafe { &*h.cast::<MnWin32Handle>() };
    if o.kind == MN_WIN32_RELAY {
        if let Some(relay_fn) = o.relay {
            // SAFETY: `relay_fn` is `fire` with `o.relay_ctx`.
            unsafe { relay_fn(o.relay_ctx) };
            return 1;
        }
    }
    0
}

fn make_ctx(ctx_id: u32) -> MnWmCtx {
    MnWmCtx {
        ctx_id,
        ht: ptr::null_mut(),
        failures: AtomicU64::new(0),
        presented: AtomicU64::new(0),
        notify: AtomicPtr::new(ptr::null_mut()),
        d3d_removed: AtomicU32::new(0),
        refused_said: AtomicU32::new(0),
        nil_present_logs: AtomicU32::new(0),
    }
}

fn reset_mirror() {
    // SAFETY: Guarded by `crate::test_lock()`.
    unsafe {
        G_MIRROR = [0; 1024];
    }
}

fn mirror_at(slot: usize) -> u64 {
    // SAFETY: Guarded by `crate::test_lock()` and `slot < 1024`.
    unsafe {
        (&raw const G_MIRROR)
            .cast::<AtomicU64>()
            .add(slot)
            .as_ref()
            .unwrap()
            .load(Ordering::SeqCst)
    }
}

#[test]
fn fence_buckets_relays_disarm_and_drawable() {
    let _g = crate::test_lock();
    reset_mirror();
    G_POSTS.store(0, Ordering::SeqCst);
    G_COMPLETED_VAL.store(77, Ordering::SeqCst);
    let mut ctx = make_ctx(1);

    // SAFETY: `ctx` is valid and `G_MIRROR` has 1024 u64 slots.
    assert_eq!(
        unsafe { mn_d3d_events_attach(&raw mut ctx, 1, 2, (1024 * 8) as u64) },
        0
    );
    assert_eq!(mn_d3d_events_live(), 1);

    // 1. 256-bucket fence hash chains: 400 fences across buckets, raise/set/gone in mixed order.
    let mut objs = [ptr::null_mut::<c_void>(); 400];
    let mut slots = [0u64; 400];
    for i in 0..400usize {
        objs[i] = ptr::without_provenance_mut(0x10_0000 + i * 16);
        // SAFETY: `objs[i]` is a unique opaque fence key.
        slots[i] = unsafe { mn_d3d_fence_new(1, objs[i], i as u64) };
        assert_ne!(slots[i], u64::MAX);
        assert_eq!(mirror_at(slots[i] as usize), i as u64);
    }
    for i in (0..400).step_by(2) {
        // SAFETY: `objs[i]` is registered.
        unsafe { mn_d3d_fence_raise(objs[i], (i + 100) as u64) };
    }
    for i in (1..400).step_by(2) {
        // SAFETY: `objs[i]` is registered.
        unsafe { mn_d3d_fence_set(objs[i], (i + 50) as u64) };
    }
    for (i, &slot) in slots.iter().enumerate() {
        let want = if i % 2 == 0 { i + 100 } else { i + 50 } as u64;
        assert_eq!(mirror_at(slot as usize), want);
    }

    // Remove a third in reverse order; test empty-bucket fast-skip and gone lookup.
    for i in (0..400).rev().step_by(3) {
        // SAFETY: `objs[i]` is registered.
        unsafe { mn_d3d_fence_gone(objs[i]) };
    }
    // SAFETY: Opaque key for empty-bucket fast-skip.
    unsafe { mn_d3d_fence_gone(ptr::without_provenance_mut(0xdead_beef0)) };
    // SAFETY: `objs[399]` was removed above.
    assert!(unsafe { mn_d3d_fence_relay(objs[399], 1) }.is_null());
    // SAFETY: `objs[0]` was removed above (`399 - 3*133 = 0`), so raise is a no-op.
    unsafe { mn_d3d_fence_raise(objs[0], 99999) };
    assert_eq!(mirror_at(slots[0] as usize), 100);

    // Fence relay & fast-skip end() after fire().
    // SAFETY: `objs[1]` is still registered.
    let r_f = unsafe { mn_d3d_fence_relay(objs[1], 999) };
    assert!(!r_f.is_null());
    assert_eq!(mn_win32_set_event(r_f), 1);
    assert_eq!(mirror_at(slots[1] as usize), 999);
    // SAFETY: `r_f` was returned by `mn_d3d_fence_relay`.
    unsafe { mn_d3d_relay_done(r_f) };

    // Multi-fence 'any' relay across buckets.
    let m_objs = [objs[1], objs[4], objs[7]];
    let m_vals = [1000u64, 1000, 1000];
    // SAFETY: Slices have 3 elements.
    let r_any =
        unsafe { mn_d3d_event_relay_multi(1, m_objs.as_ptr(), m_vals.as_ptr(), 3, 1, 0x99) };
    assert!(!r_any.is_null());
    G_COMPLETED_VAL.store(1234, Ordering::SeqCst);
    assert_eq!(mn_win32_set_event(r_any), 1);
    let nq = unsafe { &*G_NOTIFYQ.load(Ordering::SeqCst) };
    assert_eq!(nq.posts.load(Ordering::SeqCst), 1);
    assert_eq!(nq.last_event.load(Ordering::SeqCst), 0x99);
    assert_eq!(mirror_at(slots[1] as usize), 1234);
    assert_eq!(mirror_at(slots[4] as usize), 1234);
    assert_eq!(mirror_at(slots[7] as usize), 1234);
    // SAFETY: `r_any` was returned by `mn_d3d_event_relay_multi`.
    unsafe { mn_d3d_relay_done(r_any) };

    // 2. Doubly-linked relays O(1) disarm: middle (r2), head (r4), tail (r0), leaving r1 & r3 armed.
    let mut relays = [ptr::null_mut::<c_void>(); 5];
    for (i, relay) in relays.iter_mut().enumerate() {
        *relay = mn_d3d_event_relay(1, (0x10 + i) as u64);
        assert!(!relay.is_null());
    }
    nq.posts.store(0, Ordering::SeqCst);
    G_POSTS.store(0, Ordering::SeqCst);
    assert_eq!(mn_win32_set_event(relays[2]), 1);
    assert_eq!(nq.posts.load(Ordering::SeqCst), 1);
    assert_eq!(nq.last_event.load(Ordering::SeqCst), 0x12);
    assert_eq!(mn_win32_set_event(relays[4]), 1);
    assert_eq!(nq.posts.load(Ordering::SeqCst), 2);
    assert_eq!(nq.last_event.load(Ordering::SeqCst), 0x14);
    assert_eq!(mn_win32_set_event(relays[0]), 1);
    assert_eq!(nq.posts.load(Ordering::SeqCst), 3);
    assert_eq!(nq.last_event.load(Ordering::SeqCst), 0x10);
    // SAFETY: `relays[2/4/0]` are valid relay handles.
    unsafe {
        mn_d3d_relay_done(relays[2]);
        mn_d3d_relay_done(relays[4]);
        mn_d3d_relay_done(relays[0]);
    }
    assert_eq!(nq.posts.load(Ordering::SeqCst), 3);

    // Drawable counters & shown_event (MN_NOTIFY_SET).
    assert_eq!(mn_d3d_shown_event(1, 0x777), 0);
    mn_d3d_drawable(1, 0);
    mn_d3d_drawable(1, 1);
    assert_eq!(mirror_at(0), 1);
    assert_eq!(mirror_at(1), 1);
    assert_eq!(nq.last_type.load(Ordering::SeqCst), MN_NOTIFY_SET);
    assert_eq!(nq.last_event.load(Ordering::SeqCst), 0x777);
    assert_eq!(G_POSTS.load(Ordering::SeqCst), 4);

    // 3. End context while r1 and r3 are still armed, then fast-skip end() on r1 & r3.
    mn_d3d_events_end(1);
    assert_eq!(mn_d3d_events_live(), 0);
    assert_eq!(G_POSTS.load(Ordering::SeqCst), 4);
    // SAFETY: `relays[1]` and `relays[3]` are valid handles whose `r->e` was cleared.
    unsafe {
        mn_d3d_relay_done(relays[1]);
        mn_d3d_relay_done(relays[3]);
    }
    assert_eq!(G_POSTS.load(Ordering::SeqCst), 4);
}

#[test]
fn concurrent_events_end_vs_unref_and_set_event() {
    let _g = crate::test_lock();
    let mut ctx = make_ctx(1);

    struct SendHandles(Vec<*mut c_void>);
    // SAFETY: Each worker receives disjoint relay handle slices to `unref` / `set_event`.
    unsafe impl Send for SendHandles {}

    for _iter in 0..50 {
        reset_mirror();
        // SAFETY: `ctx` and `G_MIRROR` are valid.
        assert_eq!(
            unsafe { mn_d3d_events_attach(&raw mut ctx, 1, 2, (1024 * 8) as u64) },
            0
        );
        let f = ptr::without_provenance_mut::<c_void>(0x20_0000);
        // SAFETY: `f` is a valid opaque fence key.
        unsafe { mn_d3d_fence_new(1, f, 0) };
        let mut h1 = Vec::with_capacity(32);
        let mut h2 = Vec::with_capacity(32);
        for i in 0..64u64 {
            // SAFETY: `f` is registered.
            let h = unsafe { mn_d3d_event_relay_fence(1, f, i + 1, i + 1) };
            assert!(!h.is_null());
            if i < 32 {
                h1.push(h);
            } else {
                h2.push(h);
            }
        }
        let sh1 = SendHandles(h1);
        let sh2 = SendHandles(h2);
        let t1 = std::thread::spawn(move || {
            let sh1 = sh1;
            for h in sh1.0 {
                mn_win32_set_event(h);
                mn_win32_unref(h);
            }
        });
        let t2 = std::thread::spawn(move || {
            let sh2 = sh2;
            for h in sh2.0 {
                mn_win32_unref(h);
            }
        });
        mn_d3d_events_end(1);
        t1.join().unwrap();
        t2.join().unwrap();
        assert_eq!(mn_d3d_events_live(), 0);
    }
}

#[test]
fn drawable_after_events_end_and_attach_replacement() {
    let _g = crate::test_lock();
    reset_mirror();
    G_POSTS.store(0, Ordering::SeqCst);

    // Overflow path (`ctx_id >= EVENTS_MAP_FAST`).
    let mut ctx = make_ctx(70);
    // SAFETY: `ctx` and `G_MIRROR` are valid.
    assert_eq!(
        unsafe { mn_d3d_events_attach(&raw mut ctx, 1, 2, (1024 * 8) as u64) },
        0
    );
    assert_eq!(mn_d3d_events_live(), 1);
    mn_d3d_drawable(70, 0);
    assert_eq!(mirror_at(0), 1);

    // Hazard 3: re-attach replaces the entry and drops the old map reference — `live` stays
    // 1 (the old `Events` is freed), and new counts route to the replacement.
    let mut ctx2 = make_ctx(70);
    // SAFETY: `ctx2` and `G_MIRROR` are valid.
    assert_eq!(
        unsafe { mn_d3d_events_attach(&raw mut ctx2, 1, 3, (1024 * 8) as u64) },
        0
    );
    assert_eq!(mn_d3d_events_live(), 1);
    reset_mirror();
    mn_d3d_drawable(70, 1);
    assert_eq!(mirror_at(1), 1);
    assert_eq!(mirror_at(0), 0);

    // Hazard 1: after `events_end`, drawable/shown_event find no entry and no-op safely.
    mn_d3d_events_end(70);
    assert_eq!(mn_d3d_events_live(), 0);
    let posts_before = G_POSTS.load(Ordering::SeqCst);
    mn_d3d_drawable(70, 0);
    mn_d3d_drawable(70, 1);
    assert_eq!(G_POSTS.load(Ordering::SeqCst), posts_before);
    assert_eq!(mn_d3d_shown_event(70, 0x555), -1);

    // Fast path (`ctx_id < EVENTS_MAP_FAST`) replacement behaves identically.
    let mut fctx = make_ctx(5);
    // SAFETY: `fctx` and `G_MIRROR` are valid.
    assert_eq!(
        unsafe { mn_d3d_events_attach(&raw mut fctx, 1, 4, (1024 * 8) as u64) },
        0
    );
    let mut fctx2 = make_ctx(5);
    // SAFETY: `fctx2` and `G_MIRROR` are valid.
    assert_eq!(
        unsafe { mn_d3d_events_attach(&raw mut fctx2, 1, 5, (1024 * 8) as u64) },
        0
    );
    assert_eq!(mn_d3d_events_live(), 1);
    mn_d3d_drawable(5, 0);
    assert_eq!(mirror_at(0), 1);
    mn_d3d_events_end(5);
    assert_eq!(mn_d3d_events_live(), 0);
}

#[test]
fn concurrent_drawable_fence_ops_vs_events_end_and_attach() {
    let _g = crate::test_lock();

    for iter in 0..20u64 {
        reset_mirror();
        let mut ctx = make_ctx(1);
        // SAFETY: `ctx` and `G_MIRROR` are valid.
        assert_eq!(
            unsafe { mn_d3d_events_attach(&raw mut ctx, 1, 2, (1024 * 8) as u64) },
            0
        );
        let mut objs = [ptr::null_mut::<c_void>(); 8];
        for (i, o) in objs.iter_mut().enumerate() {
            *o = ptr::without_provenance_mut(0x30_0000 + iter as usize * 256 + i * 16);
            // SAFETY: `*o` is a unique opaque fence key.
            assert_ne!(unsafe { mn_d3d_fence_new(1, *o, i as u64) }, u64::MAX);
        }
        mn_d3d_shown_event(1, 0x777);

        // Plain addresses (Send + Sync) — the scoped workers reconstruct pointers from them.
        let key0 = objs[0].addr();
        let key1 = objs[1].addr();
        let stop = std::sync::atomic::AtomicBool::new(false);
        // W1/W2/W3 race the teardown; scoped threads borrow `stop`/`objs` directly and the
        // scope guarantees joins before the `live()` assertion below.
        std::thread::scope(|scope| {
            // W1: drawable counters + shown-event arming races.
            scope.spawn(|| {
                let mut i = 0u64;
                while !stop.load(Ordering::Acquire) {
                    mn_d3d_drawable(1, (i % 2) as c_int);
                    i += 1;
                }
            });
            // W2: fence raise/set races the teardown sweep.
            scope.spawn(|| {
                let mut i = 0u64;
                while !stop.load(Ordering::Acquire) {
                    // SAFETY: `key0` is the address of a registered (or already-swept) fence key.
                    let k = key0 as *mut c_void;
                    unsafe {
                        if i % 2 == 0 {
                            mn_d3d_fence_raise(k, i);
                        } else {
                            mn_d3d_fence_set(k, i);
                        }
                    }
                    i += 1;
                }
            });
            // W3: relay create → fire → done + fence_gone races `events_end` (hazards 2 & 4).
            scope.spawn(|| {
                let mut i = 0u64;
                while !stop.load(Ordering::Acquire) {
                    // SAFETY: `key1` is the address of a registered fence key until W3 removes it.
                    let k = key1 as *mut c_void;
                    unsafe {
                        let h = mn_d3d_fence_relay(k, i + 1);
                        if !h.is_null() {
                            mn_win32_set_event(h);
                            mn_win32_unref(h);
                        }
                        if i % 8 == 7 {
                            mn_d3d_fence_gone(k);
                        }
                    }
                    i += 1;
                }
            });

            std::thread::sleep(std::time::Duration::from_millis(3));
            // Teardown races all three workers; every reference must still balance out.
            mn_d3d_events_end(1);
            stop.store(true, Ordering::Release);
            // The scope joins all workers on exit.
        });
        assert_eq!(mn_d3d_events_live(), 0);

        // Re-attach after the race: fresh state, ops work, second teardown is clean.
        // SAFETY: `ctx` and `G_MIRROR` are valid.
        assert_eq!(
            unsafe { mn_d3d_events_attach(&raw mut ctx, 1, 2, (1024 * 8) as u64) },
            0
        );
        mn_d3d_drawable(1, 0);
        let h = mn_d3d_event_relay(1, 0x99);
        assert!(!h.is_null());
        mn_win32_unref(h);
        mn_d3d_events_end(1);
        assert_eq!(mn_d3d_events_live(), 0);
    }
}
