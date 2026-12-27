//! Pure-Rust port of `vm/metal/host/executor.c` (spec §5.6 + Round 1 & 2 optimizations).
//!
//! Manages blob lifetimes (64 sharded rwlocked open-addressed tables), per-ring consumer
//! threads (`QOS_CLASS_USER_INTERACTIVE`), drained rings (`MN_TRAP_BLOB_ID`), split queue vs
//! non-queue `MN_REC_SUBMIT` serialization, optional background pre-drainer, and notify waiters.

use crate::ring::{
    MnCtrl, MnMark, MnRec, MnRing, MnRingView, MN_ATTACHED, MN_CTRL_NOTIFY_WAIT, MN_CTRL_PEEK,
    MN_CTRL_RING_ATTACH, MN_CTRL_RING_DETACH, MN_CTRL_WAIT, MN_CTRL_WAKE, MN_ENOSYS, MN_MAX_RINGS,
    MN_OP_BLOB_RELEASE, MN_OP_NOP, MN_PROBE_MAGIC, MN_REC_SUBMIT, MN_REC_SYNC, MN_REPLY_BYTES,
    MN_RING_BLOB_BYTES,
};
use core::cell::{Cell, RefCell, UnsafeCell};
use core::ffi::{c_char, c_int, c_uint, c_void, CStr};
use core::mem::{size_of, transmute};
use core::ptr;
use core::sync::atomic::{
    fence, AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError,
};
use std::thread::JoinHandle;
use std::time::Duration;

pub const MN_EXECUTOR_SPIN_DEFAULT_NS: u64 = 200_000;
const MAX_WAITERS: usize = 64;
const MAX_NWAITERS: usize = 256;
const BLOB_SHARDS: usize = 64;
const QOS_CLASS_USER_INTERACTIVE: c_uint = 0x21;

pub type MnOpFn = unsafe extern "C" fn(
    ctx_id: u32,
    ring_state: *mut c_void,
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> i32;

pub type DxmtSetOpsFn = unsafe extern "C" fn(*const MnDxmtOps);
pub type DxmtFenceDoneFn = unsafe extern "C" fn(u32, u32, u64);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MnExecutorHooks {
    pub progress: Option<unsafe extern "C" fn(ctx_id: u32, ring_state: *mut c_void)>,
    pub context_end: Option<unsafe extern "C" fn(ctx_id: u32)>,
    pub ring_end: Option<unsafe extern "C" fn(ctx_id: u32, ring_state: *mut c_void)>,
    pub pool_push: Option<unsafe extern "C" fn() -> *mut c_void>,
    pub pool_pop: Option<unsafe extern "C" fn(pool: *mut c_void)>,
    pub is_queue_op: Option<unsafe extern "C" fn(op: u32) -> c_int>,
    pub needs_drain_others: Option<unsafe extern "C" fn(op: u32) -> c_int>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MnDxmtOps {
    pub ctx: *mut c_void,
    pub context_create: Option<unsafe extern "C" fn(ctx: *mut c_void, ctx_id: u32)>,
    pub context_destroy: Option<unsafe extern "C" fn(ctx: *mut c_void, ctx_id: u32)>,
    pub blob_created: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            ctx_id: u32,
            blob_id: u64,
            host_ptr: *mut c_void,
            size: u64,
        ),
    >,
    pub blob_destroyed: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            ctx_id: u32,
            blob_id: u64,
            host_ptr: *mut c_void,
            size: u64,
        ),
    >,
    pub submit:
        Option<unsafe extern "C" fn(ctx: *mut c_void, ctx_id: u32, cmd: *const c_void, len: u32)>,
    pub fence:
        Option<unsafe extern "C" fn(ctx: *mut c_void, ctx_id: u32, ring_idx: u32, fence_id: u64)>,
}

// SAFETY: `MnDxmtOps` holds static function pointers and a host context pointer managed by libkrun/tests.
unsafe impl Sync for MnDxmtOps {}
// SAFETY: `MnDxmtOps` is thread-safe to share across threads.
unsafe impl Send for MnDxmtOps {}

#[cfg(all(feature = "executor", not(test)))]
extern "C" {
    fn mn_dxmt_set_ops(ops: *const MnDxmtOps);
    fn mn_dxmt_fence_done(ctx_id: u32, ring_idx: u32, fence_id: u64);
}

extern "C" {
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
    fn pthread_set_qos_class_self_np(qos_class: c_uint, relative_priority: c_int) -> c_int;
}

#[inline]
fn now_ns() -> u64 {
    // SAFETY: `CLOCK_UPTIME_RAW` is a valid clock id on macOS.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) }
}

#[inline]
fn current_tid() -> usize {
    // SAFETY: `pthread_self()` is always safe to call and non-zero on live threads.
    unsafe { libc::pthread_self() as usize }
}

#[cfg(target_arch = "aarch64")]
fn wfxt_config() -> &'static (bool, u64) {
    static CFG: OnceLock<(bool, u64)> = OnceLock::new();
    CFG.get_or_init(|| {
        extern "C" {
            fn sysctlbyname(
                name: *const c_char,
                oldp: *mut c_void,
                oldlenp: *mut usize,
                newp: *const c_void,
                newlen: usize,
            ) -> c_int;
        }
        let mut val: i32 = 0;
        let mut len = size_of::<i32>();
        // SAFETY: `val` and `len` are valid stack outputs for a read-only sysctl query.
        let has_wfxt = unsafe {
            sysctlbyname(
                c"hw.optional.arm.FEAT_WFxT".as_ptr(),
                (&raw mut val).cast(),
                &raw mut len,
                ptr::null(),
                0,
            ) == 0
                && val != 0
        };
        let freq: u64 = if has_wfxt {
            let f: u64;
            // SAFETY: Reading `cntfrq_el0` is unprivileged and side-effect-free on ARM64.
            unsafe {
                core::arch::asm!("mrs {0}, cntfrq_el0", out(reg) f, options(nomem, nostack, preserves_flags));
            }
            f
        } else {
            0
        };
        (has_wfxt && freq != 0, freq)
    })
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn spin_wait_ring_head(hdr: &MnRing, seen_head: u64, remaining_ns: u64) {
    let &(has_wfxt, freq) = wfxt_config();
    if has_wfxt && remaining_ns > 0 {
        let quantum_ns = remaining_ns.min(10_000);
        let delta = ((quantum_ns as u128 * freq as u128) / 1_000_000_000u128).max(1) as u64;
        let now_ticks: u64;
        // SAFETY: Reading `cntvct_el0` is unprivileged and side-effect-free on ARM64.
        unsafe {
            core::arch::asm!("mrs {0}, cntvct_el0", out(reg) now_ticks, options(nomem, nostack, preserves_flags));
        }
        let deadline = now_ticks.wrapping_add(delta);
        // SAFETY: `hdr.head` is a live 128-byte-aligned `AtomicU64`; `FEAT_WFxT` was verified via
        // `sysctlbyname`; `ldxr` arms the cache-line monitor and `wfet` sleeps until a store or
        // `deadline` ticks without modifying memory or stack state.
        unsafe {
            core::arch::asm!(
                ".arch_extension wfxt",
                "ldxr {cur}, [{ptr}]",
                "cmp {cur}, {exp}",
                "b.ne 2f",
                "wfet {dl}",
                "2:",
                ptr = in(reg) hdr.head.as_ptr(),
                exp = in(reg) seen_head,
                dl = in(reg) deadline,
                cur = out(reg) _,
                options(nostack),
            );
        }
    } else {
        // SAFETY: `isb` is a short architectural pipeline pause with no memory/stack side effects.
        unsafe {
            core::arch::asm!("isb", options(nostack, preserves_flags));
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn spin_wait_ring_head(_hdr: &MnRing, _seen_head: u64, _remaining_ns: u64) {
    std::hint::spin_loop();
}

fn error(what: &str, a: u64, b: u64) {
    eprintln!("mn-executor: error: {what} ({a}, {b})");
}

#[inline]
fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn read_rwlock<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn write_rwlock<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn wait_cv<'a, T>(cv: &Condvar, g: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    cv.wait(g).unwrap_or_else(|e| e.into_inner())
}

// ---- Sharded Blob Table ----

struct Blob {
    ctx_id: u32,
    blob_id: u64,
    ptr: *mut u8,
    size: u64,
    refs: AtomicI32,
}

const BLOB_TOMB: *mut Blob = ptr::dangling_mut::<Blob>();

struct BlobTable {
    slots: Vec<*mut Blob>,
    n: usize,
    tombs: usize,
}

// SAFETY: `BlobTable` is only accessed while holding its shard `RwLock`, and `Blob` pointers
// remain valid until removed and released down to refcount 0.
unsafe impl Send for BlobTable {}
// SAFETY: Synchronized by `RwLock<BlobTable>`.
unsafe impl Sync for BlobTable {}

impl BlobTable {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            n: 0,
            tombs: 0,
        }
    }

    fn grow(&mut self, cap: usize) {
        let mut grown = vec![ptr::null_mut::<Blob>(); cap];
        let mask = cap - 1;
        for &b in &self.slots {
            if b.is_null() || ptr::eq(b, BLOB_TOMB) {
                continue;
            }
            // SAFETY: Non-null, non-tombstone slots hold live `Box<Blob>` pointers.
            let bref = unsafe { &*b };
            let mut j = blob_hash(bref.ctx_id, bref.blob_id) & mask;
            while !grown[j].is_null() {
                j = (j + 1) & mask;
            }
            grown[j] = b;
        }
        self.slots = grown;
        self.tombs = 0;
    }

    fn find(&self, ctx_id: u32, blob_id: u64) -> Option<*mut Blob> {
        let cap = self.slots.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let mut i = blob_hash(ctx_id, blob_id) & mask;
        loop {
            let b = self.slots[i];
            if b.is_null() {
                return None;
            }
            if !ptr::eq(b, BLOB_TOMB) {
                // SAFETY: Non-null, non-tombstone slots hold live `Blob` pointers.
                let bref = unsafe { &*b };
                if bref.ctx_id == ctx_id && bref.blob_id == blob_id {
                    return Some(b);
                }
            }
            i = (i + 1) & mask;
        }
    }

    fn insert(&mut self, b: *mut Blob) -> bool {
        if (self.n + self.tombs + 1) * 4 >= self.slots.len() * 3 {
            let cap = if self.slots.is_empty() {
                64
            } else {
                self.slots.len() * 2
            };
            self.grow(cap);
        }
        // SAFETY: `b` points to a newly allocated `Blob`.
        let (ctx_id, blob_id) = unsafe { ((*b).ctx_id, (*b).blob_id) };
        let mask = self.slots.len() - 1;
        let mut first_tomb = None;
        let mut i = blob_hash(ctx_id, blob_id) & mask;
        loop {
            let slot = self.slots[i];
            if ptr::eq(slot, BLOB_TOMB) {
                if first_tomb.is_none() {
                    first_tomb = Some(i);
                }
                i = (i + 1) & mask;
                continue;
            }
            if slot.is_null() {
                let at = first_tomb.unwrap_or(i);
                if ptr::eq(self.slots[at], BLOB_TOMB) {
                    self.tombs -= 1;
                }
                self.slots[at] = b;
                self.n += 1;
                return true;
            }
            // SAFETY: Non-null, non-tombstone slots hold live `Blob` pointers.
            let sref = unsafe { &*slot };
            if sref.ctx_id == ctx_id && sref.blob_id == blob_id {
                return false;
            }
            i = (i + 1) & mask;
        }
    }

    fn remove(&mut self, ctx_id: u32, blob_id: u64) -> Option<*mut Blob> {
        let cap = self.slots.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let mut i = blob_hash(ctx_id, blob_id) & mask;
        loop {
            let b = self.slots[i];
            if b.is_null() {
                return None;
            }
            if !ptr::eq(b, BLOB_TOMB) {
                // SAFETY: Non-null, non-tombstone slots hold live `Blob` pointers.
                let bref = unsafe { &*b };
                if bref.ctx_id == ctx_id && bref.blob_id == blob_id {
                    self.slots[i] = BLOB_TOMB;
                    self.n -= 1;
                    self.tombs += 1;
                    if self.tombs > 16 && self.tombs * 2 > self.n {
                        self.grow(cap);
                    }
                    return Some(b);
                }
            }
            i = (i + 1) & mask;
        }
    }
}

#[repr(align(128))]
struct BlobShard {
    lock: RwLock<BlobTable>,
}

impl BlobShard {
    const fn new() -> Self {
        Self {
            lock: RwLock::new(BlobTable::new()),
        }
    }
}

#[inline]
fn blob_hash(ctx_id: u32, blob_id: u64) -> usize {
    let mut x = blob_id ^ ((ctx_id as u64) << 32);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    x as usize
}

#[inline]
fn find_blob_ptr(
    table: &BlobTable,
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
) -> Option<(*mut Blob, *mut u8)> {
    let b = table.find(ctx_id, blob_id)?;
    // SAFETY: `b` is a live `Blob` in `table` protected by the shard read lock.
    let bref = unsafe { &*b };
    if offset > bref.size || len > bref.size - offset {
        return None;
    }
    // SAFETY: `offset <= bref.size` guarantees `bref.ptr.add(offset as usize)` is within the blob.
    let ptr = unsafe { bref.ptr.add(offset as usize) };
    Some((b, ptr))
}

// ---- Ring & Drained Ring Structures ----

#[derive(Clone, Copy)]
struct Waiter {
    seq: u64,
    fence_id: u64,
    ring_idx: u32,
}

struct WakeState {
    wake_pending: bool,
    waiters: Vec<Waiter>,
}

struct DrainFields {
    view: MnRingView,
    tail: u64,
    broken_said: bool,
    since_progress: u32,
}

struct Ring {
    ctx_id: u32,
    drained: bool,
    stopped: AtomicBool,
    drain_lock: Mutex<DrainFields>,
    holder: AtomicUsize,
    trap_waiting: AtomicI32,
    blob_id: u64,
    blob_hold: *mut c_void,
    hdr: *mut MnRing,
    thread: Mutex<Option<JoinHandle<()>>>,
    wake_lock: Mutex<WakeState>,
    wake_cv: Condvar,
    stop: AtomicBool,
    nwaiters: AtomicU32,
    finished: AtomicU64,
    in_queue_op: AtomicU32,
    queue_op_end: AtomicU64,
    in_sync_non_qop: AtomicU32,
    sync_non_qop_end: AtomicU64,
    serial: u64,
    state: UnsafeCell<[u64; 8]>,
}

// SAFETY: `Ring` synchronizes all mutable fields via `drain_lock`, `wake_lock`, `thread`,
// atomics, or single-owner ring execution; `blob_hold` keeps the `Blob` mapping alive until
// `Ring::drop`, so `hdr` remains valid for the entire lifetime of `Ring`.
unsafe impl Send for Ring {}
// SAFETY: Shared across consumer, vCPU drainer, predrainer, and snapshot callers with proper
// locking, while `blob_hold` guarantees the underlying `Blob` mapping outlives every `Arc<Ring>`.
unsafe impl Sync for Ring {}

impl Ring {
    #[inline]
    fn hdr(&self) -> &MnRing {
        // SAFETY: `self.blob_hold` retains a reference on the `Blob` until `Ring::drop`, so
        // `self.hdr` stays mapped for as long as `&self` is alive.
        unsafe { &*self.hdr }
    }

    #[inline]
    fn state_ptr(&self) -> *mut c_void {
        self.state.get().cast::<c_void>()
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: `self.blob_hold` was acquired via `blob_hold` in `attach` and is owned uniquely by `self`.
        unsafe { blob_release(self.blob_hold) };
    }
}

enum RingSlot {
    Empty,
    Tomb,
    Entry(Arc<Ring>),
}

struct RingTable {
    rings: Vec<Arc<Ring>>,
    drained_vec: Vec<(u32, Arc<Ring>)>,
    ring_index: Vec<RingSlot>,
    ring_iused: usize,
    ring_itomb: usize,
    next_serial: u64,
}

impl RingTable {
    fn new() -> Self {
        Self {
            rings: Vec::new(),
            drained_vec: Vec::with_capacity(MN_MAX_RINGS),
            ring_index: Vec::new(),
            ring_iused: 0,
            ring_itomb: 0,
            next_serial: 0,
        }
    }

    fn index_grow(&mut self, cap: usize) {
        let mut grown = Vec::with_capacity(cap);
        grown.resize_with(cap, || RingSlot::Empty);
        let mask = cap - 1;
        for slot in self.ring_index.drain(..) {
            if let RingSlot::Entry(r) = slot {
                let mut j = blob_hash(r.ctx_id, r.blob_id) & mask;
                while !matches!(grown[j], RingSlot::Empty) {
                    j = (j + 1) & mask;
                }
                grown[j] = RingSlot::Entry(r);
            }
        }
        self.ring_index = grown;
        self.ring_itomb = 0;
    }

    fn index_insert(&mut self, r: Arc<Ring>) {
        if (self.ring_iused + self.ring_itomb + 1) * 4 >= self.ring_index.len() * 3 {
            let cap = if self.ring_index.is_empty() {
                64
            } else {
                self.ring_index.len() * 2
            };
            self.index_grow(cap);
        }
        let mask = self.ring_index.len() - 1;
        let mut first_tomb = None;
        let mut i = blob_hash(r.ctx_id, r.blob_id) & mask;
        loop {
            match &self.ring_index[i] {
                RingSlot::Tomb => {
                    if first_tomb.is_none() {
                        first_tomb = Some(i);
                    }
                    i = (i + 1) & mask;
                }
                RingSlot::Empty => {
                    let at = first_tomb.unwrap_or(i);
                    if matches!(self.ring_index[at], RingSlot::Tomb) {
                        self.ring_itomb -= 1;
                    }
                    self.ring_index[at] = RingSlot::Entry(r);
                    self.ring_iused += 1;
                    return;
                }
                RingSlot::Entry(_) => {
                    i = (i + 1) & mask;
                }
            }
        }
    }

    fn index_remove(&mut self, r: &Arc<Ring>) {
        let cap = self.ring_index.len();
        if cap == 0 {
            return;
        }
        let mask = cap - 1;
        let mut i = blob_hash(r.ctx_id, r.blob_id) & mask;
        loop {
            match &self.ring_index[i] {
                RingSlot::Empty => return,
                RingSlot::Entry(entry) if Arc::ptr_eq(entry, r) => {
                    self.ring_index[i] = RingSlot::Tomb;
                    self.ring_iused -= 1;
                    self.ring_itomb += 1;
                    if self.ring_itomb > 32 && self.ring_itomb * 2 > self.ring_iused {
                        self.index_grow(cap);
                    }
                    return;
                }
                _ => {
                    i = (i + 1) & mask;
                }
            }
        }
    }

    fn find(&self, ctx_id: u32, blob_id: u64) -> Option<&Arc<Ring>> {
        let cap = self.ring_index.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let mut i = blob_hash(ctx_id, blob_id) & mask;
        loop {
            match &self.ring_index[i] {
                RingSlot::Empty => return None,
                RingSlot::Entry(r) if r.ctx_id == ctx_id && r.blob_id == blob_id => return Some(r),
                _ => i = (i + 1) & mask,
            }
        }
    }
}

// ---- Global Executor State ----

#[derive(Default)]
struct WaitPending {
    wait_ring: Option<Arc<Ring>>,
    wait_seq: u64,
    notify_wait: Option<(u64, u64)>,
}

struct NWaiter {
    ctx_id: u32,
    ring_idx: u32,
    blob: u64,
    arg: u64,
    fence_id: u64,
}

struct PredrainState {
    started: bool,
    stop: bool,
    thread: Option<JoinHandle<()>>,
}

struct AtomicCallbacks {
    handler: AtomicPtr<()>,
    fence_done: AtomicPtr<()>,
    progress: AtomicPtr<()>,
    context_end: AtomicPtr<()>,
    ring_end: AtomicPtr<()>,
    pool_push: AtomicPtr<()>,
    pool_pop: AtomicPtr<()>,
    is_queue_op: AtomicPtr<()>,
    needs_drain_others: AtomicPtr<()>,
}

impl AtomicCallbacks {
    const fn new() -> Self {
        Self {
            handler: AtomicPtr::new(ptr::null_mut()),
            fence_done: AtomicPtr::new(ptr::null_mut()),
            progress: AtomicPtr::new(ptr::null_mut()),
            context_end: AtomicPtr::new(ptr::null_mut()),
            ring_end: AtomicPtr::new(ptr::null_mut()),
            pool_push: AtomicPtr::new(ptr::null_mut()),
            pool_pop: AtomicPtr::new(ptr::null_mut()),
            is_queue_op: AtomicPtr::new(ptr::null_mut()),
            needs_drain_others: AtomicPtr::new(ptr::null_mut()),
        }
    }

    fn set(
        &self,
        handler: Option<MnOpFn>,
        hooks: Option<&MnExecutorHooks>,
        fence_done: DxmtFenceDoneFn,
    ) {
        let store_opt = |dst: &AtomicPtr<()>, p: *mut ()| {
            dst.store(p, Ordering::Release);
        };
        store_opt(
            &self.handler,
            handler.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(&self.fence_done, fence_done as *mut ());
        let h = hooks.copied().unwrap_or_default();
        store_opt(
            &self.progress,
            h.progress.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(
            &self.context_end,
            h.context_end.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(
            &self.ring_end,
            h.ring_end.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(
            &self.pool_push,
            h.pool_push.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(
            &self.pool_pop,
            h.pool_pop.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(
            &self.is_queue_op,
            h.is_queue_op.map_or(ptr::null_mut(), |f| f as *mut ()),
        );
        store_opt(
            &self.needs_drain_others,
            h.needs_drain_others
                .map_or(ptr::null_mut(), |f| f as *mut ()),
        );
    }

    #[inline]
    fn load_handler(&self) -> Option<MnOpFn> {
        let p = self.handler.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` was stored from a valid `MnOpFn` function pointer.
            Some(unsafe { transmute::<*mut (), MnOpFn>(p) })
        }
    }

    #[inline]
    fn call_fence_done(&self, ctx_id: u32, ring_idx: u32, fence_id: u64) {
        let p = self.fence_done.load(Ordering::Acquire);
        if !p.is_null() {
            // SAFETY: `p` was stored from a valid `DxmtFenceDoneFn` function pointer.
            let f = unsafe { transmute::<*mut (), DxmtFenceDoneFn>(p) };
            // SAFETY: Calling host-supplied fence completion callback.
            unsafe { f(ctx_id, ring_idx, fence_id) };
        }
    }

    #[inline]
    fn load_progress(&self) -> Option<unsafe extern "C" fn(u32, *mut c_void)> {
        let p = self.progress.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` was stored from `MnExecutorHooks::progress`.
            Some(unsafe { transmute::<*mut (), unsafe extern "C" fn(u32, *mut c_void)>(p) })
        }
    }

    #[inline]
    fn load_context_end(&self) -> Option<unsafe extern "C" fn(u32)> {
        let p = self.context_end.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` was stored from `MnExecutorHooks::context_end`.
            Some(unsafe { transmute::<*mut (), unsafe extern "C" fn(u32)>(p) })
        }
    }

    #[inline]
    fn load_ring_end(&self) -> Option<unsafe extern "C" fn(u32, *mut c_void)> {
        let p = self.ring_end.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` was stored from `MnExecutorHooks::ring_end`.
            Some(unsafe { transmute::<*mut (), unsafe extern "C" fn(u32, *mut c_void)>(p) })
        }
    }

    #[inline]
    fn load_pool(
        &self,
    ) -> Option<(
        unsafe extern "C" fn() -> *mut c_void,
        unsafe extern "C" fn(*mut c_void),
    )> {
        let push = self.pool_push.load(Ordering::Acquire);
        let pop = self.pool_pop.load(Ordering::Acquire);
        if push.is_null() || pop.is_null() {
            None
        } else {
            // SAFETY: `push` and `pop` were stored from `MnExecutorHooks::pool_push`/`pool_pop`.
            unsafe {
                Some((
                    transmute::<*mut (), unsafe extern "C" fn() -> *mut c_void>(push),
                    transmute::<*mut (), unsafe extern "C" fn(*mut c_void)>(pop),
                ))
            }
        }
    }

    #[inline]
    fn load_is_queue_op(&self) -> Option<unsafe extern "C" fn(u32) -> c_int> {
        let p = self.is_queue_op.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` was stored from `MnExecutorHooks::is_queue_op`.
            Some(unsafe { transmute::<*mut (), unsafe extern "C" fn(u32) -> c_int>(p) })
        }
    }

    #[inline]
    fn load_needs_drain_others(&self) -> Option<unsafe extern "C" fn(u32) -> c_int> {
        let p = self.needs_drain_others.load(Ordering::Acquire);
        if p.is_null() {
            None
        } else {
            // SAFETY: `p` was stored from `MnExecutorHooks::needs_drain_others`.
            Some(unsafe { transmute::<*mut (), unsafe extern "C" fn(u32) -> c_int>(p) })
        }
    }
}

struct ExecutorState {
    spin_ns: AtomicU64,
    blob_shards: [BlobShard; BLOB_SHARDS],
    rings_lock: RwLock<RingTable>,
    callbacks: AtomicCallbacks,
    wait_pending: Mutex<WaitPending>,
    nw_lock: Mutex<Vec<NWaiter>>,
    async_failures: AtomicU64,
    submit_lock: Mutex<()>,
    predrain_lock: Mutex<PredrainState>,
    predrain_cv: Condvar,
    predrain_active: AtomicBool,
    predrain_awake: AtomicBool,
    predrain_atexit_registered: AtomicBool,
}

impl ExecutorState {
    fn new() -> Self {
        Self {
            spin_ns: AtomicU64::new(MN_EXECUTOR_SPIN_DEFAULT_NS),
            blob_shards: [const { BlobShard::new() }; BLOB_SHARDS],
            rings_lock: RwLock::new(RingTable::new()),
            callbacks: AtomicCallbacks::new(),
            wait_pending: Mutex::new(WaitPending::default()),
            nw_lock: Mutex::new(Vec::with_capacity(MAX_NWAITERS)),
            async_failures: AtomicU64::new(0),
            submit_lock: Mutex::new(()),
            predrain_lock: Mutex::new(PredrainState {
                started: false,
                stop: false,
                thread: None,
            }),
            predrain_cv: Condvar::new(),
            predrain_active: AtomicBool::new(false),
            predrain_awake: AtomicBool::new(false),
            predrain_atexit_registered: AtomicBool::new(false),
        }
    }

    #[inline]
    fn shard(&self, ctx_id: u32, blob_id: u64) -> &BlobShard {
        &self.blob_shards[blob_hash(ctx_id, blob_id) & (BLOB_SHARDS - 1)]
    }
}

static EXECUTOR: OnceLock<ExecutorState> = OnceLock::new();

#[inline]
fn exec() -> &'static ExecutorState {
    EXECUTOR.get_or_init(ExecutorState::new)
}

thread_local! {
    static HOLDS_SUBMIT: Cell<bool> = const { Cell::new(false) };
    static DRAIN_SKIP_QUEUE_OPS: Cell<bool> = const { Cell::new(false) };
    static DRAIN_LIST: RefCell<Vec<Arc<Ring>>> = const { RefCell::new(Vec::new()) };
}

// ---- Spin Parsing ----

pub fn spin_ns_from_str(value: Option<&str>) -> u64 {
    let Some(s) = value else {
        return MN_EXECUTOR_SPIN_DEFAULT_NS;
    };
    if !s.is_empty() {
        if let Ok(us) = s.parse::<i64>() {
            if (0..=2000).contains(&us) {
                return (us as u64) * 1000;
            }
        }
    }
    eprintln!(
        "mn-executor: MN_EXECUTOR_SPIN_US={s} isn't 0 to 2000, {} us instead",
        MN_EXECUTOR_SPIN_DEFAULT_NS / 1000
    );
    MN_EXECUTOR_SPIN_DEFAULT_NS
}

// ---- Blob API ----

pub fn blob(ctx_id: u32, blob_id: u64, offset: u64, len: u64) -> *mut c_void {
    let state = exec();
    let shard = state.shard(ctx_id, blob_id);
    let guard = read_rwlock(&shard.lock);
    find_blob_ptr(&guard, ctx_id, blob_id, offset, len)
        .map_or(ptr::null_mut(), |(_, p)| p.cast::<c_void>())
}

/// # Safety
/// If returning a non-null pointer, `*hold` is populated with an opaque handle that must later be
/// released via `blob_release`.
pub unsafe fn blob_hold(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    let state = exec();
    let shard = state.shard(ctx_id, blob_id);
    let guard = read_rwlock(&shard.lock);
    let Some((b, p)) = find_blob_ptr(&guard, ctx_id, blob_id, offset, len) else {
        return ptr::null_mut();
    };
    // SAFETY: `b` is a live `Blob` under the shard read lock.
    unsafe {
        (*b).refs.fetch_add(1, Ordering::SeqCst);
        if !hold.is_null() {
            *hold = b.cast::<c_void>();
        }
    }
    p.cast::<c_void>()
}

/// # Safety
/// `hold` must be a handle obtained from `blob_hold` and not already released.
pub unsafe fn blob_release(hold: *mut c_void) {
    if hold.is_null() {
        return;
    }
    let b_ptr = hold.cast::<Blob>();
    // SAFETY: Caller guarantees `hold` is a live `Blob` reference.
    if unsafe { (*b_ptr).refs.fetch_sub(1, Ordering::SeqCst) } == 1 {
        // SAFETY: Last reference dropped; `ptr`/`size` came from `mmap`, and `b_ptr` from `Box::into_raw`.
        unsafe {
            let b = Box::from_raw(b_ptr);
            libc::munmap(b.ptr.cast::<c_void>(), b.size as usize);
        }
    }
}

// ---- Ring Execution ----

fn complete_waiters(state: &ExecutorState, r: &Ring, w: &mut WakeState, all: bool) {
    let done = r.hdr().done_seq.load(Ordering::Acquire);
    let mut i = 0;
    while i < w.waiters.len() {
        if all || w.waiters[i].seq <= done {
            let waiter = w.waiters[i];
            state
                .callbacks
                .call_fence_done(r.ctx_id, waiter.ring_idx, waiter.fence_id);
            w.waiters.swap_remove(i);
        } else {
            i += 1;
        }
    }
    r.nwaiters.store(w.waiters.len() as u32, Ordering::Relaxed);
}

fn run(state: &ExecutorState, r: &Ring, df: &mut DrainFields, rec: &MnRec) {
    let op = rec.op & !(MN_REC_SYNC | MN_REC_SUBMIT);
    let sync = (rec.op & MN_REC_SYNC) != 0;
    let mut n: u32 = 0;
    let mut status: i32 = 0;
    if op != MN_OP_NOP && op != MN_OP_BLOB_RELEASE {
        status = if let Some(h) = state.callbacks.load_handler() {
            // SAFETY: Handler callback operates on the ring's state, payload, and reply buffer
            // which remain valid for this record's execution.
            unsafe {
                h(
                    r.ctx_id,
                    r.state_ptr(),
                    op,
                    df.view.payload.cast::<c_void>(),
                    rec.len,
                    if sync {
                        df.view.reply.cast::<c_void>()
                    } else {
                        ptr::null_mut()
                    },
                    if sync { MN_REPLY_BYTES as u32 } else { 0 },
                    &mut n,
                )
            }
        } else {
            MN_ENOSYS
        };
    }
    if n > MN_REPLY_BYTES as u32 {
        n = MN_REPLY_BYTES as u32;
    }
    if sync {
        let hdr = r.hdr();
        hdr.reply_len.store(n, Ordering::Relaxed);
        hdr.reply_status.store(status, Ordering::Relaxed);
    } else if status < 0 {
        state.async_failures.fetch_add(1, Ordering::SeqCst);
        error(
            "asynchronous op failed",
            op as u64,
            (status as i64).wrapping_neg() as u64,
        );
    }
    // H4: only a publishing record creates a new completion to deliver; gating the fence +
    // waiter check on it keeps the Dekker pair with `add_waiter` for every publishing record
    // while skipping ~63/64 redundant `SeqCst` fences (see plan §4.1).
    let published = df.view.done(&mut df.tail);
    r.finished.store(df.tail, Ordering::Release);
    if r.drained {
        return;
    }
    if published {
        fence(Ordering::SeqCst); // done_seq, then nwaiters: pairs with add_waiter
        if r.nwaiters.load(Ordering::Relaxed) != 0 {
            let mut w = lock_mutex(&r.wake_lock);
            complete_waiters(state, r, &mut w, false);
        }
    }
}

fn consume(state: &ExecutorState, r: Arc<Ring>) {
    // SAFETY: Setting QoS class on the current consumer thread is valid on macOS.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
    let spin_ns = state.spin_ns.load(Ordering::Relaxed);
    // H5: `idle` is armed lazily on the busy→idle transition (no per-record `now_ns()`), and
    // the clock is read only every 64 spin iterations while idle. `spin_ns == 0` skips the
    // spin block entirely, preserving exact 0-spin without the old per-iteration clock reads.
    let mut idle: Option<u64> = None;
    let mut spin_iters: u32 = 0;
    let pool_hooks = state.callbacks.load_pool();
    let progress_hook = state.callbacks.load_progress();
    let mut pool: Option<*mut c_void> = None;
    let mut batch: u32 = 0;

    let mut df = lock_mutex(&r.drain_lock);
    loop {
        let next_rec = {
            let DrainFields { view, tail, .. } = &mut *df;
            view.next(tail)
        };
        if let Some(rec) = next_rec {
            if let Some((push, _)) = pool_hooks {
                if pool.is_none() {
                    // SAFETY: `pool_push` returns an opaque pool token for `pool_pop`.
                    pool = Some(unsafe { push() });
                }
            }
            run(state, &r, &mut df, &rec);
            if let Some(progress) = progress_hook {
                df.since_progress += 1;
                if df.since_progress == 64 {
                    df.since_progress = 0;
                    // SAFETY: `r.state_ptr()` is valid for this consumer ring.
                    unsafe { progress(r.ctx_id, r.state_ptr()) };
                }
            }
            if let Some((_, pop)) = pool_hooks {
                batch += 1;
                if batch == 64 {
                    if let Some(p) = pool.take() {
                        // SAFETY: `p` was returned by `pool_push` on this thread.
                        unsafe { pop(p) };
                    }
                    batch = 0;
                }
            }
            idle = None;
            continue;
        }
        if r.stop.load(Ordering::SeqCst) {
            if let (Some((_, pop)), Some(p)) = (pool_hooks, pool.take()) {
                // SAFETY: `p` was returned by `pool_push` on this thread.
                unsafe { pop(p) };
            }
            return;
        }
        if df.view.broken {
            if let (Some((_, pop)), Some(p)) = (pool_hooks, pool.take()) {
                // SAFETY: `p` was returned by `pool_push` on this thread.
                unsafe { pop(p) };
            }
            error(
                "ring broken: a record didn't fit what was published",
                r.ctx_id as u64,
                r.blob_id,
            );
            let mut w = lock_mutex(&r.wake_lock);
            while !r.stop.load(Ordering::SeqCst) {
                w = wait_cv(&r.wake_cv, w);
            }
            return;
        }
        if spin_ns > 0 {
            let now = match idle {
                None => {
                    idle = Some(now_ns());
                    spin_iters = 1;
                    spin_wait_ring_head(df.view.hdr(), df.view.seen, spin_ns);
                    continue;
                }
                Some(since) => {
                    #[cfg(target_arch = "aarch64")]
                    let check_clock = wfxt_config().0 || (spin_iters & 63) == 0;
                    #[cfg(not(target_arch = "aarch64"))]
                    let check_clock = (spin_iters & 63) == 0;
                    spin_iters = spin_iters.wrapping_add(1);
                    if check_clock {
                        let elapsed = now_ns().wrapping_sub(since);
                        if elapsed >= spin_ns {
                            None
                        } else {
                            Some(spin_ns - elapsed)
                        }
                    } else {
                        Some(spin_ns)
                    }
                }
            };
            if let Some(remaining) = now {
                spin_wait_ring_head(df.view.hdr(), df.view.seen, remaining);
                continue;
            }
        }
        if let Some(progress) = progress_hook {
            // SAFETY: `r.state_ptr()` is valid for this consumer ring.
            unsafe { progress(r.ctx_id, r.state_ptr()) };
        }
        if let (Some((_, pop)), Some(p)) = (pool_hooks, pool.take()) {
            // SAFETY: `p` was returned by `pool_push` on this thread.
            unsafe { pop(p) };
            batch = 0;
        }
        if !df.view.try_park(df.tail) {
            spin_iters = 0;
            continue;
        }
        let mut w = lock_mutex(&r.wake_lock);
        while !w.wake_pending && !r.stop.load(Ordering::SeqCst) {
            w = wait_cv(&r.wake_cv, w);
        }
        w.wake_pending = false;
        drop(w);
        df.view.unpark();
        idle = None;
        spin_iters = 0;
    }
}

fn wake(r: &Ring) {
    let mut w = lock_mutex(&r.wake_lock);
    w.wake_pending = true;
    r.wake_cv.notify_one();
}

fn attach(state: &ExecutorState, ctx_id: u32, blob_id: u64, drained: bool) {
    let mut hold = ptr::null_mut();
    // SAFETY: `hold` is a valid out-pointer; retains the ring mapping until `Ring::drop`.
    let p = unsafe { blob_hold(ctx_id, blob_id, 0, MN_RING_BLOB_BYTES as u64, &raw mut hold) };
    if p.is_null() {
        error("attach: not a free ring blob", ctx_id as u64, blob_id);
        return;
    }
    {
        let table = read_rwlock(&state.rings_lock);
        if table.find(ctx_id, blob_id).is_some() {
            // SAFETY: `hold` was acquired above and is not yet transferred to a `Ring`.
            unsafe { blob_release(hold) };
            error("attach: not a free ring blob", ctx_id as u64, blob_id);
            return;
        }
        let count = table.rings.iter().filter(|r| r.ctx_id == ctx_id).count();
        if count >= MN_MAX_RINGS {
            // SAFETY: `hold` was acquired above and is not yet transferred to a `Ring`.
            unsafe { blob_release(hold) };
            error(
                "attach: the context has its maximum of rings",
                ctx_id as u64,
                MN_MAX_RINGS as u64,
            );
            return;
        }
    }

    let blob_u8 = p.cast::<u8>();
    // SAFETY: `blob_hold()` verified `p` spans at least `MN_RING_BLOB_BYTES`.
    let view = unsafe { MnRingView::init(blob_u8) };
    let hdr = view.hdr;

    let mut r = Arc::new(Ring {
        ctx_id,
        drained,
        stopped: AtomicBool::new(false),
        drain_lock: Mutex::new(DrainFields {
            view,
            tail: 0,
            broken_said: false,
            since_progress: 0,
        }),
        holder: AtomicUsize::new(0),
        trap_waiting: AtomicI32::new(0),
        blob_id,
        blob_hold: hold,
        hdr,
        thread: Mutex::new(None),
        wake_lock: Mutex::new(WakeState {
            wake_pending: false,
            waiters: Vec::with_capacity(MAX_WAITERS),
        }),
        wake_cv: Condvar::new(),
        stop: AtomicBool::new(false),
        nwaiters: AtomicU32::new(0),
        finished: AtomicU64::new(0),
        in_queue_op: AtomicU32::new(0),
        queue_op_end: AtomicU64::new(0),
        in_sync_non_qop: AtomicU32::new(0),
        sync_non_qop_end: AtomicU64::new(0),
        serial: 0,
        state: UnsafeCell::new([0u64; 8]),
    });

    {
        let mut table = write_rwlock(&state.rings_lock);
        table.next_serial += 1;
        let serial = table.next_serial;
        if let Some(mut_r) = Arc::get_mut(&mut r) {
            mut_r.serial = serial;
        }
        if !drained {
            let r_clone = Arc::clone(&r);
            match std::thread::Builder::new().spawn(move || consume(exec(), r_clone)) {
                Ok(handle) => {
                    *lock_mutex(&r.thread) = Some(handle);
                }
                Err(_) => {
                    error("attach: no consumer thread", ctx_id as u64, blob_id);
                    return;
                }
            }
        }
        table.rings.push(Arc::clone(&r));
        table.index_insert(Arc::clone(&r));
        if drained {
            table.drained_vec.push((ctx_id, Arc::clone(&r)));
        }
    }
    r.hdr().reply_len.store(MN_ATTACHED, Ordering::Release);
}

fn stop(state: &ExecutorState, r: &Arc<Ring>) {
    {
        let mut table = write_rwlock(&state.rings_lock);
        if let Some(pos) = table.rings.iter().position(|x| Arc::ptr_eq(x, r)) {
            table.rings.swap_remove(pos);
        }
        table.index_remove(r);
        if r.drained {
            if let Some(pos) = table
                .drained_vec
                .iter()
                .position(|(_, x)| Arc::ptr_eq(x, r))
            {
                table.drained_vec.swap_remove(pos);
            }
        }
    }
    if r.drained {
        r.trap_waiting.fetch_add(1, Ordering::AcqRel);
        let _guard = lock_mutex(&r.drain_lock);
        r.stopped.store(true, Ordering::Release);
        drop(_guard);
        r.trap_waiting.fetch_sub(1, Ordering::Release);
    } else {
        {
            let _w = lock_mutex(&r.wake_lock);
            r.stop.store(true, Ordering::SeqCst);
            r.wake_cv.notify_one();
        }
        if let Some(handle) = lock_mutex(&r.thread).take() {
            let _ = handle.join();
        }
    }
    {
        let mut w = lock_mutex(&r.wake_lock);
        complete_waiters(state, r, &mut w, true);
    }
    {
        let mut wp = lock_mutex(&state.wait_pending);
        if wp.wait_ring.as_ref().is_some_and(|w| Arc::ptr_eq(w, r)) {
            wp.wait_ring = None;
        }
    }
    if let Some(ring_end) = state.callbacks.load_ring_end() {
        // SAFETY: Consumer/drainer has stopped; `r.state_ptr()` is exclusively available.
        unsafe { ring_end(r.ctx_id, r.state_ptr()) };
    }
}

// ---- Drained Rings & Pre-drain ----

fn take(r: &Ring) -> MutexGuard<'_, DrainFields> {
    let guard = lock_mutex(&r.drain_lock);
    r.holder.store(current_tid(), Ordering::SeqCst);
    guard
}

fn try_take(r: &Ring) -> Option<MutexGuard<'_, DrainFields>> {
    let guard = match r.drain_lock.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    r.holder.store(current_tid(), Ordering::SeqCst);
    Some(guard)
}

fn let_go(r: &Ring, guard: MutexGuard<'_, DrainFields>) {
    r.holder.store(0, Ordering::SeqCst);
    drop(guard);
}

#[inline]
fn begin_queue_op(r: &Ring, tail: u64, rec: &MnRec, qop: bool) {
    if !qop {
        return;
    }
    let rec_next_tail = tail + crate::ring::mn_ring_rec_size(rec.len) as u64;
    r.queue_op_end.store(rec_next_tail, Ordering::Release);
    r.in_queue_op.store(1, Ordering::Release);
}

#[inline]
fn end_queue_op(r: &Ring, qop: bool) {
    if qop {
        r.in_queue_op.store(0, Ordering::Release);
    }
}

struct SyncNonQopGuard<'a>(&'a Ring);
impl Drop for SyncNonQopGuard<'_> {
    fn drop(&mut self) {
        self.0.in_sync_non_qop.store(0, Ordering::Release);
    }
}

#[inline]
fn begin_sync_non_qop<'a>(
    r: &'a Ring,
    tail: u64,
    rec: &MnRec,
    qop: bool,
) -> Option<SyncNonQopGuard<'a>> {
    if qop || (rec.op & MN_REC_SYNC) == 0 || (rec.op & MN_REC_SUBMIT) != 0 {
        return None;
    }
    let next = tail + crate::ring::mn_ring_rec_size(rec.len) as u64;
    r.sync_non_qop_end.store(next, Ordering::Release);
    r.in_sync_non_qop.store(1, Ordering::Release);
    Some(SyncNonQopGuard(r))
}

#[inline]
fn idle(q: &Ring) -> bool {
    let done = q.finished.load(Ordering::Acquire);
    done == q.hdr().head.load(Ordering::Acquire)
}

struct SkipGuard(bool);
impl Drop for SkipGuard {
    fn drop(&mut self) {
        DRAIN_SKIP_QUEUE_OPS.with(|c| c.set(self.0));
    }
}

struct DrainListGuard(Vec<Arc<Ring>>);
impl Drop for DrainListGuard {
    fn drop(&mut self) {
        self.0.clear();
        let list = std::mem::take(&mut self.0);
        if list.capacity() > 0 {
            let _ = DRAIN_LIST.try_with(|c| {
                let mut slot = c.borrow_mut();
                if list.capacity() > slot.capacity() {
                    *slot = list;
                }
            });
        }
    }
}

fn drain_others(state: &ExecutorState, r: &Ring, include_queue_ops: bool) {
    let mut list = DrainListGuard(DRAIN_LIST.with(|c| std::mem::take(&mut *c.borrow_mut())));
    {
        let table = read_rwlock(&state.rings_lock);
        for &(ctx_id, ref q) in &table.drained_vec {
            if list.0.len() >= MN_MAX_RINGS {
                break;
            }
            if ctx_id != r.ctx_id {
                continue;
            }
            if ptr::eq(Arc::as_ptr(q), r) || idle(q) {
                continue;
            }
            if !include_queue_ops
                && q.in_queue_op.load(Ordering::Acquire) != 0
                && q.queue_op_end.load(Ordering::Acquire) == q.hdr().head.load(Ordering::Acquire)
            {
                continue;
            }
            if q.in_sync_non_qop.load(Ordering::Acquire) != 0
                && q.sync_non_qop_end.load(Ordering::Acquire) == q.hdr().head.load(Ordering::Acquire)
            {
                continue;
            }
            list.0.push(Arc::clone(q));
        }
    }
    let prev_skip = DRAIN_SKIP_QUEUE_OPS.with(|c| {
        let prev = c.get();
        c.set(!include_queue_ops);
        prev
    });
    let _restore = SkipGuard(prev_skip);
    let me = current_tid();
    for q in &list.0 {
        if !q.stopped.load(Ordering::Acquire) && q.holder.load(Ordering::SeqCst) != me {
            if q.in_sync_non_qop.load(Ordering::Acquire) != 0
                && q.sync_non_qop_end.load(Ordering::Acquire) == q.hdr().head.load(Ordering::Acquire)
            {
                continue;
            }
            q.trap_waiting.fetch_add(1, Ordering::AcqRel);
            let guard = take(q);
            q.trap_waiting.fetch_sub(1, Ordering::Release);
            let guard = if !q.stopped.load(Ordering::Acquire) {
                drain(state, q, guard)
            } else {
                guard
            };
            let_go(q, guard);
        }
    }
}

fn drain<'a>(
    state: &'a ExecutorState,
    r: &'a Ring,
    mut guard: MutexGuard<'a, DrainFields>,
) -> MutexGuard<'a, DrainFields> {
    let mut submit_guard: Option<MutexGuard<'a, ()>> = None;
    let pool_hooks = state.callbacks.load_pool();
    let progress_hook = state.callbacks.load_progress();
    let is_qop_hook = state.callbacks.load_is_queue_op();
    let ndo_hook = state.callbacks.load_needs_drain_others();
    let mut pool = pool_hooks.map(|(push, _)| {
        // SAFETY: `pool_push` returns an opaque autorelease pool token.
        unsafe { push() }
    });
    let mut batch: u32 = 0;

    while !r.stopped.load(Ordering::Acquire) {
        let next_rec = {
            let DrainFields { view, tail, .. } = &mut *guard;
            view.next(tail)
        };
        let Some(rec) = next_rec else {
            break;
        };
        let op = rec.op & !(MN_REC_SYNC | MN_REC_SUBMIT);
        let qop = if (rec.op & (MN_REC_SYNC | MN_REC_SUBMIT)) != 0 {
            if let Some(f) = is_qop_hook {
                // SAFETY: `is_queue_op` classifies the stripped opcode.
                unsafe { f(op) != 0 }
            } else {
                (rec.op & MN_REC_SUBMIT) != 0
            }
        } else {
            false
        };
        if DRAIN_SKIP_QUEUE_OPS.with(|c| c.get()) && qop {
            break;
        }
        let mut did_submit = false;
        if (rec.op & MN_REC_SUBMIT) != 0 {
            let ndo = if let Some(f) = ndo_hook {
                // SAFETY: `needs_drain_others` classifies the stripped opcode.
                unsafe { f(op) != 0 }
            } else {
                true
            };
            if !ndo {
                begin_queue_op(r, guard.tail, &rec, qop);
                run(state, r, &mut guard, &rec);
                end_queue_op(r, qop);
                did_submit = true;
            } else if !HOLDS_SUBMIT.with(|c| c.get()) {
                let sg = match state.submit_lock.try_lock() {
                    Ok(g) => g,
                    Err(TryLockError::Poisoned(e)) => e.into_inner(),
                    Err(TryLockError::WouldBlock) => {
                        let_go(r, guard);
                        let g = lock_mutex(&state.submit_lock);
                        guard = take(r);
                        g
                    }
                };
                HOLDS_SUBMIT.with(|c| c.set(true));
                submit_guard = Some(sg);
                continue;
            } else {
                drain_others(state, r, qop);
                if let Some(sg) = submit_guard.take() {
                    begin_queue_op(r, guard.tail, &rec, qop);
                    HOLDS_SUBMIT.with(|c| c.set(false));
                    drop(sg);
                    run(state, r, &mut guard, &rec);
                    end_queue_op(r, qop);
                } else {
                    run(state, r, &mut guard, &rec);
                }
                did_submit = true;
            }
        } else {
            begin_queue_op(r, guard.tail, &rec, qop);
            if let Some(sg) = submit_guard.take() {
                HOLDS_SUBMIT.with(|c| c.set(false));
                drop(sg);
            }
            let _sync_guard = begin_sync_non_qop(r, guard.tail, &rec, qop);
            run(state, r, &mut guard, &rec);
            drop(_sync_guard);
            end_queue_op(r, qop);
        }
        if let Some(progress) = progress_hook {
            guard.since_progress += 1;
            if qop || did_submit || guard.since_progress == 64 {
                guard.since_progress = 0;
                // SAFETY: `r.state_ptr()` is exclusively held under `r.drain_lock`.
                unsafe { progress(r.ctx_id, r.state_ptr()) };
            }
        }
        if let Some((push, pop)) = pool_hooks {
            batch += 1;
            if batch == 64 {
                if let Some(p) = pool.take() {
                    // SAFETY: `p` was returned by `pool_push` on this thread.
                    unsafe { pop(p) };
                }
                // SAFETY: Refreshing batch pool on this thread.
                pool = Some(unsafe { push() });
                batch = 0;
            }
        }
    }

    if let Some(sg) = submit_guard.take() {
        HOLDS_SUBMIT.with(|c| c.set(false));
        drop(sg);
    }
    if guard.view.broken && !guard.broken_said {
        guard.broken_said = true;
        error(
            "ring broken: a record didn't fit what was published",
            r.ctx_id as u64,
            r.blob_id,
        );
    }
    if let Some(progress) = progress_hook {
        if r.stopped.load(Ordering::Acquire) && guard.since_progress != 0 {
            guard.since_progress = 0;
            // SAFETY: `r.state_ptr()` is exclusively held under `r.drain_lock`.
            unsafe { progress(r.ctx_id, r.state_ptr()) };
        }
    }
    if let (Some((_, pop)), Some(p)) = (pool_hooks, pool.take()) {
        // SAFETY: `p` was returned by `pool_push` on this thread.
        unsafe { pop(p) };
    }
    guard
}

fn predrain_one(state: &ExecutorState, q: &Ring, df: &mut DrainFields) -> u32 {
    let pool_hooks = state.callbacks.load_pool();
    let progress_hook = state.callbacks.load_progress();
    let is_qop_hook = state.callbacks.load_is_queue_op();
    let mut pool = pool_hooks.map(|(push, _)| {
        // SAFETY: `pool_push` returns an opaque autorelease pool token.
        unsafe { push() }
    });
    let mut batch: u32 = 0;
    let mut done: u32 = 0;
    while done < 128
        && !q.stopped.load(Ordering::Acquire)
        && q.trap_waiting.load(Ordering::Acquire) == 0
    {
        let next_rec = {
            let DrainFields { view, tail, .. } = df;
            view.next(tail)
        };
        let Some(rec) = next_rec else {
            break;
        };
        if (rec.op & (MN_REC_SYNC | MN_REC_SUBMIT)) != 0 {
            break;
        }
        let op = rec.op & !(MN_REC_SYNC | MN_REC_SUBMIT);
        if let Some(f) = is_qop_hook {
            // SAFETY: `is_queue_op` classifies the stripped opcode.
            if unsafe { f(op) != 0 } {
                break;
            }
        }
        run(state, q, df, &rec);
        done += 1;
        if let Some(progress) = progress_hook {
            df.since_progress += 1;
            if df.since_progress == 64 {
                df.since_progress = 0;
                // SAFETY: `q.state_ptr()` is exclusively held under `q.drain_lock`.
                unsafe { progress(q.ctx_id, q.state_ptr()) };
            }
        }
        if let Some((push, pop)) = pool_hooks {
            batch += 1;
            if batch == 64 {
                if let Some(p) = pool.take() {
                    // SAFETY: `p` was returned by `pool_push` on this thread.
                    unsafe { pop(p) };
                }
                // SAFETY: Refreshing batch pool on this thread.
                pool = Some(unsafe { push() });
                batch = 0;
            }
        }
    }
    if df.view.broken && !df.broken_said {
        df.broken_said = true;
        error(
            "ring broken: a record didn't fit what was published",
            q.ctx_id as u64,
            q.blob_id,
        );
    }
    if let (Some((_, pop)), Some(p)) = (pool_hooks, pool.take()) {
        // SAFETY: `p` was returned by `pool_push` on this thread.
        unsafe { pop(p) };
    }
    done
}

fn predrain_pass(state: &ExecutorState, cursor: &mut usize, list: &mut Vec<Arc<Ring>>) -> u32 {
    list.clear();
    {
        let table = read_rwlock(&state.rings_lock);
        let len = table.drained_vec.len();
        if len != 0 {
            let start = *cursor % len;
            for k in 0..len {
                if list.len() >= MN_MAX_RINGS {
                    break;
                }
                let q = &table.drained_vec[(start + k) % len].1;
                if q.stopped.load(Ordering::Acquire)
                    || q.trap_waiting.load(Ordering::Acquire) != 0
                    || idle(q)
                {
                    continue;
                }
                list.push(Arc::clone(q));
            }
            *cursor = (start + 1) % len;
        }
    }
    let mut total: u32 = 0;
    for q in &*list {
        if !q.stopped.load(Ordering::Acquire)
            && q.trap_waiting.load(Ordering::Acquire) == 0
            && !idle(q)
        {
            if let Some(mut guard) = try_take(q) {
                if !q.stopped.load(Ordering::Acquire) {
                    total += predrain_one(state, q, &mut guard);
                }
                let_go(q, guard);
            }
        }
    }
    list.clear();
    total
}

fn predrain_loop(state: &'static ExecutorState) {
    // SAFETY: Setting QoS class on the current predrain thread is valid on macOS.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
    let mut cursor: usize = 0;
    let mut idle_since: u64 = 0;
    let mut list: Vec<Arc<Ring>> = Vec::with_capacity(16);
    loop {
        let stopping = {
            let mut pd = lock_mutex(&state.predrain_lock);
            while !pd.stop && !state.predrain_awake.load(Ordering::Acquire) {
                pd = wait_cv(&state.predrain_cv, pd);
            }
            pd.stop
        };
        if stopping {
            return;
        }
        let drained = predrain_pass(state, &mut cursor, &mut list);
        if drained != 0 {
            idle_since = 0;
            continue;
        }
        let now = now_ns();
        if idle_since == 0 {
            idle_since = now;
        }
        if now.wrapping_sub(idle_since) < 2_000_000 {
            std::thread::sleep(Duration::from_nanos(10_000));
            continue;
        }
        state.predrain_awake.store(false, Ordering::SeqCst);
        if predrain_pass(state, &mut cursor, &mut list) > 0 {
            state.predrain_awake.store(true, Ordering::Release);
            idle_since = 0;
            continue;
        }
        idle_since = 0;
    }
}

extern "C" fn predrain_shutdown_atexit() {
    predrain_shutdown(exec());
}

fn predrain_shutdown(state: &ExecutorState) {
    let handle = {
        let mut pd = lock_mutex(&state.predrain_lock);
        if pd.started {
            pd.started = false;
            state.predrain_active.store(false, Ordering::Relaxed);
            pd.stop = true;
            state.predrain_cv.notify_one();
            pd.thread.take()
        } else {
            None
        }
    };
    if let Some(h) = handle {
        let _ = h.join();
    }
}

pub fn trap(ctx_id: u32, ring_blob: u64) {
    let state = exec();
    if state.predrain_active.load(Ordering::Relaxed)
        && !state.predrain_awake.load(Ordering::Relaxed)
    {
        let _pd = lock_mutex(&state.predrain_lock);
        if !state.predrain_awake.load(Ordering::Relaxed) {
            state.predrain_awake.store(true, Ordering::Release);
            state.predrain_cv.notify_one();
        }
    }
    let r = {
        let table = read_rwlock(&state.rings_lock);
        table.find(ctx_id, ring_blob).filter(|r| r.drained).cloned()
    };
    let Some(r) = r else {
        error("trap for no ring", ctx_id as u64, ring_blob);
        return;
    };
    r.trap_waiting.fetch_add(1, Ordering::AcqRel);
    let guard = take(&r);
    r.trap_waiting.fetch_sub(1, Ordering::Release);
    let guard = drain(state, &r, guard);
    let_go(&r, guard);
}

// ---- Waiters & Notify Waiters ----

fn add_waiter(state: &ExecutorState, r: &Ring, seq: u64, ring_idx: u32, fence_id: u64) {
    let mut w = lock_mutex(&r.wake_lock);
    if w.waiters.len() == MAX_WAITERS {
        drop(w);
        state
            .callbacks
            .call_fence_done(r.ctx_id, ring_idx, fence_id);
        return;
    }
    w.waiters.push(Waiter {
        seq,
        fence_id,
        ring_idx,
    });
    r.nwaiters.store(w.waiters.len() as u32, Ordering::Relaxed);
    fence(Ordering::SeqCst); // nwaiters, then done_seq: pairs with run()'s fence
    complete_waiters(state, r, &mut w, false);
}

fn queue_head(ctx_id: u32, blob_id: u64) -> u64 {
    let p = blob(ctx_id, blob_id, 0, size_of::<AtomicU64>() as u64);
    if p.is_null() {
        return u64::MAX;
    }
    // SAFETY: `p` is the page-aligned start of an existing blob of at least 8 bytes.
    unsafe { (&*p.cast::<AtomicU64>()).load(Ordering::Acquire) }
}

fn complete_nwaiters(
    state: &ExecutorState,
    nwaiters: &mut Vec<NWaiter>,
    ctx_id: u32,
    blob_id: u64,
) {
    let mut i = 0;
    while i < nwaiters.len() {
        let w = &nwaiters[i];
        if w.ctx_id == ctx_id
            && (blob_id == 0 || (w.blob == blob_id && queue_head(ctx_id, blob_id) > w.arg))
        {
            state
                .callbacks
                .call_fence_done(w.ctx_id, w.ring_idx, w.fence_id);
            nwaiters.swap_remove(i);
        } else {
            i += 1;
        }
    }
}

pub fn notified(ctx_id: u32, blob_id: u64) {
    let state = exec();
    let mut nwaiters = lock_mutex(&state.nw_lock);
    complete_nwaiters(state, &mut nwaiters, ctx_id, blob_id);
}

fn add_nwaiter(
    state: &ExecutorState,
    ctx_id: u32,
    blob_id: u64,
    arg: u64,
    ring_idx: u32,
    fence_id: u64,
) {
    let mut nwaiters = lock_mutex(&state.nw_lock);
    let mut i = 0;
    while i < nwaiters.len() {
        let w = &nwaiters[i];
        if w.ctx_id == ctx_id && w.blob == blob_id {
            state
                .callbacks
                .call_fence_done(w.ctx_id, w.ring_idx, w.fence_id);
            nwaiters.swap_remove(i);
        } else {
            i += 1;
        }
    }
    if queue_head(ctx_id, blob_id) > arg || nwaiters.len() == MAX_NWAITERS {
        state.callbacks.call_fence_done(ctx_id, ring_idx, fence_id);
    } else {
        nwaiters.push(NWaiter {
            ctx_id,
            ring_idx,
            blob: blob_id,
            arg,
            fence_id,
        });
    }
}

// ---- Dxmt Callbacks ----

unsafe extern "C" fn context_create(_ctx: *mut c_void, ctx_id: u32) {
    exec().async_failures.store(0, Ordering::SeqCst);
    eprintln!("mn-executor: context {ctx_id}");
}

unsafe extern "C" fn context_destroy(_ctx: *mut c_void, ctx_id: u32) {
    let state = exec();
    let to_stop: Vec<Arc<Ring>> = {
        let table = read_rwlock(&state.rings_lock);
        table
            .rings
            .iter()
            .filter(|r| r.ctx_id == ctx_id)
            .cloned()
            .collect()
    };
    for r in &to_stop {
        stop(state, r);
    }
    notified(ctx_id, 0);
    if let Some(ctx_end) = state.callbacks.load_context_end() {
        // SAFETY: All rings of `ctx_id` have stopped.
        unsafe { ctx_end(ctx_id) };
    }
    eprintln!("mn-executor: context {ctx_id} gone");
}

unsafe extern "C" fn blob_created(
    _ctx: *mut c_void,
    ctx_id: u32,
    blob_id: u64,
    ptr: *mut c_void,
    size: u64,
) {
    let state = exec();
    let shard = state.shard(ctx_id, blob_id);
    let b = Box::into_raw(Box::new(Blob {
        ctx_id,
        blob_id,
        ptr: ptr.cast::<u8>(),
        size,
        refs: AtomicI32::new(1),
    }));
    let mut table = write_rwlock(&shard.lock);
    if !table.insert(b) {
        drop(table);
        // SAFETY: `b` was not inserted into the shard table, so we still own it uniquely.
        unsafe {
            drop(Box::from_raw(b));
        }
        error("no memory to track a blob", ctx_id as u64, blob_id);
    }
}

unsafe extern "C" fn blob_destroyed(
    _ctx: *mut c_void,
    ctx_id: u32,
    blob_id: u64,
    ptr: *mut c_void,
    size: u64,
) {
    let state = exec();
    let r = {
        let table = read_rwlock(&state.rings_lock);
        table.find(ctx_id, blob_id).cloned()
    };
    if let Some(r) = r {
        stop(state, &r);
    }
    let shard = state.shard(ctx_id, blob_id);
    let removed = {
        let mut table = write_rwlock(&shard.lock);
        table.remove(ctx_id, blob_id)
    };
    if let Some(b) = removed {
        // SAFETY: Releases the table's initial reference; unmaps when refcount reaches 0.
        unsafe { blob_release(b.cast::<c_void>()) };
    } else {
        // SAFETY: Blob was never tracked in the table; unmap the host mapping directly.
        unsafe {
            libc::munmap(ptr, size as usize);
        }
    }
}

unsafe extern "C" fn submit(_ctx: *mut c_void, ctx_id: u32, cmd: *const c_void, len: u32) {
    let state = exec();
    {
        let mut wp = lock_mutex(&state.wait_pending);
        wp.wait_ring = None;
        wp.notify_wait = None;
    }
    if (len as usize) < size_of::<MnCtrl>() || cmd.is_null() {
        error("short control message", ctx_id as u64, len as u64);
        return;
    }
    // SAFETY: Checked `len >= size_of::<MnCtrl>()` and non-null `cmd`.
    let c = unsafe { ptr::read_unaligned(cmd.cast::<MnCtrl>()) };
    let r = if c.msg_type == MN_CTRL_RING_ATTACH || c.msg_type == MN_CTRL_PEEK {
        None
    } else {
        let table = read_rwlock(&state.rings_lock);
        table.find(ctx_id, c.ring_blob).cloned()
    };
    match c.msg_type {
        MN_CTRL_RING_ATTACH => attach(state, ctx_id, c.ring_blob, c.arg == 1),
        MN_CTRL_RING_DETACH => {
            if let Some(r) = r {
                stop(state, &r);
            }
        }
        MN_CTRL_WAKE => {
            if let Some(r) = r {
                wake(&r);
            } else {
                error("wake: no such ring", ctx_id as u64, c.ring_blob);
            }
        }
        MN_CTRL_WAIT => {
            if let Some(r) = r {
                {
                    let mut wp = lock_mutex(&state.wait_pending);
                    wp.wait_ring = Some(Arc::clone(&r));
                    wp.wait_seq = c.arg;
                }
                wake(&r);
            } else {
                error("wait: no such ring", ctx_id as u64, c.ring_blob);
            }
        }
        MN_CTRL_NOTIFY_WAIT => {
            let mut wp = lock_mutex(&state.wait_pending);
            wp.notify_wait = Some((c.ring_blob, c.arg));
        }
        MN_CTRL_PEEK => {
            let p = blob(ctx_id, c.ring_blob, c.arg, size_of::<u64>() as u64);
            if p.is_null() {
                error("peek outside a blob", ctx_id as u64, c.ring_blob);
                return;
            }
            // SAFETY: `blob()` verified `p` spans at least 8 bytes inside a mapped blob.
            unsafe {
                let val = ptr::read_unaligned(p.cast::<u64>());
                if val == MN_PROBE_MAGIC {
                    ptr::write_unaligned(p.cast::<u64>(), MN_PROBE_MAGIC + 1);
                }
            }
        }
        _ => error("unknown control message", ctx_id as u64, c.msg_type as u64),
    }
}

unsafe extern "C" fn dxmt_fence(_ctx: *mut c_void, ctx_id: u32, ring_idx: u32, fence_id: u64) {
    let state = exec();
    let (r, seq, nw) = {
        let mut wp = lock_mutex(&state.wait_pending);
        (wp.wait_ring.take(), wp.wait_seq, wp.notify_wait.take())
    };
    if let Some((blob_id, arg)) = nw {
        add_nwaiter(state, ctx_id, blob_id, arg, ring_idx, fence_id);
        return;
    }
    if let Some(r) = r {
        if r.ctx_id == ctx_id {
            add_waiter(state, &r, seq, ring_idx, fence_id);
            return;
        }
    }
    state.callbacks.call_fence_done(ctx_id, ring_idx, fence_id);
}

static DXMT_OPS: MnDxmtOps = MnDxmtOps {
    ctx: ptr::null_mut(),
    context_create: Some(context_create),
    context_destroy: Some(context_destroy),
    blob_created: Some(blob_created),
    blob_destroyed: Some(blob_destroyed),
    submit: Some(submit),
    fence: Some(dxmt_fence),
};

// ---- Snapshot, Passed, Async Failures, Start ----

/// # Safety
/// `marks` must point to at least `cap` writable `MnMark` elements (or be null when `cap == 0`).
pub unsafe fn snapshot(ctx_id: u32, except: *mut c_void, marks: *mut MnMark, cap: usize) -> usize {
    if cap == 0 || marks.is_null() {
        return 0;
    }
    let state = exec();
    let table = read_rwlock(&state.rings_lock);
    let mut n = 0usize;
    for r in &table.rings {
        if n >= cap {
            break;
        }
        if r.ctx_id == ctx_id && r.state_ptr() != except {
            let pos = r.hdr().head.load(Ordering::Acquire);
            // SAFETY: `n < cap` and caller guarantees `marks` holds `cap` elements.
            unsafe {
                *marks.add(n) = MnMark {
                    ring: r.state_ptr(),
                    pos,
                    serial: r.serial,
                };
            }
            n += 1;
        }
    }
    n
}

/// # Safety
/// `marks` must point to at least `n` readable `MnMark` elements (or be null when `n == 0`).
pub unsafe fn passed(ctx_id: u32, marks: *const MnMark, n: usize) -> bool {
    if n == 0 || marks.is_null() {
        return true;
    }
    let state = exec();
    let table = read_rwlock(&state.rings_lock);
    for i in 0..n {
        // SAFETY: `i < n` and caller guarantees `marks` holds `n` elements.
        let m = unsafe { *marks.add(i) };
        for r in &table.rings {
            if r.state_ptr() == m.ring && r.serial == m.serial && r.ctx_id == ctx_id {
                if r.finished.load(Ordering::Acquire) < m.pos {
                    return false;
                }
                break;
            }
        }
    }
    true
}

pub fn async_failures() -> u64 {
    exec().async_failures.load(Ordering::SeqCst)
}

/// # Safety
/// `handler`, `hooks` (if non-null), `dxmt_set_ops`, and `dxmt_fence_done` must be valid function /
/// hook pointers for the lifetime of the executor.
pub unsafe fn start_with_dxmt(
    handler: Option<MnOpFn>,
    hooks: *const MnExecutorHooks,
    dxmt_set_ops: DxmtSetOpsFn,
    dxmt_fence_done: DxmtFenceDoneFn,
) {
    let state = exec();
    predrain_shutdown(state);

    let spin_env = std::env::var("MN_EXECUTOR_SPIN_US").ok();
    state
        .spin_ns
        .store(spin_ns_from_str(spin_env.as_deref()), Ordering::Relaxed);
    state.async_failures.store(0, Ordering::SeqCst);
    {
        let mut wp = lock_mutex(&state.wait_pending);
        wp.wait_ring = None;
        wp.wait_seq = 0;
        wp.notify_wait = None;
    }
    lock_mutex(&state.nw_lock).clear();

    // SAFETY: Caller guarantees `hooks` is null or points to a valid `MnExecutorHooks`.
    let hooks_ref = if hooks.is_null() {
        None
    } else {
        Some(unsafe { &*hooks })
    };
    state.callbacks.set(handler, hooks_ref, dxmt_fence_done);
    // SAFETY: `DXMT_OPS` is `'static` and valid for the process lifetime.
    unsafe {
        dxmt_set_ops(&raw const DXMT_OPS);
    }

    let pd = std::env::var("MN_EXECUTOR_PREDRAIN").ok();
    if pd.as_deref() == Some("0") {
        return;
    }
    let mut pd_guard = lock_mutex(&state.predrain_lock);
    if !pd_guard.started {
        pd_guard.stop = false;
        state.predrain_awake.store(false, Ordering::Relaxed);
        if let Ok(handle) = std::thread::Builder::new().spawn(move || predrain_loop(exec())) {
            pd_guard.thread = Some(handle);
            pd_guard.started = true;
            state.predrain_active.store(true, Ordering::Release);
            if !state
                .predrain_atexit_registered
                .swap(true, Ordering::Relaxed)
            {
                // SAFETY: `predrain_shutdown_atexit` is a valid `extern "C" fn()`.
                unsafe {
                    libc::atexit(predrain_shutdown_atexit);
                }
            }
        }
    }
}

// ---- C ABI Exports (only when `feature = "executor"` and `not(test)`) ----

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
/// # Safety
/// C ABI entrypoint; `hooks` must be null or point to a valid `MnExecutorHooks`.
pub unsafe extern "C" fn mn_executor_start(handler: Option<MnOpFn>, hooks: *const MnExecutorHooks) {
    // SAFETY: Delegates to `start_with_dxmt` with libkrun's `mn_dxmt_*` functions.
    unsafe {
        start_with_dxmt(handler, hooks, mn_dxmt_set_ops, mn_dxmt_fence_done);
    }
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
/// # Safety
/// C ABI entrypoint; `value` must be null or a NUL-terminated C string.
pub unsafe extern "C" fn mn_executor_spin_ns(value: *const c_char) -> u64 {
    if value.is_null() {
        return MN_EXECUTOR_SPIN_DEFAULT_NS;
    }
    // SAFETY: Caller guarantees `value` is a valid NUL-terminated C string.
    let cstr = unsafe { CStr::from_ptr(value) };
    match cstr.to_str() {
        Ok(s) => spin_ns_from_str(Some(s)),
        Err(_) => {
            let lossy = cstr.to_string_lossy();
            eprintln!(
                "mn-executor: MN_EXECUTOR_SPIN_US={lossy} isn't 0 to 2000, {} us instead",
                MN_EXECUTOR_SPIN_DEFAULT_NS / 1000
            );
            MN_EXECUTOR_SPIN_DEFAULT_NS
        }
    }
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
/// # Safety
/// C ABI entrypoint; `marks` must point to at least `cap` writable `MnMark` values.
pub unsafe extern "C" fn mn_executor_snapshot(
    ctx_id: u32,
    except: *mut c_void,
    marks: *mut MnMark,
    cap: usize,
) -> usize {
    // SAFETY: Caller guarantees `marks` validity for `cap` elements.
    unsafe { snapshot(ctx_id, except, marks, cap) }
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
/// # Safety
/// C ABI entrypoint; `marks` must point to at least `n` readable `MnMark` values.
pub unsafe extern "C" fn mn_executor_passed(ctx_id: u32, marks: *const MnMark, n: usize) -> c_int {
    // SAFETY: Caller guarantees `marks` validity for `n` elements.
    c_int::from(unsafe { passed(ctx_id, marks, n) })
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
pub extern "C" fn mn_executor_blob(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
) -> *mut c_void {
    blob(ctx_id, blob_id, offset, len)
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
/// # Safety
/// C ABI entrypoint; `hold` must be valid to write a `*mut c_void`.
pub unsafe extern "C" fn mn_executor_blob_hold(
    ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: Caller guarantees `hold` is writable.
    unsafe { blob_hold(ctx_id, blob_id, offset, len, hold) }
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
/// # Safety
/// C ABI entrypoint; `hold` must be a handle returned by `mn_executor_blob_hold`.
pub unsafe extern "C" fn mn_executor_blob_release(hold: *mut c_void) {
    // SAFETY: Caller guarantees `hold` is a live handle.
    unsafe { blob_release(hold) };
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
pub extern "C" fn mn_executor_trap(ctx_id: u32, ring_blob: u64, _opaque: *mut c_void) {
    trap(ctx_id, ring_blob);
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
pub extern "C" fn mn_executor_notified(ctx_id: u32, blob_id: u64) {
    notified(ctx_id, blob_id);
}

#[cfg(all(feature = "executor", not(test)))]
#[unsafe(no_mangle)]
pub extern "C" fn mn_executor_async_failures() -> u64 {
    async_failures()
}

// Keep unused CStr import quiet when `not(all(feature = "executor", not(test)))`
#[cfg(not(all(feature = "executor", not(test))))]
const _: Option<&CStr> = None;

#[cfg(not(all(feature = "executor", not(test))))]
const _: Option<*const c_char> = None;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ffi::CString;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) fn test_lock() -> MutexGuard<'static, ()> {
        lock_mutex(&TEST_LOCK)
    }

    // Mock dxmt state shared by executor tests (serialized by `TEST_LOCK`).
    static MOCK_OPS: AtomicPtr<MnDxmtOps> = AtomicPtr::new(ptr::null_mut());
    static FENCES_DONE: AtomicI32 = AtomicI32::new(0);
    static LAST_FENCE: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" fn mock_set_ops(o: *const MnDxmtOps) {
        MOCK_OPS.store(o.cast_mut(), Ordering::SeqCst);
    }

    unsafe extern "C" fn mock_fence_done(_ctx_id: u32, _ring_idx: u32, fence_id: u64) {
        LAST_FENCE.store(fence_id, Ordering::SeqCst);
        FENCES_DONE.fetch_add(1, Ordering::SeqCst);
    }

    fn ops() -> &'static MnDxmtOps {
        let p = MOCK_OPS.load(Ordering::SeqCst);
        assert!(!p.is_null());
        // SAFETY: `MOCK_OPS` points to static `DXMT_OPS`.
        unsafe { &*p }
    }

    fn new_blob_sized(ctx_id: u32, blob_id: u64, size: usize) -> *mut c_void {
        // SAFETY: Anonymous shared mapping used as a simulated guest blob.
        let p = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_SHARED,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        let o = ops();
        // SAFETY: `blob_created` registers the mmap'd region with the executor.
        unsafe {
            o.blob_created.unwrap()(o.ctx, ctx_id, blob_id, p, size as u64);
        }
        p
    }

    fn new_blob(ctx_id: u32, blob_id: u64) -> *mut c_void {
        new_blob_sized(ctx_id, blob_id, 16384)
    }

    fn ctrl(ctx_id: u32, msg_type: u32, blob_id: u64, arg: u64) {
        let c = MnCtrl {
            msg_type,
            reserved: 0,
            ring_blob: blob_id,
            arg,
        };
        let o = ops();
        // SAFETY: `c` is a valid `MnCtrl` of `size_of::<MnCtrl>()` bytes.
        unsafe {
            o.submit.unwrap()(
                o.ctx,
                ctx_id,
                (&raw const c).cast::<c_void>(),
                size_of::<MnCtrl>() as u32,
            );
        }
    }

    fn mapped(p: *mut c_void) -> bool {
        // SAFETY: Probing whether `p` is still mapped using `msync`.
        unsafe { libc::msync(p, 16384, libc::MS_ASYNC) == 0 }
    }

    struct GuestRing {
        ctx: u32,
        blob_id: u64,
        head: u64,
        seq: u64,
        v: MnRingView,
    }

    // SAFETY: Tests synchronize access to each `GuestRing` per thread.
    unsafe impl Send for GuestRing {}

    impl GuestRing {
        fn attach(ctx: u32, blob_id: u64, drained: bool) -> Self {
            let p = new_blob_sized(ctx, blob_id, MN_RING_BLOB_BYTES);
            // SAFETY: `p` is a valid `MN_RING_BLOB_BYTES` mapping.
            let v = unsafe { MnRingView::init(p.cast::<u8>()) };
            ctrl(ctx, MN_CTRL_RING_ATTACH, blob_id, u64::from(drained));
            assert_eq!(v.hdr().reply_len.load(Ordering::Acquire), MN_ATTACHED);
            Self {
                ctx,
                blob_id,
                head: 0,
                seq: 0,
                v,
            }
        }

        fn send_op(&mut self, op: u32) {
            let r = self.v.reserve(&mut self.head, 0).unwrap();
            self.seq += 1;
            // SAFETY: `r` points to reserved ring record space.
            unsafe {
                (*r).op = op;
                (*r).len = 0;
                (*r).seq = self.seq;
            }
            let ctx = self.ctx;
            let blob_id = self.blob_id;
            self.v
                .publish(self.head, Some(|| ctrl(ctx, MN_CTRL_WAKE, blob_id, 0)));
        }

        fn send_u64(&mut self, op_flags: u32, val: u64) {
            let r = self.v.reserve(&mut self.head, 8).unwrap();
            self.seq += 1;
            // SAFETY: `r` has 8 payload bytes reserved immediately after `MnRec`.
            unsafe {
                (*r).op = op_flags;
                (*r).seq = self.seq;
                ptr::copy_nonoverlapping((&raw const val).cast::<u8>(), r.add(1).cast::<u8>(), 8);
            }
            self.v.publish::<fn()>(self.head, None);
        }

        fn done_seq(&self) -> u64 {
            self.v.hdr().done_seq.load(Ordering::Acquire)
        }
    }

    // ---- executor-test.c port ----

    const OP_BLOCK: u32 = 0x300;
    const OP_LOG: u32 = 0x301;

    static GATE: AtomicBool = AtomicBool::new(false);
    static PROGRESSED: AtomicI32 = AtomicI32::new(0);
    static ENDED: AtomicI32 = AtomicI32::new(0);
    static RINGS_ENDED: AtomicI32 = AtomicI32::new(0);
    static SUBMITS_SEEN: AtomicI32 = AtomicI32::new(0);
    static LOG_LOCK: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

    unsafe extern "C" fn blocker_handler(
        _ctx_id: u32,
        _ring_state: *mut c_void,
        op: u32,
        p: *const c_void,
        len: u32,
        _reply: *mut c_void,
        _cap: u32,
        _reply_len: *mut u32,
    ) -> i32 {
        while op == OP_BLOCK && !GATE.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_micros(100));
        }
        if (op & MN_REC_SUBMIT) != 0 {
            SUBMITS_SEEN.fetch_add(1, Ordering::Relaxed);
        }
        if op == OP_LOG && len == 8 {
            // SAFETY: `p` holds 8 bytes for `OP_LOG`.
            let v = unsafe { ptr::read_unaligned(p.cast::<u64>()) };
            lock_mutex(&LOG_LOCK).push((v, current_tid()));
        }
        0
    }

    unsafe extern "C" fn on_progress(_ctx_id: u32, _ring_state: *mut c_void) {
        PROGRESSED.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn on_ring_end(_ctx_id: u32, _ring_state: *mut c_void) {
        RINGS_ENDED.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn on_end(ctx_id: u32) {
        let mut m = [MnMark {
            ring: ptr::null_mut(),
            pos: 0,
            serial: 0,
        }; 4];
        // SAFETY: `m` has capacity 4.
        assert_eq!(
            unsafe { snapshot(ctx_id, ptr::null_mut(), m.as_mut_ptr(), 4) },
            0
        );
        ENDED.store(ctx_id as i32, Ordering::SeqCst);
    }

    #[test]
    fn executor_test_suite() {
        let _lock = lock_mutex(&TEST_LOCK);

        assert_eq!(spin_ns_from_str(Some("200")), 200_000);
        assert_eq!(spin_ns_from_str(Some("0")), 0);
        assert_eq!(spin_ns_from_str(None), MN_EXECUTOR_SPIN_DEFAULT_NS);
        assert_eq!(spin_ns_from_str(Some("-5")), MN_EXECUTOR_SPIN_DEFAULT_NS);
        assert_eq!(spin_ns_from_str(Some("abc")), MN_EXECUTOR_SPIN_DEFAULT_NS);
        assert_eq!(spin_ns_from_str(Some("2001")), MN_EXECUTOR_SPIN_DEFAULT_NS);

        GATE.store(false, Ordering::SeqCst);
        PROGRESSED.store(0, Ordering::SeqCst);
        ENDED.store(0, Ordering::SeqCst);
        RINGS_ENDED.store(0, Ordering::SeqCst);
        SUBMITS_SEEN.store(0, Ordering::SeqCst);
        lock_mutex(&LOG_LOCK).clear();
        FENCES_DONE.store(0, Ordering::SeqCst);
        LAST_FENCE.store(0, Ordering::SeqCst);

        std::env::set_var("MN_EXECUTOR_SPIN_US", "2000");
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        let hooks = MnExecutorHooks {
            progress: Some(on_progress),
            context_end: Some(on_end),
            ring_end: Some(on_ring_end),
            ..Default::default()
        };
        // SAFETY: Valid test handler, hooks, and mock callbacks.
        unsafe {
            start_with_dxmt(
                Some(blocker_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 1);
        }

        // freed
        let p = new_blob(1, 7);
        assert_eq!(blob(1, 7, 0, 16), p);
        // SAFETY: Destroying blob 7.
        unsafe { ops().blob_destroyed.unwrap()(ops().ctx, 1, 7, p, 16384) };
        assert!(!mapped(p));
        assert!(blob(1, 7, 0, 16).is_null());

        // held
        let p = new_blob(1, 8);
        let mut hold1 = ptr::null_mut();
        let mut hold2 = ptr::null_mut();
        // SAFETY: Testing blob_hold and out-of-range check.
        unsafe {
            assert_eq!(
                blob_hold(1, 8, 16, 32, &raw mut hold1),
                p.cast::<u8>().add(16).cast()
            );
            assert_eq!(blob_hold(1, 8, 0, 16384, &raw mut hold2), p);
            let sentinel = hold2;
            assert!(blob_hold(1, 8, 16380, 8, &raw mut hold2).is_null());
            assert_eq!(hold2, sentinel);
            ops().blob_destroyed.unwrap()(ops().ctx, 1, 8, p, 16384);
            assert!(mapped(p));
            assert!(blob(1, 8, 0, 16).is_null());
            blob_release(hold1);
            assert!(mapped(p));
            blob_release(hold2);
            assert!(!mapped(p));
        }

        // unrelated + marks
        let mut a = GuestRing::attach(1, 20, false);
        let mut b = GuestRing::attach(1, 21, false);
        b.send_op(OP_BLOCK);
        a.send_op(MN_OP_NOP + 0x400);
        std::thread::sleep(Duration::from_millis(20));
        let u = new_blob(1, 40) as usize;
        let destroyed = Arc::new(AtomicBool::new(false));
        let destroyed_c = Arc::clone(&destroyed);
        let t = std::thread::spawn(move || {
            let o = ops();
            // SAFETY: Destroys blob 40 while ring b is blocked.
            unsafe { o.blob_destroyed.unwrap()(o.ctx, 1, 40, u as *mut c_void, 16384) };
            destroyed_c.store(true, Ordering::SeqCst);
        });
        for _ in 0..100 {
            if destroyed.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let unrelated = destroyed.load(Ordering::SeqCst) && !mapped(u as *mut c_void);
        if !unrelated {
            GATE.store(true, Ordering::Release);
        }
        t.join().unwrap();
        assert!(unrelated);

        let mut m = [MnMark {
            ring: ptr::null_mut(),
            pos: 0,
            serial: 0,
        }; 4];
        // SAFETY: `m` holds 4 elements.
        let n = unsafe { snapshot(1, ptr::null_mut(), m.as_mut_ptr(), 4) };
        assert_eq!(n, 2);
        // SAFETY: `m` has `n` valid marks.
        assert!(!unsafe { passed(1, m.as_ptr(), n) });
        GATE.store(true, Ordering::Release);
        for _ in 0..1000 {
            // SAFETY: `m` has `n` valid marks.
            if unsafe { passed(1, m.as_ptr(), n) } {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // SAFETY: `m` has `n` valid marks.
        assert!(unsafe { passed(1, m.as_ptr(), n) });
        // SAFETY: `m[2..4]` has capacity 2.
        assert_eq!(
            unsafe { snapshot(1, m[0].ring, m.as_mut_ptr().add(2), 2) },
            1
        );

        // spin
        std::thread::sleep(Duration::from_millis(20));
        assert!(PROGRESSED.load(Ordering::Relaxed) >= 2);
        let parked = PROGRESSED.load(Ordering::Relaxed);
        for _ in 0..10 {
            a.send_op(MN_OP_NOP + 0x400);
            std::thread::sleep(Duration::from_micros(500));
        }
        std::thread::sleep(Duration::from_millis(20));
        assert!(PROGRESSED.load(Ordering::Relaxed) - parked <= 3);

        // notify
        let head_ptr = new_blob_sized(1, 30, 16384).cast::<AtomicU64>();
        let before = FENCES_DONE.load(Ordering::SeqCst);
        ctrl(1, MN_CTRL_NOTIFY_WAIT, 30, 0);
        // SAFETY: Mock fence submission.
        unsafe { ops().fence.unwrap()(ops().ctx, 1, 3, 77) };
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before);
        // SAFETY: `head_ptr` points to the page-aligned start of blob 30.
        unsafe { (*head_ptr).store(1, Ordering::Release) };
        notified(1, 30);
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before + 1);
        assert_eq!(LAST_FENCE.load(Ordering::SeqCst), 77);
        ctrl(1, MN_CTRL_NOTIFY_WAIT, 30, 0);
        // SAFETY: Mock fence submission.
        unsafe { ops().fence.unwrap()(ops().ctx, 1, 3, 78) };
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before + 2);
        assert_eq!(LAST_FENCE.load(Ordering::SeqCst), 78);

        ctrl(1, MN_CTRL_NOTIFY_WAIT, 30, 1);
        // SAFETY: Mock fence submission.
        unsafe { ops().fence.unwrap()(ops().ctx, 1, 3, 79) };
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before + 2);
        ctrl(1, MN_CTRL_NOTIFY_WAIT, 30, 1);
        // SAFETY: Mock fence submission.
        unsafe { ops().fence.unwrap()(ops().ctx, 1, 3, 80) };
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before + 3);
        assert_eq!(LAST_FENCE.load(Ordering::SeqCst), 79);
        // SAFETY: `head_ptr` points to blob 30.
        unsafe { (*head_ptr).store(2, Ordering::Release) };
        notified(1, 30);
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before + 4);
        assert_eq!(LAST_FENCE.load(Ordering::SeqCst), 80);

        // hooks on context 1
        // SAFETY: Destroys context 1 and verifies hooks.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 1);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                1,
                20,
                a.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                1,
                21,
                b.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            ops().blob_destroyed.unwrap()(ops().ctx, 1, 30, head_ptr.cast(), 16384);
        }
        assert_eq!(ENDED.load(Ordering::SeqCst), 1);
        assert_eq!(RINGS_ENDED.load(Ordering::SeqCst), 2);

        // drain cases on context 2
        lock_mutex(&LOG_LOCK).clear();
        // SAFETY: Creates context 2.
        unsafe { ops().context_create.unwrap()(ops().ctx, 2) };
        let mut da = GuestRing::attach(2, 50, true);
        let mut db = GuestRing::attach(2, 51, true);
        for i in 1..=100u64 {
            da.send_u64(OP_LOG, i);
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(lock_mutex(&LOG_LOCK).len(), 0);
        assert_eq!(da.done_seq(), 0);

        let self_tid = current_tid();
        trap(2, da.blob_id);
        {
            let log = lock_mutex(&LOG_LOCK);
            assert_eq!(log.len(), 100);
            assert_eq!(da.done_seq(), 100);
            assert_eq!(da.v.hdr().tail.load(Ordering::Acquire), da.head);
            for (idx, &(v, tid)) in log.iter().enumerate() {
                assert_eq!(v, (idx + 1) as u64);
                assert_eq!(tid, self_tid);
            }
        }
        lock_mutex(&LOG_LOCK).clear();

        for i in 1..=100u64 {
            da.send_u64(OP_LOG, i);
        }
        db.send_u64(OP_LOG | MN_REC_SUBMIT | MN_REC_SYNC, 1000);
        trap(2, db.blob_id);
        {
            let log = lock_mutex(&LOG_LOCK);
            assert_eq!(log.len(), 101);
            assert_eq!(log[100].0, 1000);
            assert_eq!(da.done_seq(), da.seq);
            assert_eq!(db.done_seq(), db.seq);
            for i in 0..100 {
                assert_eq!(log[i].0, (i + 1) as u64);
            }
        }
        assert_eq!(SUBMITS_SEEN.load(Ordering::Relaxed), 0);
        trap(2, 999);
        trap(2, da.blob_id);

        let da_arc = Arc::new(Mutex::new(da));
        let db_arc = Arc::new(Mutex::new(db));
        for submit_flag in [false, true] {
            let da_c = Arc::clone(&da_arc);
            let db_c = Arc::clone(&db_arc);
            let run_trapper = |g_arc: Arc<Mutex<GuestRing>>| {
                std::thread::spawn(move || {
                    let mut g = lock_mutex(&g_arc);
                    for _ in 0..2000 {
                        g.send_u64(OP_LOG, 1);
                        g.send_u64(
                            if submit_flag {
                                OP_LOG | MN_REC_SUBMIT | MN_REC_SYNC
                            } else {
                                OP_LOG | MN_REC_SYNC
                            },
                            2,
                        );
                        trap(2, g.blob_id);
                        assert_eq!(g.done_seq(), g.seq);
                    }
                })
            };
            let t1 = run_trapper(da_c);
            let t2 = run_trapper(db_c);
            t1.join().unwrap();
            t2.join().unwrap();
        }

        // SAFETY: Destroys context 2 and cleans up blobs.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 2);
            let da_g = lock_mutex(&da_arc);
            let db_g = lock_mutex(&db_arc);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                2,
                50,
                da_g.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                2,
                51,
                db_g.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
        }
        assert_eq!(ENDED.load(Ordering::SeqCst), 2);
        assert_eq!(RINGS_ENDED.load(Ordering::SeqCst), 4);

        // Also exercise CString conversion helper compatibility.
        let _ = CString::new("200").unwrap();
    }

    // ---- executor-queue-test.c port ----

    const OP_WORK: u32 = 0x400;
    const OP_QUEUE_EXEC: u32 = 0x401;
    const OP_NONQUEUE_SUB: u32 = 0x402;
    const OP_NO_DRAIN_QOP: u32 = 0x403;
    const OP_PRESENT_QOP: u32 = 0x404;

    thread_local! {
        static TLS_POOL_DEPTH: Cell<i32> = const { Cell::new(0) };
        static TLS_POOL_PUSHES: Cell<u32> = const { Cell::new(0) };
        static TLS_POOL_POPS: Cell<u32> = const { Cell::new(0) };
        static TLS_WORKER_ID: Cell<i32> = const { Cell::new(0) };
    }

    unsafe extern "C" fn test_pool_push() -> *mut c_void {
        let d = TLS_POOL_DEPTH.with(|c| {
            let next = c.get() + 1;
            c.set(next);
            next
        });
        TLS_POOL_PUSHES.with(|c| c.set(c.get() + 1));
        d as usize as *mut c_void
    }

    unsafe extern "C" fn test_pool_pop(p: *mut c_void) {
        let d = TLS_POOL_DEPTH.with(|c| c.get());
        assert_eq!(p as usize as i32, d);
        assert!(d > 0);
        TLS_POOL_DEPTH.with(|c| c.set(d - 1));
        TLS_POOL_POPS.with(|c| c.set(c.get() + 1));
    }

    unsafe extern "C" fn test_is_queue_op(op: u32) -> c_int {
        c_int::from(op == OP_QUEUE_EXEC || op == OP_NO_DRAIN_QOP || op == OP_PRESENT_QOP)
    }

    unsafe extern "C" fn test_needs_drain_others(op: u32) -> c_int {
        if op == OP_NO_DRAIN_QOP {
            0
        } else {
            1
        }
    }

    static ACTIVE_QOPS: AtomicI32 = AtomicI32::new(0);
    static A_DONE: AtomicI32 = AtomicI32::new(0);
    static ND_DONE: AtomicI32 = AtomicI32::new(0);
    static PRES_DONE: AtomicI32 = AtomicI32::new(0);
    static WORK99_DONE: AtomicI32 = AtomicI32::new(0);
    static Q30_DONE: AtomicI32 = AtomicI32::new(0);
    static WORK98_DONE: AtomicI32 = AtomicI32::new(0);
    static PRES21_DONE: AtomicI32 = AtomicI32::new(0);
    static NEXT_WORKER_ID: AtomicI32 = AtomicI32::new(0);
    static WORK99_WID: AtomicI32 = AtomicI32::new(0);
    static Q30_WID: AtomicI32 = AtomicI32::new(0);
    static WORK98_WID: AtomicI32 = AtomicI32::new(0);
    static PRES21_WID: AtomicI32 = AtomicI32::new(0);
    static A_END_NS: AtomicU64 = AtomicU64::new(0);
    static C_START_NS: AtomicU64 = AtomicU64::new(0);
    static STRESS_ACTIVE_QOPS: AtomicI32 = AtomicI32::new(0);
    static NONQUEUE_COUNT: AtomicU64 = AtomicU64::new(0);
    static QUEUE_COUNT: AtomicU64 = AtomicU64::new(0);
    static NODRAIN_COUNT: AtomicU64 = AtomicU64::new(0);
    static WORK_COUNT: AtomicU64 = AtomicU64::new(0);
    static PREDRAIN_WORK_COUNT: AtomicI32 = AtomicI32::new(0);
    static PREDRAIN_QOP_DONE: AtomicI32 = AtomicI32::new(0);
    static PREDRAIN_PRES_DONE: AtomicI32 = AtomicI32::new(0);

    #[derive(Default)]
    struct GateFlags {
        a_entered: bool,
        a_release: bool,
        nd_entered: bool,
        nd_release: bool,
        pres_entered: bool,
        pres_release: bool,
    }

    static GATE_MU: Mutex<GateFlags> = Mutex::new(GateFlags {
        a_entered: false,
        a_release: false,
        nd_entered: false,
        nd_release: false,
        pres_entered: false,
        pres_release: false,
    });
    static GATE_CV: Condvar = Condvar::new();

    unsafe extern "C" fn queue_test_handler(
        ctx_id: u32,
        _ring_state: *mut c_void,
        op: u32,
        p: *const c_void,
        len: u32,
        _reply: *mut c_void,
        _cap: u32,
        _reply_len: *mut u32,
    ) -> i32 {
        assert!(TLS_POOL_DEPTH.with(|c| c.get()) >= 1);
        let mut tag: u64 = 0;
        if len == 8 {
            // SAFETY: `p` holds 8 bytes when `len == 8`.
            tag = unsafe { ptr::read_unaligned(p.cast::<u64>()) };
        }
        match op {
            OP_WORK => {
                let wid = TLS_WORKER_ID.with(|c| c.get());
                if ctx_id == 1 && tag == 99 {
                    WORK99_WID.store(wid, Ordering::Release);
                    WORK99_DONE.store(1, Ordering::Release);
                } else if ctx_id == 1 && tag == 98 {
                    WORK98_WID.store(wid, Ordering::Release);
                    WORK98_DONE.store(1, Ordering::Release);
                } else if ctx_id == 3 {
                    PREDRAIN_WORK_COUNT.fetch_add(1, Ordering::Release);
                }
                WORK_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            OP_NONQUEUE_SUB => {
                NONQUEUE_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            OP_PRESENT_QOP => {
                let wid = TLS_WORKER_ID.with(|c| c.get());
                if ctx_id == 1 && tag == 20 {
                    let mut g = lock_mutex(&GATE_MU);
                    g.pres_entered = true;
                    GATE_CV.notify_all();
                    while !g.pres_release {
                        g = wait_cv(&GATE_CV, g);
                    }
                    drop(g);
                    PRES_DONE.store(1, Ordering::Release);
                } else if ctx_id == 1 && tag == 21 {
                    PRES21_WID.store(wid, Ordering::Release);
                    PRES21_DONE.store(1, Ordering::Release);
                } else if ctx_id == 3 {
                    PREDRAIN_PRES_DONE.store(1, Ordering::Release);
                }
            }
            OP_NO_DRAIN_QOP => {
                if ctx_id == 1 && tag == 10 {
                    let mut g = lock_mutex(&GATE_MU);
                    g.nd_entered = true;
                    GATE_CV.notify_all();
                    while !g.nd_release {
                        g = wait_cv(&GATE_CV, g);
                    }
                    drop(g);
                    ND_DONE.store(1, Ordering::Release);
                }
                NODRAIN_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            OP_QUEUE_EXEC => {
                let prev = ACTIVE_QOPS.fetch_add(1, Ordering::AcqRel);
                assert_eq!(prev, 0);
                let wid = TLS_WORKER_ID.with(|c| c.get());
                if ctx_id == 1 {
                    if tag == 1 {
                        let mut g = lock_mutex(&GATE_MU);
                        g.a_entered = true;
                        GATE_CV.notify_all();
                        while !g.a_release {
                            g = wait_cv(&GATE_CV, g);
                        }
                        drop(g);
                        A_END_NS.store(now_ns(), Ordering::Release);
                        A_DONE.store(1, Ordering::Release);
                    } else if tag == 2 {
                        C_START_NS.store(now_ns(), Ordering::Release);
                    } else if tag == 30 {
                        Q30_WID.store(wid, Ordering::Release);
                        Q30_DONE.store(1, Ordering::Release);
                    }
                } else if ctx_id == 2 {
                    let sp = STRESS_ACTIVE_QOPS.fetch_add(1, Ordering::AcqRel);
                    assert_eq!(sp, 0);
                    std::thread::yield_now();
                    STRESS_ACTIVE_QOPS.fetch_sub(1, Ordering::AcqRel);
                } else if ctx_id == 3 {
                    PREDRAIN_QOP_DONE.store(1, Ordering::Release);
                }
                QUEUE_COUNT.fetch_add(1, Ordering::Relaxed);
                ACTIVE_QOPS.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
        0
    }

    fn spawn_trap_worker(ctx: u32, blob_id: u64) -> JoinHandle<u64> {
        std::thread::spawn(move || {
            let wid = NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed) + 1;
            TLS_WORKER_ID.with(|c| c.set(wid));
            TLS_POOL_PUSHES.with(|c| c.set(0));
            TLS_POOL_POPS.with(|c| c.set(0));
            trap(ctx, blob_id);
            assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
            assert_eq!(
                TLS_POOL_PUSHES.with(|c| c.get()),
                TLS_POOL_POPS.with(|c| c.get())
            );
            now_ns()
        })
    }

    #[test]
    fn executor_queue_test_suite() {
        let _lock = lock_mutex(&TEST_LOCK);

        ACTIVE_QOPS.store(0, Ordering::SeqCst);
        A_DONE.store(0, Ordering::SeqCst);
        ND_DONE.store(0, Ordering::SeqCst);
        PRES_DONE.store(0, Ordering::SeqCst);
        WORK99_DONE.store(0, Ordering::SeqCst);
        Q30_DONE.store(0, Ordering::SeqCst);
        WORK98_DONE.store(0, Ordering::SeqCst);
        PRES21_DONE.store(0, Ordering::SeqCst);
        NEXT_WORKER_ID.store(0, Ordering::SeqCst);
        WORK99_WID.store(0, Ordering::SeqCst);
        Q30_WID.store(0, Ordering::SeqCst);
        WORK98_WID.store(0, Ordering::SeqCst);
        PRES21_WID.store(0, Ordering::SeqCst);
        A_END_NS.store(0, Ordering::SeqCst);
        C_START_NS.store(0, Ordering::SeqCst);
        STRESS_ACTIVE_QOPS.store(0, Ordering::SeqCst);
        NONQUEUE_COUNT.store(0, Ordering::SeqCst);
        QUEUE_COUNT.store(0, Ordering::SeqCst);
        NODRAIN_COUNT.store(0, Ordering::SeqCst);
        WORK_COUNT.store(0, Ordering::SeqCst);
        PREDRAIN_WORK_COUNT.store(0, Ordering::SeqCst);
        PREDRAIN_QOP_DONE.store(0, Ordering::SeqCst);
        PREDRAIN_PRES_DONE.store(0, Ordering::SeqCst);
        *lock_mutex(&GATE_MU) = GateFlags::default();

        let hooks = MnExecutorHooks {
            pool_push: Some(test_pool_push),
            pool_pop: Some(test_pool_pop),
            is_queue_op: Some(test_is_queue_op),
            needs_drain_others: Some(test_needs_drain_others),
            ..Default::default()
        };

        std::env::set_var("MN_EXECUTOR_SPIN_US", "200");
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        // SAFETY: Valid handler, hooks, and mock callbacks.
        unsafe {
            start_with_dxmt(
                Some(queue_test_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 1);
        }

        let mut ra = GuestRing::attach(1, 10, true);
        let mut rb = GuestRing::attach(1, 11, true);
        let mut rc = GuestRing::attach(1, 12, true);
        let mut rd = GuestRing::attach(1, 13, true);

        // 1 & 2: Non-queue MN_REC_SUBMIT and no-drain queue op bypass gated queue op; second queue op waits.
        ra.send_u64(OP_WORK, 0);
        ra.send_u64(OP_QUEUE_EXEC | MN_REC_SUBMIT | MN_REC_SYNC, 1);
        let ta = spawn_trap_worker(ra.ctx, ra.blob_id);
        {
            let mut g = lock_mutex(&GATE_MU);
            while !g.a_entered {
                g = wait_cv(&GATE_CV, g);
            }
        }

        rb.send_u64(OP_WORK, 0);
        rb.send_u64(OP_NONQUEUE_SUB | MN_REC_SUBMIT | MN_REC_SYNC, 0);
        spawn_trap_worker(rb.ctx, rb.blob_id).join().unwrap();
        assert_eq!(rb.done_seq(), rb.seq);
        assert_eq!(A_DONE.load(Ordering::Acquire), 0);

        rd.send_u64(OP_NO_DRAIN_QOP | MN_REC_SUBMIT | MN_REC_SYNC, 0);
        spawn_trap_worker(rd.ctx, rd.blob_id).join().unwrap();
        assert_eq!(rd.done_seq(), rd.seq);
        assert_eq!(A_DONE.load(Ordering::Acquire), 0);

        rc.send_u64(OP_WORK, 0);
        rc.send_u64(OP_QUEUE_EXEC | MN_REC_SUBMIT | MN_REC_SYNC, 2);
        let tc = spawn_trap_worker(rc.ctx, rc.blob_id);

        {
            let mut g = lock_mutex(&GATE_MU);
            g.a_release = true;
            GATE_CV.notify_all();
        }
        ta.join().unwrap();
        tc.join().unwrap();
        assert_eq!(ra.done_seq(), ra.seq);
        assert_eq!(rc.done_seq(), rc.seq);
        assert!(C_START_NS.load(Ordering::Acquire) >= A_END_NS.load(Ordering::Acquire));

        // 2b: needs_drain_others=0 queue op sets in_queue_op=1/queue_op_end so non-queue submit skips it.
        ND_DONE.store(0, Ordering::SeqCst);
        {
            let mut g = lock_mutex(&GATE_MU);
            g.nd_entered = false;
            g.nd_release = false;
        }
        rd.send_u64(OP_NO_DRAIN_QOP | MN_REC_SUBMIT | MN_REC_SYNC, 10);
        let td = spawn_trap_worker(rd.ctx, rd.blob_id);
        {
            let mut g = lock_mutex(&GATE_MU);
            while !g.nd_entered {
                g = wait_cv(&GATE_CV, g);
            }
        }
        rb.send_u64(OP_NONQUEUE_SUB | MN_REC_SUBMIT | MN_REC_SYNC, 0);
        spawn_trap_worker(rb.ctx, rb.blob_id).join().unwrap();
        assert_eq!(rb.done_seq(), rb.seq);
        assert_eq!(ND_DONE.load(Ordering::Acquire), 0);
        {
            let mut g = lock_mutex(&GATE_MU);
            g.nd_release = true;
            GATE_CV.notify_all();
        }
        td.join().unwrap();
        assert_eq!(rd.done_seq(), rd.seq);
        assert_eq!(ND_DONE.load(Ordering::Acquire), 1);

        // 2c: Non-MN_REC_SUBMIT qop=1 op (Present) sets in_queue_op=1 so non-queue submit bypasses it.
        PRES_DONE.store(0, Ordering::SeqCst);
        {
            let mut g = lock_mutex(&GATE_MU);
            g.pres_entered = false;
            g.pres_release = false;
        }
        rd.send_u64(OP_PRESENT_QOP | MN_REC_SYNC, 20);
        let td = spawn_trap_worker(rd.ctx, rd.blob_id);
        {
            let mut g = lock_mutex(&GATE_MU);
            while !g.pres_entered {
                g = wait_cv(&GATE_CV, g);
            }
        }
        rb.send_u64(OP_NONQUEUE_SUB | MN_REC_SUBMIT | MN_REC_SYNC, 0);
        spawn_trap_worker(rb.ctx, rb.blob_id).join().unwrap();
        assert_eq!(rb.done_seq(), rb.seq);
        assert_eq!(PRES_DONE.load(Ordering::Acquire), 0);
        {
            let mut g = lock_mutex(&GATE_MU);
            g.pres_release = true;
            GATE_CV.notify_all();
        }
        td.join().unwrap();
        assert_eq!(rd.done_seq(), rd.seq);
        assert_eq!(PRES_DONE.load(Ordering::Acquire), 1);

        // 2d: Non-queue drain_others runs async_rec and stops before queued qop=1 (never stolen).
        WORK99_DONE.store(0, Ordering::SeqCst);
        Q30_DONE.store(0, Ordering::SeqCst);
        rc.send_u64(OP_WORK, 99);
        rc.send_u64(OP_QUEUE_EXEC | MN_REC_SUBMIT | MN_REC_SYNC, 30);

        rb.send_u64(OP_NONQUEUE_SUB | MN_REC_SUBMIT | MN_REC_SYNC, 0);
        spawn_trap_worker(rb.ctx, rb.blob_id).join().unwrap();
        assert_eq!(rb.done_seq(), rb.seq);
        assert_eq!(WORK99_DONE.load(Ordering::Acquire), 1);
        assert_eq!(Q30_DONE.load(Ordering::Acquire), 0);
        assert!(rc.done_seq() < rc.seq);

        spawn_trap_worker(rc.ctx, rc.blob_id).join().unwrap();
        assert_eq!(rc.done_seq(), rc.seq);
        assert_eq!(Q30_DONE.load(Ordering::Acquire), 1);
        assert!(WORK99_WID.load(Ordering::Acquire) > 0);
        assert!(Q30_WID.load(Ordering::Acquire) > 0);
        assert_ne!(
            Q30_WID.load(Ordering::Acquire),
            WORK99_WID.load(Ordering::Acquire)
        );

        WORK98_DONE.store(0, Ordering::SeqCst);
        PRES21_DONE.store(0, Ordering::SeqCst);
        rc.send_u64(OP_WORK, 98);
        rc.send_u64(OP_PRESENT_QOP | MN_REC_SYNC, 21);

        rb.send_u64(OP_NONQUEUE_SUB | MN_REC_SUBMIT | MN_REC_SYNC, 0);
        spawn_trap_worker(rb.ctx, rb.blob_id).join().unwrap();
        assert_eq!(rb.done_seq(), rb.seq);
        assert_eq!(WORK98_DONE.load(Ordering::Acquire), 1);
        assert_eq!(PRES21_DONE.load(Ordering::Acquire), 0);

        spawn_trap_worker(rc.ctx, rc.blob_id).join().unwrap();
        assert_eq!(rc.done_seq(), rc.seq);
        assert_eq!(PRES21_DONE.load(Ordering::Acquire), 1);
        assert!(WORK98_WID.load(Ordering::Acquire) > 0);
        assert!(PRES21_WID.load(Ordering::Acquire) > 0);
        assert_ne!(
            PRES21_WID.load(Ordering::Acquire),
            WORK98_WID.load(Ordering::Acquire)
        );

        // 3: Batch pool recycling every 64 records.
        TLS_POOL_PUSHES.with(|c| c.set(0));
        TLS_POOL_POPS.with(|c| c.set(0));
        for _ in 0..150 {
            ra.send_u64(OP_WORK, 0);
        }
        trap(1, ra.blob_id);
        assert_eq!(ra.done_seq(), ra.seq);
        assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
        assert_eq!(TLS_POOL_PUSHES.with(|c| c.get()), 3);
        assert_eq!(TLS_POOL_POPS.with(|c| c.get()), 3);

        // SAFETY: Destroys context 1 and frees its ring blobs.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 1);
            for r in [&ra, &rb, &rc, &rd] {
                ops().blob_destroyed.unwrap()(
                    ops().ctx,
                    1,
                    r.blob_id,
                    r.v.hdr.cast(),
                    MN_RING_BLOB_BYTES as u64,
                );
            }
        }

        // 4: 8-thread concurrent stress + 5: rwlock concurrent attach/detach + trap/snapshot/passed.
        // SAFETY: Creates context 2.
        unsafe { ops().context_create.unwrap()(ops().ctx, 2) };
        let mut stress_rings: Vec<GuestRing> = (0..8)
            .map(|i| GuestRing::attach(2, 100 + i as u64, true))
            .collect();
        let blob_ptrs: Vec<*mut c_void> = stress_rings.iter().map(|r| r.v.hdr.cast()).collect();
        let stress_rings_shared: Vec<Arc<Mutex<GuestRing>>> = stress_rings
            .drain(..)
            .map(|r| Arc::new(Mutex::new(r)))
            .collect();

        let workers: Vec<_> = (0..8)
            .map(|id| {
                let g_arc = Arc::clone(&stress_rings_shared[id]);
                std::thread::spawn(move || {
                    TLS_POOL_PUSHES.with(|c| c.set(0));
                    TLS_POOL_POPS.with(|c| c.set(0));
                    let mut g = lock_mutex(&g_arc);
                    let mut seed: u32 = (id as u32).wrapping_mul(2_654_435_761).wrapping_add(1);
                    for _ in 0..400 {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let nw = (seed >> 16) % 4;
                        for _ in 0..nw {
                            g.send_u64(OP_WORK, 0);
                        }
                        let is_q = ((seed >> 24) & 3) == 0;
                        g.send_u64(
                            (if is_q { OP_QUEUE_EXEC } else { OP_NONQUEUE_SUB })
                                | MN_REC_SUBMIT
                                | MN_REC_SYNC,
                            0,
                        );
                        trap(g.ctx, g.blob_id);
                        assert_eq!(g.done_seq(), g.seq);
                        assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
                    }
                    assert_eq!(
                        TLS_POOL_PUSHES.with(|c| c.get()),
                        TLS_POOL_POPS.with(|c| c.get())
                    );
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }

        // 5: rwlock stress
        let rw_stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|i| {
                let stop_c = Arc::clone(&rw_stop);
                let blob_id = 100 + i as u64;
                std::thread::spawn(move || {
                    let mut marks = [MnMark {
                        ring: ptr::null_mut(),
                        pos: 0,
                        serial: 0,
                    }; 16];
                    while !stop_c.load(Ordering::Acquire) {
                        // SAFETY: `marks` has capacity 16.
                        unsafe {
                            let n = snapshot(2, ptr::null_mut(), marks.as_mut_ptr(), 16);
                            let _ = passed(2, marks.as_ptr(), n);
                        }
                        trap(2, blob_id);
                    }
                })
            })
            .collect();

        for k in 0..20u64 {
            let mut tmp = GuestRing::attach(2, 500 + k, true);
            tmp.send_u64(OP_WORK, 0);
            trap(2, tmp.blob_id);
            ctrl(2, MN_CTRL_RING_DETACH, tmp.blob_id, 0);
            // SAFETY: Destroying detached temporary blob.
            unsafe {
                ops().blob_destroyed.unwrap()(
                    ops().ctx,
                    2,
                    tmp.blob_id,
                    tmp.v.hdr.cast(),
                    MN_RING_BLOB_BYTES as u64,
                );
            }
        }
        rw_stop.store(true, Ordering::Release);
        for r in readers {
            r.join().unwrap();
        }
        // SAFETY: Destroys context 2 and frees its ring blobs.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 2);
            for (i, ptr) in blob_ptrs.into_iter().enumerate() {
                ops().blob_destroyed.unwrap()(
                    ops().ctx,
                    2,
                    100 + i as u64,
                    ptr,
                    MN_RING_BLOB_BYTES as u64,
                );
            }
        }

        // 6: Background pre-drain drains pure OP_WORK while stopping strictly before MN_REC_SUBMIT / MN_REC_SYNC / qop.
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "1");
        // SAFETY: Restarts executor with predrain enabled.
        unsafe {
            start_with_dxmt(
                Some(queue_test_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 3);
        }
        let mut rp = GuestRing::attach(3, 600, true);
        let rt = GuestRing::attach(3, 601, true);

        for i in 0..5u64 {
            rp.send_u64(OP_WORK, i + 1);
        }
        rp.send_u64(OP_QUEUE_EXEC | MN_REC_SUBMIT, 777);
        trap(3, rt.blob_id);
        for _ in 0..1000 {
            if PREDRAIN_WORK_COUNT.load(Ordering::Acquire) >= 5 {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        assert_eq!(PREDRAIN_WORK_COUNT.load(Ordering::Acquire), 5);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(PREDRAIN_QOP_DONE.load(Ordering::Acquire), 0);
        assert!(rp.done_seq() < rp.seq);
        trap(3, rp.blob_id);
        assert_eq!(PREDRAIN_QOP_DONE.load(Ordering::Acquire), 1);
        assert_eq!(rp.done_seq(), rp.seq);

        for i in 0..3u64 {
            rp.send_u64(OP_WORK, 10 + i);
        }
        rp.send_u64(OP_WORK | MN_REC_SYNC, 999);
        trap(3, rt.blob_id);
        for _ in 0..1000 {
            if PREDRAIN_WORK_COUNT.load(Ordering::Acquire) >= 8 {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        assert_eq!(PREDRAIN_WORK_COUNT.load(Ordering::Acquire), 8);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(PREDRAIN_WORK_COUNT.load(Ordering::Acquire), 8);
        assert!(rp.done_seq() < rp.seq);
        trap(3, rp.blob_id);
        assert_eq!(PREDRAIN_WORK_COUNT.load(Ordering::Acquire), 9);
        assert_eq!(rp.done_seq(), rp.seq);

        for i in 0..2u64 {
            rp.send_u64(OP_WORK, 20 + i);
        }
        rp.send_u64(OP_PRESENT_QOP, 888);
        trap(3, rt.blob_id);
        for _ in 0..1000 {
            if PREDRAIN_WORK_COUNT.load(Ordering::Acquire) >= 11 {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        assert_eq!(PREDRAIN_WORK_COUNT.load(Ordering::Acquire), 11);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(PREDRAIN_PRES_DONE.load(Ordering::Acquire), 0);
        assert!(rp.done_seq() < rp.seq);
        trap(3, rp.blob_id);
        assert_eq!(PREDRAIN_PRES_DONE.load(Ordering::Acquire), 1);
        assert_eq!(rp.done_seq(), rp.seq);

        // Shut down predrain thread before releasing `TEST_LOCK`.
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        // SAFETY: Destroys context 3, frees blobs, and stops predrain thread.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 3);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                3,
                600,
                rp.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                3,
                601,
                rt.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            start_with_dxmt(None, ptr::null(), mock_set_ops, mock_fence_done);
        }
    }

    #[test]
    fn testops_executor_integration() {
        use crate::ring::{
            MnTestFill, MnTestHold, MnTestSum, MN_EINVAL, MN_OP_TEST_DELAY, MN_OP_TEST_ERRORS,
            MN_OP_TEST_FILL, MN_OP_TEST_HOLD, MN_OP_TEST_SUM,
        };
        use crate::testops::mn_testops;

        let _lock = lock_mutex(&TEST_LOCK);
        std::env::set_var("MN_EXECUTOR_SPIN_US", "200");
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        // SAFETY: Registers `mn_testops` as the executor handler with mock dxmt callbacks.
        unsafe {
            start_with_dxmt(Some(mn_testops), ptr::null(), mock_set_ops, mock_fence_done);
            ops().context_create.unwrap()(ops().ctx, 7);
        }

        let b = new_blob_sized(7, 77, 16384);
        let mut ring = GuestRing::attach(7, 78, true);

        // Async failing op (unknown opcode) increments async_failures, read via MN_OP_TEST_ERRORS.
        ring.send_u64(0x9999, 0);
        trap(7, ring.blob_id);
        assert_eq!(async_failures(), 1);

        let mut state = [0u64; 8];
        let mut reply = [0u8; 32];
        let mut reply_len = 0u32;

        // SAFETY: Valid buffers for `MN_OP_TEST_ERRORS`.
        unsafe {
            assert_eq!(
                mn_testops(
                    7,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_ERRORS,
                    ptr::null(),
                    0,
                    reply.as_mut_ptr().cast(),
                    8,
                    &raw mut reply_len,
                ),
                0
            );
            assert_eq!(reply_len, 8);
            assert_eq!(u64::from_ne_bytes(reply[..8].try_into().unwrap()), 1);
        }

        // FILL + SUM + DELAY + HOLD
        let fill = MnTestFill {
            blob_id: 77,
            offset: 100,
            len: 32,
            byte: 5,
            reserved: 0,
        };
        let sum = MnTestSum {
            blob_id: 77,
            offset: 100,
            len: 32,
        };
        let delay_ns: u64 = 100_000;
        let hold = MnTestHold {
            blob_id: 77,
            ns: 50_000,
        };
        // SAFETY: Valid payload and reply pointers for testops calls.
        unsafe {
            assert_eq!(
                mn_testops(
                    7,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_FILL,
                    (&raw const fill).cast(),
                    size_of::<MnTestFill>() as u32,
                    ptr::null_mut(),
                    0,
                    &raw mut reply_len,
                ),
                0
            );
            assert_eq!(
                mn_testops(
                    7,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_SUM,
                    (&raw const sum).cast(),
                    size_of::<MnTestSum>() as u32,
                    reply.as_mut_ptr().cast(),
                    8,
                    &raw mut reply_len,
                ),
                0
            );
            assert_eq!(u64::from_ne_bytes(reply[..8].try_into().unwrap()), 160);
            assert_eq!(
                mn_testops(
                    7,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_DELAY,
                    (&raw const delay_ns).cast(),
                    8,
                    ptr::null_mut(),
                    0,
                    &raw mut reply_len,
                ),
                0
            );
            assert_eq!(
                mn_testops(
                    7,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_HOLD,
                    (&raw const hold).cast(),
                    size_of::<MnTestHold>() as u32,
                    ptr::null_mut(),
                    0,
                    &raw mut reply_len,
                ),
                0
            );
            assert_ne!(*(b.cast::<u8>()), 0);
            // Out-of-range blob returns MN_EINVAL.
            let bad_fill = MnTestFill {
                blob_id: 999,
                offset: 0,
                len: 1,
                byte: 1,
                reserved: 0,
            };
            assert_eq!(
                mn_testops(
                    7,
                    state.as_mut_ptr().cast(),
                    MN_OP_TEST_FILL,
                    (&raw const bad_fill).cast(),
                    size_of::<MnTestFill>() as u32,
                    ptr::null_mut(),
                    0,
                    &raw mut reply_len,
                ),
                MN_EINVAL
            );

            ops().context_destroy.unwrap()(ops().ctx, 7);
            ops().blob_destroyed.unwrap()(ops().ctx, 7, 77, b, 16384);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                7,
                78,
                ring.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
        }
    }

    #[test]
    fn drain_others_skips_sync_non_qop_only_when_head_matches() {
        const OP_SYNC_NON_QOP: u32 = 0x501;
        const OP_SYNC_QOP: u32 = 0x502;
        const OP_TRIGGER_QOP: u32 = 0x503;
        const OP_TRAILING_WORK: u32 = 0x504;

        #[derive(Default)]
        struct SyncGate {
            entered: bool,
            release: bool,
        }

        static SYNC_MU: Mutex<SyncGate> = Mutex::new(SyncGate {
            entered: false,
            release: false,
        });
        static SYNC_CV: Condvar = Condvar::new();
        static SYNC_DONE: AtomicI32 = AtomicI32::new(0);
        static QOP_DONE: AtomicI32 = AtomicI32::new(0);
        static WORK_DONE: AtomicI32 = AtomicI32::new(0);
        static TRIGGER_ENTERED: AtomicI32 = AtomicI32::new(0);

        unsafe extern "C" fn sync_is_qop(op: u32) -> c_int {
            c_int::from(op == OP_SYNC_QOP || op == OP_TRIGGER_QOP)
        }

        unsafe extern "C" fn sync_needs_drain(_op: u32) -> c_int {
            1
        }

        unsafe extern "C" fn sync_handler(
            _ctx_id: u32,
            _ring_state: *mut c_void,
            op: u32,
            _p: *const c_void,
            _len: u32,
            _reply: *mut c_void,
            _cap: u32,
            _reply_len: *mut u32,
        ) -> i32 {
            match op {
                OP_SYNC_NON_QOP => {
                    let mut g = lock_mutex(&SYNC_MU);
                    g.entered = true;
                    SYNC_CV.notify_all();
                    while !g.release {
                        g = wait_cv(&SYNC_CV, g);
                    }
                    drop(g);
                    SYNC_DONE.store(1, Ordering::Release);
                }
                OP_SYNC_QOP => {
                    let mut g = lock_mutex(&SYNC_MU);
                    g.entered = true;
                    SYNC_CV.notify_all();
                    while !g.release {
                        g = wait_cv(&SYNC_CV, g);
                    }
                    drop(g);
                    QOP_DONE.store(1, Ordering::Release);
                }
                OP_TRIGGER_QOP => {
                    TRIGGER_ENTERED.fetch_add(1, Ordering::Release);
                }
                OP_TRAILING_WORK => {
                    WORK_DONE.fetch_add(1, Ordering::Release);
                }
                _ => {}
            }
            0
        }

        let _lock = lock_mutex(&TEST_LOCK);
        std::env::set_var("MN_EXECUTOR_SPIN_US", "200");
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");

        let hooks = MnExecutorHooks {
            is_queue_op: Some(sync_is_qop),
            needs_drain_others: Some(sync_needs_drain),
            ..Default::default()
        };

        // SAFETY: Valid test handler, hooks, and mock callbacks under `TEST_LOCK`.
        unsafe {
            start_with_dxmt(
                Some(sync_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 8);
        }

        let mut rq = GuestRing::attach(8, 80, true);
        let mut rb = GuestRing::attach(8, 81, true);

        // Case A: Non-queue MN_REC_SYNC with head == sync_non_qop_end is skipped by drain_others(..., true).
        *lock_mutex(&SYNC_MU) = SyncGate::default();
        SYNC_DONE.store(0, Ordering::SeqCst);
        TRIGGER_ENTERED.store(0, Ordering::SeqCst);
        rq.send_u64(OP_SYNC_NON_QOP | MN_REC_SYNC, 1);
        let tq = std::thread::spawn(move || {
            trap(8, 80);
        });
        {
            let mut g = lock_mutex(&SYNC_MU);
            while !g.entered {
                g = wait_cv(&SYNC_CV, g);
            }
        }
        rb.send_u64(OP_TRIGGER_QOP | MN_REC_SUBMIT | MN_REC_SYNC, 1);
        trap(rb.ctx, rb.blob_id);
        assert_eq!(rb.done_seq(), rb.seq);
        assert_eq!(TRIGGER_ENTERED.load(Ordering::Acquire), 1);
        assert_eq!(SYNC_DONE.load(Ordering::Acquire), 0);
        {
            let mut g = lock_mutex(&SYNC_MU);
            g.release = true;
            SYNC_CV.notify_all();
        }
        tq.join().unwrap();
        assert_eq!(SYNC_DONE.load(Ordering::Acquire), 1);
        assert_eq!(rq.done_seq(), rq.seq);

        // Case B: Non-queue MN_REC_SYNC with head != sync_non_qop_end still blocks drain_others(..., true).
        *lock_mutex(&SYNC_MU) = SyncGate::default();
        SYNC_DONE.store(0, Ordering::SeqCst);
        WORK_DONE.store(0, Ordering::SeqCst);
        TRIGGER_ENTERED.store(0, Ordering::SeqCst);
        rq.send_u64(OP_SYNC_NON_QOP | MN_REC_SYNC, 2);
        let tq = std::thread::spawn(move || {
            trap(8, 80);
        });
        {
            let mut g = lock_mutex(&SYNC_MU);
            while !g.entered {
                g = wait_cv(&SYNC_CV, g);
            }
        }
        rq.send_u64(OP_TRAILING_WORK, 0);
        rb.send_u64(OP_TRIGGER_QOP | MN_REC_SUBMIT | MN_REC_SYNC, 2);
        let tb = std::thread::spawn(move || {
            trap(8, 81);
        });
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(TRIGGER_ENTERED.load(Ordering::Acquire), 0);
        {
            let mut g = lock_mutex(&SYNC_MU);
            g.release = true;
            SYNC_CV.notify_all();
        }
        tq.join().unwrap();
        tb.join().unwrap();
        assert_eq!(SYNC_DONE.load(Ordering::Acquire), 1);
        assert_eq!(WORK_DONE.load(Ordering::Acquire), 1);
        assert_eq!(TRIGGER_ENTERED.load(Ordering::Acquire), 1);
        assert_eq!(rq.done_seq(), rq.seq);
        assert_eq!(rb.done_seq(), rb.seq);

        // Case C: Queue op (qop == true) still blocks drain_others(..., true).
        *lock_mutex(&SYNC_MU) = SyncGate::default();
        QOP_DONE.store(0, Ordering::SeqCst);
        TRIGGER_ENTERED.store(0, Ordering::SeqCst);
        rq.send_u64(OP_SYNC_QOP | MN_REC_SYNC, 3);
        let tq = std::thread::spawn(move || {
            trap(8, 80);
        });
        {
            let mut g = lock_mutex(&SYNC_MU);
            while !g.entered {
                g = wait_cv(&SYNC_CV, g);
            }
        }
        rb.send_u64(OP_TRIGGER_QOP | MN_REC_SUBMIT | MN_REC_SYNC, 3);
        let tb = std::thread::spawn(move || {
            trap(8, 81);
        });
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(TRIGGER_ENTERED.load(Ordering::Acquire), 0);
        {
            let mut g = lock_mutex(&SYNC_MU);
            g.release = true;
            SYNC_CV.notify_all();
        }
        tq.join().unwrap();
        tb.join().unwrap();
        assert_eq!(QOP_DONE.load(Ordering::Acquire), 1);
        assert_eq!(TRIGGER_ENTERED.load(Ordering::Acquire), 1);
        assert_eq!(rq.done_seq(), rq.seq);
        assert_eq!(rb.done_seq(), rb.seq);

        // SAFETY: Destroys context 8, frees ring blobs, and resets global executor callbacks.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 8);
            for r in [&rq, &rb] {
                ops().blob_destroyed.unwrap()(
                    ops().ctx,
                    8,
                    r.blob_id,
                    r.v.hdr.cast(),
                    MN_RING_BLOB_BYTES as u64,
                );
            }
            start_with_dxmt(None, ptr::null(), mock_set_ops, mock_fence_done);
        }
    }

    #[test]
    fn predrain_default_on_disable_by_zero_and_slice_pool_refresh() {
        let _lock = lock_mutex(&TEST_LOCK);

        let hooks = MnExecutorHooks {
            pool_push: Some(test_pool_push),
            pool_pop: Some(test_pool_pop),
            is_queue_op: Some(test_is_queue_op),
            needs_drain_others: Some(test_needs_drain_others),
            ..Default::default()
        };

        // 1. Unset MN_EXECUTOR_PREDRAIN enables predrain by default.
        std::env::remove_var("MN_EXECUTOR_PREDRAIN");
        std::env::set_var("MN_EXECUTOR_SPIN_US", "200");
        PREDRAIN_WORK_COUNT.store(0, Ordering::SeqCst);
        // SAFETY: Starts executor with predrain defaulted ON.
        unsafe {
            start_with_dxmt(
                Some(queue_test_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 3);
        }
        assert!(exec().predrain_active.load(Ordering::Acquire));

        let mut rp = GuestRing::attach(3, 610, true);
        let rt = GuestRing::attach(3, 611, true);
        for i in 0..4u64 {
            rp.send_u64(OP_WORK, i);
        }
        trap(3, rt.blob_id);
        for _ in 0..1000 {
            if PREDRAIN_WORK_COUNT.load(Ordering::Acquire) >= 4 {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        assert_eq!(PREDRAIN_WORK_COUNT.load(Ordering::Acquire), 4);
        assert_eq!(rp.done_seq(), rp.seq);

        // SAFETY: Cleans up context 3 and blobs.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 3);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                3,
                610,
                rp.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                3,
                611,
                rt.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
        }

        // 2. MN_EXECUTOR_PREDRAIN=0 disables predrain.
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        // SAFETY: Restarts executor with predrain disabled.
        unsafe {
            start_with_dxmt(
                Some(queue_test_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 9);
        }
        assert!(!exec().predrain_active.load(Ordering::Acquire));

        // 3. predrain_one drains up to 128 records per slice and refreshes pool every 64 records.
        let mut rslice = GuestRing::attach(9, 612, true);
        for i in 0..150u64 {
            rslice.send_u64(OP_WORK, i);
        }
        let ring_arc = {
            let table = read_rwlock(&exec().rings_lock);
            table
                .drained_vec
                .iter()
                .find(|(_, q)| q.ctx_id == 9 && q.blob_id == 612)
                .map(|(_, q)| Arc::clone(q))
                .expect("attached drained ring")
        };

        TLS_POOL_PUSHES.with(|c| c.set(0));
        TLS_POOL_POPS.with(|c| c.set(0));
        {
            let mut guard = take(&ring_arc);
            let first = predrain_one(exec(), &ring_arc, &mut guard);
            let_go(&ring_arc, guard);
            assert_eq!(first, 128);
            assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
            assert!(TLS_POOL_PUSHES.with(|c| c.get()) >= 2);
            assert_eq!(
                TLS_POOL_PUSHES.with(|c| c.get()),
                TLS_POOL_POPS.with(|c| c.get())
            );
        }
        {
            let mut guard = take(&ring_arc);
            let second = predrain_one(exec(), &ring_arc, &mut guard);
            let_go(&ring_arc, guard);
            assert_eq!(second, 22);
            assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
            assert_eq!(
                TLS_POOL_PUSHES.with(|c| c.get()),
                TLS_POOL_POPS.with(|c| c.get())
            );
        }
        assert_eq!(rslice.done_seq(), rslice.seq);

        // SAFETY: Destroys context 9, frees blob, and resets global executor callbacks.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 9);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                9,
                612,
                rslice.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            start_with_dxmt(None, ptr::null(), mock_set_ops, mock_fence_done);
        }
    }

    #[test]
    fn predrain_concurrent_ring_detach_and_blob_destroy_no_uaf() {
        const CTX_ID: u32 = 10;

        let _lock = lock_mutex(&TEST_LOCK);

        let hooks = MnExecutorHooks {
            pool_push: Some(test_pool_push),
            pool_pop: Some(test_pool_pop),
            is_queue_op: Some(test_is_queue_op),
            needs_drain_others: Some(test_needs_drain_others),
            ..Default::default()
        };

        std::env::remove_var("MN_EXECUTOR_PREDRAIN");
        std::env::set_var("MN_EXECUTOR_SPIN_US", "200");
        // SAFETY: Starts executor with predrain enabled under `TEST_LOCK`.
        unsafe {
            start_with_dxmt(
                Some(queue_test_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, CTX_ID);
        }
        assert!(exec().predrain_active.load(Ordering::Acquire));

        let mut keeper = GuestRing::attach(CTX_ID, 900, true);
        let keeper_ptr = keeper.v.hdr as usize;
        let stop_keeper = Arc::new(AtomicBool::new(false));
        let stop_keeper_c = Arc::clone(&stop_keeper);
        let keeper_thread = std::thread::spawn(move || {
            TLS_POOL_PUSHES.with(|c| c.set(0));
            TLS_POOL_POPS.with(|c| c.set(0));
            while !stop_keeper_c.load(Ordering::Acquire) {
                keeper.send_u64(OP_WORK, 1);
                trap(CTX_ID, keeper.blob_id);
                assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
                std::thread::yield_now();
            }
        });

        let workers: Vec<_> = (0..4usize)
            .map(|tid| {
                std::thread::spawn(move || {
                    TLS_POOL_PUSHES.with(|c| c.set(0));
                    TLS_POOL_POPS.with(|c| c.set(0));
                    let mut ptrs = Vec::with_capacity(50);
                    for iter in 0..50u64 {
                        let blob_id = 1000 + (tid as u64) * 100 + iter;
                        let mut r = GuestRing::attach(CTX_ID, blob_id, true);
                        let p = r.v.hdr.cast::<c_void>();
                        for j in 0..4u64 {
                            r.send_u64(OP_WORK, j);
                        }
                        if iter % 2 == 0 {
                            trap(CTX_ID, r.blob_id);
                        }
                        ctrl(CTX_ID, MN_CTRL_RING_DETACH, r.blob_id, 0);
                        // SAFETY: Destroying detached temporary ring blob.
                        unsafe {
                            ops().blob_destroyed.unwrap()(
                                ops().ctx,
                                CTX_ID,
                                r.blob_id,
                                p,
                                MN_RING_BLOB_BYTES as u64,
                            );
                        }
                        assert_eq!(TLS_POOL_DEPTH.with(|c| c.get()), 0);
                        ptrs.push(p as usize);
                    }
                    ptrs
                })
            })
            .collect();

        let mut all_ptrs = Vec::with_capacity(201);
        for w in workers {
            all_ptrs.extend(w.join().unwrap());
        }

        stop_keeper.store(true, Ordering::Release);
        keeper_thread.join().unwrap();
        ctrl(CTX_ID, MN_CTRL_RING_DETACH, 900, 0);
        // SAFETY: Destroying detached keeper ring blob.
        unsafe {
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                CTX_ID,
                900,
                keeper_ptr as *mut c_void,
                MN_RING_BLOB_BYTES as u64,
            );
        }
        all_ptrs.push(keeper_ptr);

        // Give predrain a brief settle if it momentarily held an `Arc<Ring>` clone.
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if all_ptrs.iter().all(|&p| !mapped(p as *mut c_void)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        for &p in &all_ptrs {
            assert!(!mapped(p as *mut c_void));
        }

        // SAFETY: Destroys context and shuts down predrain thread before releasing `TEST_LOCK`.
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, CTX_ID);
            start_with_dxmt(None, ptr::null(), mock_set_ops, mock_fence_done);
        }
    }

    #[test]
    fn executor_waiter_publish_gating_and_spin_zero_park() {
        let _lock = lock_mutex(&TEST_LOCK);

        GATE.store(false, Ordering::SeqCst);
        FENCES_DONE.store(0, Ordering::SeqCst);
        LAST_FENCE.store(0, Ordering::SeqCst);
        std::env::set_var("MN_EXECUTOR_SPIN_US", "0");
        std::env::set_var("MN_EXECUTOR_PREDRAIN", "0");
        let hooks = MnExecutorHooks::default();
        // SAFETY: Valid test handler, hooks, and mock callbacks.
        unsafe {
            start_with_dxmt(
                Some(blocker_handler),
                &raw const hooks,
                mock_set_ops,
                mock_fence_done,
            );
            ops().context_create.unwrap()(ops().ctx, 5);
        }

        let mut ring = GuestRing::attach(5, 60, false);
        // Record 1 blocks the consumer inside `run()`; records 2..81 queue behind it, so
        // nothing publishes until the gate opens (H4: in an async burst only record 64 and
        // the catch-up at 81 publish `done_seq`).
        ring.send_op(OP_BLOCK);
        for _ in 0..80 {
            ring.send_op(MN_OP_NOP);
        }
        std::thread::sleep(Duration::from_millis(20));

        // Waiters for an intermediate seq (30) and the final seq (81).
        let before = FENCES_DONE.load(Ordering::SeqCst);
        ctrl(5, MN_CTRL_WAIT, 60, 30);
        // SAFETY: Mock fence submission resolving the pending `MN_CTRL_WAIT`.
        unsafe { ops().fence.unwrap()(ops().ctx, 5, 0, 90) };
        ctrl(5, MN_CTRL_WAIT, 60, 81);
        // SAFETY: Mock fence submission resolving the pending `MN_CTRL_WAIT`.
        unsafe { ops().fence.unwrap()(ops().ctx, 5, 0, 91) };
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before);
        assert_eq!(ring.done_seq(), 0);

        GATE.store(true, Ordering::Release);
        for _ in 0..1000 {
            if FENCES_DONE.load(Ordering::SeqCst) >= before + 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(FENCES_DONE.load(Ordering::SeqCst), before + 2);
        assert_eq!(LAST_FENCE.load(Ordering::SeqCst), 91);
        assert_eq!(ring.done_seq(), 81);

        // H5: with `MN_EXECUTOR_SPIN_US=0` the idle consumer parks promptly (no spinning).
        for _ in 0..1000 {
            if ring.v.hdr().parked.load(Ordering::Relaxed) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(ring.v.hdr().parked.load(Ordering::Relaxed), 1);

        // SAFETY: Destroys context 5, frees the ring blob, and resets global executor callbacks.
        unsafe {
            ops().context_destroy.unwrap()(ops().ctx, 5);
            ops().blob_destroyed.unwrap()(
                ops().ctx,
                5,
                ring.blob_id,
                ring.v.hdr.cast(),
                MN_RING_BLOB_BYTES as u64,
            );
            start_with_dxmt(None, ptr::null(), mock_set_ops, mock_fence_done);
        }
    }
}
