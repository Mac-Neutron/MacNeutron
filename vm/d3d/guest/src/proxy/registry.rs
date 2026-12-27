//! Object registry (`OBJS`), `MnObj` COM lifecycle, `QueryInterface`, and `ID3D11Multithread` lock.

use core::cell::Cell;
use core::ffi::{c_char, c_void, CStr};
use core::hash::{BuildHasherDefault, Hasher};
use core::ptr;
use core::sync::atomic::{
    AtomicBool, AtomicI32, AtomicI8, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::ThreadId;

use crate::formats::MnRes;
use crate::wsi::DxmtWindowState;

use super::descriptors::extra_record_flags;
use super::pieces::MnStash;
use super::private_data::MnPdataEntry;
use super::{
    cb_com_release, cb_d3d_call, cb_end_pacing, cb_free_wsi_saved, cb_iface_base, cb_iface_count,
    cb_iface_name, cb_iface_of_iid, cb_vtable_of, clear_bit, d3d_hr, find_iface_by_name, has_bit,
    set_bit, MnD3dQueryArgs, MnD3dWindow, MnGuid, MnProxy, SendPtr, E_NOINTERFACE, E_POINTER,
    MAX_IFACES, MN_D3D_ARG_HANDOFF, MN_D3D_MASK_WORDS, MN_D3D_OP_QUERY, MN_D3D_OP_RELEASE,
    MN_PROXY_MAGIC, PROXY_IID, S_OK, UNKNOWN_IID,
};

const D3D11_DEVICE_CONTEXT_IMMEDIATE: u32 = 0;

/// Command list recording state tracked on `MnObj::list_state`.
#[allow(dead_code)]
pub(crate) const LIST_STATE_UNKNOWN: u8 = 0;
#[allow(dead_code)]
pub(crate) const LIST_STATE_CLOSED: u8 = 1;
#[allow(dead_code)]
pub(crate) const LIST_STATE_OPEN: u8 = 2;

/// Per-object mutable state guarded by `MnObj::inner`.
pub(crate) struct MnObjInner {
    pub proxies: Vec<SendPtr<MnProxy>>,
    pub window: SendPtr<c_void>,
    pub pushed: MnD3dWindow,
    pub saved: DxmtWindowState,
    pub wsi_saved: SendPtr<c_void>,
    pub background: [f32; 4],
    pub source_width: u32,
    pub source_height: u32,
    pub companions: Vec<(i32, SendPtr<MnObj>)>,
    pub res: MnRes,
    pub idle: SendPtr<c_void>,
    pub idle_value: u64,
    pub stashes: Vec<MnStash>,
    pub pieces: i8,
    pub immediate: i8,
    pub ext2: SendPtr<MnProxy>,
    pub memory: [[u8; 32]; 2],
    pub memory_at: [u64; 2],
    pub lists: Vec<u64>,
    pub private_data: Vec<MnPdataEntry>,
    pub sc_buffer_count: u32,
    pub sc_present_count: u32,
    pub sc_fullscreen_known: bool,
    pub sc_fullscreen: bool,
    pub sc_buffers: Vec<SendPtr<c_void>>,
}

impl MnObjInner {
    fn new() -> Self {
        Self {
            proxies: Vec::new(),
            window: SendPtr(ptr::null_mut()),
            pushed: MnD3dWindow::default(),
            saved: DxmtWindowState::default(),
            wsi_saved: SendPtr(ptr::null_mut()),
            background: [0.0, 0.0, 0.0, 1.0],
            source_width: 0,
            source_height: 0,
            companions: Vec::new(),
            res: MnRes::default(),
            idle: SendPtr(ptr::null_mut()),
            idle_value: 0,
            stashes: Vec::new(),
            pieces: 0,
            immediate: 0,
            ext2: SendPtr(ptr::null_mut()),
            memory: [[0; 32]; 2],
            memory_at: [0; 2],
            lists: Vec::new(),
            private_data: Vec::new(),
            sc_buffer_count: 0,
            sc_present_count: 0,
            sc_fullscreen_known: false,
            sc_fullscreen: false,
            sc_buffers: Vec::new(),
        }
    }
}

/// Guest representation of a host Direct3D/DXGI object (`mn_obj` in `proxy.cpp`).
pub struct MnObj {
    pub(crate) refs: AtomicI32,
    pub(crate) handle: u64,
    pub(crate) created: i32,
    pub(crate) answers: [u64; MN_D3D_MASK_WORDS],
    pub(crate) moved: [u64; MN_D3D_MASK_WORDS],
    pub(crate) root: AtomicU64,
    pub(crate) primary_proxy: AtomicPtr<MnProxy>,
    pub(crate) alloc: AtomicU64,
    pub(crate) heap_start: AtomicU64,
    pub(crate) span_idx: AtomicU32,
    pub(crate) pace: AtomicPtr<c_void>,
    pub(crate) mirror: AtomicPtr<u64>,
    pub(crate) latency: AtomicU32,
    pub(crate) recorder: AtomicU64,
    pub(crate) shared_recorder: OnceLock<Arc<AtomicU64>>,
    pub(crate) recorder_ptr: AtomicPtr<AtomicU64>,
    pub(crate) covered: AtomicI8,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) gpu_va: AtomicU64,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) gpu_heap_start: AtomicU64,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) mapped_buf_ptr: AtomicUsize,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) list_state: AtomicU8,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) list_alloc: AtomicU64,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) alloc_tracked: AtomicBool,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) alloc_recording: AtomicBool,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) alloc_last_op: AtomicU64,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) scaler_validated: AtomicBool,
    pub(crate) blob: OnceLock<Vec<u8>>,
    // G10: write-once desc/frequency caches live lock-free on the object (first `set` wins;
    // descs are immutable per COM object) instead of behind the `inner` mutex.
    pub(crate) frequency: AtomicU64,
    pub(crate) desc12: OnceLock<[u8; 56]>,
    pub(crate) desc12_1: OnceLock<[u8; 64]>,
    pub(crate) queue_desc12: OnceLock<[u8; 16]>,
    pub(crate) heap_desc12: OnceLock<[u8; 16]>,
    pub(crate) scaler_desc: OnceLock<[u8; 56]>,
    pub(crate) inner: Mutex<MnObjInner>,
}

impl MnObj {
    fn ensure_shared_recorder(&self) -> Arc<AtomicU64> {
        let arc = self
            .shared_recorder
            .get_or_init(|| Arc::new(AtomicU64::new(self.recorder.load(Ordering::Relaxed))))
            .clone();
        self.recorder_ptr
            .store(Arc::as_ptr(&arc).cast_mut(), Ordering::Release);
        arc
    }
}

#[derive(Default)]
pub(crate) struct FxHasher(u64);

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            self.mix(w);
            i += 8;
        }
        if i < bytes.len() {
            let mut tail = [0u8; 8];
            tail[..bytes.len() - i].copy_from_slice(&bytes[i..]);
            self.mix(u64::from_ne_bytes(tail));
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

type FxBuildHasher = BuildHasherDefault<FxHasher>;

static OBJS: OnceLock<Mutex<HashMap<u64, SendPtr<MnObj>, FxBuildHasher>>> = OnceLock::new();
static LOGGED_NO_IFACE: AtomicI32 = AtomicI32::new(0);

#[inline]
pub(crate) fn objs_map() -> &'static Mutex<HashMap<u64, SendPtr<MnObj>, FxBuildHasher>> {
    OBJS.get_or_init(|| Mutex::new(HashMap::with_hasher(FxBuildHasher::default())))
}

struct RecursiveMutexState {
    owner: Option<ThreadId>,
    depth: usize,
}

struct RecursiveMutex {
    state: Mutex<RecursiveMutexState>,
    cvar: Condvar,
}

impl RecursiveMutex {
    const fn new() -> Self {
        Self {
            state: Mutex::new(RecursiveMutexState {
                owner: None,
                depth: 0,
            }),
            cvar: Condvar::new(),
        }
    }

    fn lock(&self) {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.owner.is_some() && guard.owner != Some(me) {
            guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        guard.owner = Some(me);
        guard.depth += 1;
    }

    fn unlock(&self) {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.owner == Some(me) && guard.depth > 0 {
            guard.depth -= 1;
            if guard.depth == 0 {
                guard.owner = None;
                self.cvar.notify_one();
            }
        }
    }
}

struct RecursiveMutexGuard<'a> {
    lock: &'a RecursiveMutex,
}

impl<'a> RecursiveMutexGuard<'a> {
    fn lock(lock: &'a RecursiveMutex) -> Self {
        lock.lock();
        Self { lock }
    }
}

impl Drop for RecursiveMutexGuard<'_> {
    fn drop(&mut self) {
        self.lock.unlock();
    }
}

static MULTITHREAD: RecursiveMutex = RecursiveMutex::new();
static ENTERED: AtomicI32 = AtomicI32::new(0);

#[inline]
fn next_thread_token() -> u64 {
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static TOKEN: Cell<u64> = const { Cell::new(0) };
    }
    TOKEN.with(|cell| {
        let t = cell.get();
        if t != 0 {
            t
        } else {
            let fresh = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
            cell.set(fresh);
            fresh
        }
    })
}

/// Computes the widest derived interface index that `o` answers at its own pointer for `k`.
pub(crate) fn widest(o: &MnObj, k: i32) -> i32 {
    let mut best = k;
    let mut depth = 0;
    let count = cb_iface_count().min(MAX_IFACES as i32);
    for j in 0..count {
        if !has_bit(&o.answers, j) || has_bit(&o.moved, j) {
            continue;
        }
        let mut d = 0;
        let mut b = j;
        while b >= 0 && b != k {
            d += 1;
            b = cb_iface_base(b);
        }
        if b == k && d > depth {
            best = j;
            depth = d;
        }
    }
    best
}

/// Returns (lazily allocating) the proxy pointer for interface index `k` on `o`.
///
/// # Safety
/// `o` must point to a live `MnObj`.
pub(crate) unsafe fn proxy_of(o: *mut MnObj, k: i32) -> *mut MnProxy {
    if o.is_null() || k < 0 || (k as usize) >= MAX_IFACES {
        return ptr::null_mut();
    }
    let idx = k as usize;
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `o` is a live `MnObj`.
    let obj = unsafe { &*o };
    if k == obj.created {
        let primary = obj.primary_proxy.load(Ordering::Acquire);
        if !primary.is_null() {
            return primary;
        }
    }
    let mut guard = obj.inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard.proxies.len() <= idx {
        guard.proxies.resize(idx + 1, SendPtr(ptr::null_mut()));
    }
    if guard.proxies[idx].0.is_null() {
        let vtbl = cb_vtable_of(widest(obj, k));
        let px = Box::into_raw(Box::new(MnProxy {
            vtbl,
            magic: MN_PROXY_MAGIC,
            iface: k,
            handle: obj.handle,
            obj: o.cast(),
        }));
        guard.proxies[idx] = SendPtr(px);
        if k == obj.created {
            obj.primary_proxy.store(px, Ordering::Release);
        }
    }
    guard.proxies[idx].0
}

/// Creates a new `MnObj` for `handle`, inserts it into `OBJS`, and returns it.
fn create_object(
    handle: u64,
    mut k: i32,
    answers_opt: Option<&[u64; MN_D3D_MASK_WORDS]>,
    moved_opt: Option<&[u64; MN_D3D_MASK_WORDS]>,
) -> *mut MnObj {
    let mut answers = answers_opt.copied().unwrap_or([0; MN_D3D_MASK_WORDS]);
    let mut moved = moved_opt.copied().unwrap_or([0; MN_D3D_MASK_WORDS]);
    let count = cb_iface_count().clamp(0, MAX_IFACES as i32);
    if k < 0 {
        for i in 0..count {
            if has_bit(&answers, i) {
                k = i;
                break;
            }
        }
    }
    if k < 0 {
        k = 0;
    }
    set_bit(&mut answers, k);
    clear_bit(&mut moved, k);

    let obj = Box::into_raw(Box::new(MnObj {
        refs: AtomicI32::new(1),
        handle,
        created: k,
        answers,
        moved,
        root: AtomicU64::new(0),
        primary_proxy: AtomicPtr::new(ptr::null_mut()),
        alloc: AtomicU64::new(0),
        heap_start: AtomicU64::new(0),
        span_idx: AtomicU32::new(u32::MAX),
        pace: AtomicPtr::new(ptr::null_mut()),
        mirror: AtomicPtr::new(ptr::null_mut()),
        latency: AtomicU32::new(0),
        recorder: AtomicU64::new(0),
        shared_recorder: OnceLock::new(),
        recorder_ptr: AtomicPtr::new(ptr::null_mut()),
        covered: AtomicI8::new(0),
        gpu_va: AtomicU64::new(0),
        gpu_heap_start: AtomicU64::new(0),
        mapped_buf_ptr: AtomicUsize::new(0),
        list_state: AtomicU8::new(LIST_STATE_UNKNOWN),
        list_alloc: AtomicU64::new(0),
        alloc_tracked: AtomicBool::new(false),
        alloc_recording: AtomicBool::new(false),
        alloc_last_op: AtomicU64::new(0),
        scaler_validated: AtomicBool::new(false),
        blob: OnceLock::new(),
        frequency: AtomicU64::new(0),
        desc12: OnceLock::new(),
        desc12_1: OnceLock::new(),
        queue_desc12: OnceLock::new(),
        heap_desc12: OnceLock::new(),
        scaler_desc: OnceLock::new(),
        inner: Mutex::new(MnObjInner::new()),
    }));

    let mut map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(handle, SendPtr(obj));
    obj
}

/// Increments and returns a strong `MnObj` pointer for the root of `proxy` (or `proxy`'s own object).
///
/// # Safety
/// `proxy` must be a valid `MnProxy` pointing to a live `MnObj`.
pub(crate) unsafe fn hold_root(proxy: *mut MnProxy) -> *mut MnObj {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `proxy` and its `obj` are live.
    let o = unsafe { (*proxy).obj.cast::<MnObj>() };
    // SAFETY: [Category 3/4 — Dereference] `o` is live while caller holds `proxy`.
    let root_handle = unsafe { (*o).root.load(Ordering::Acquire) };
    if root_handle == 0 {
        // SAFETY: [Category 3/4 — Dereference] `o` is live.
        unsafe { (*o).refs.fetch_add(1, Ordering::Relaxed) };
        return o;
    }
    let map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&SendPtr(root_obj)) = map.get(&root_handle) {
        // SAFETY: [Category 3/4 — Dereference] `root_obj` is in `OBJS` under lock.
        if unsafe { (*root_obj).refs.load(Ordering::Acquire) } > 0 {
            // SAFETY: [Category 3/4 — Dereference] Incrementing refcount before dropping `OBJS`.
            unsafe { (*root_obj).refs.fetch_add(1, Ordering::Relaxed) };
            return root_obj;
        }
    }
    drop(map);
    // SAFETY: [Category 3/4 — Dereference] Fallback to `o` itself.
    unsafe { (*o).refs.fetch_add(1, Ordering::Relaxed) };
    o
}

#[allow(dead_code)]
pub(crate) struct HeldObj {
    pub(crate) ptr: *mut MnObj,
    held_ref: bool,
}

impl core::ops::Deref for HeldObj {
    type Target = MnObj;

    #[inline]
    fn deref(&self) -> &MnObj {
        // SAFETY: `self.ptr` is kept live by the caller's proxy or an incremented refcount.
        unsafe { &*self.ptr }
    }
}

impl Drop for HeldObj {
    #[inline]
    fn drop(&mut self) {
        if self.held_ref && !self.ptr.is_null() {
            // SAFETY: `self.held_ref` indicates we incremented `refs` on `self.ptr`.
            unsafe { release_obj(self.ptr) };
        }
    }
}

/// Resolves the root `MnObj` of `proxy` (following `o.root != 0` for companion proxies such as
/// `IMTLD3D12CommandListExt`), holding a reference if resolved through `OBJS`.
///
/// # Safety
/// `proxy` must be a valid `MnProxy` pointing to a live `MnObj`.
#[allow(dead_code)]
pub(crate) unsafe fn root_obj_of(proxy: *mut MnProxy) -> HeldObj {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `proxy` and its `obj` are live.
    let o = unsafe { (*proxy).obj.cast::<MnObj>() };
    // SAFETY: [Category 3/4 — Dereference] `o` is live while caller holds `proxy`.
    if unsafe { (*o).root.load(Ordering::Acquire) } == 0 {
        return HeldObj {
            ptr: o,
            held_ref: false,
        };
    }
    HeldObj {
        // SAFETY: [Category 3/4 — Dereference] `proxy` is live.
        ptr: unsafe { hold_root(proxy) },
        held_ref: true,
    }
}

/// Looks up and retains a live `MnObj` in `OBJS` by host `handle`, or returns `None`.
#[allow(dead_code)]
pub(crate) fn hold_by_handle(handle: u64) -> Option<HeldObj> {
    if handle == 0 {
        return None;
    }
    let map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
    let &SendPtr(obj) = map.get(&handle)?;
    // SAFETY: [Category 3/4 — Dereference] `obj` is in `OBJS` under lock.
    if unsafe { (*obj).refs.load(Ordering::Acquire) } > 0 {
        // SAFETY: [Category 3/4 — Dereference] Incrementing refcount before dropping `OBJS`.
        unsafe { (*obj).refs.fetch_add(1, Ordering::Relaxed) };
        Some(HeldObj {
            ptr: obj,
            held_ref: true,
        })
    } else {
        None
    }
}

/// Decrements `o`'s reference count and tears it down outside all locks on the final release.
///
/// # Safety
/// `o` must point to a live `MnObj` (or be null, which returns 0).
pub(crate) unsafe fn release_obj(o: *mut MnObj) -> u32 {
    if o.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `o` is live with refcount >= 1.
    let prev = unsafe { (*o).refs.fetch_sub(1, Ordering::AcqRel) };
    let n = prev - 1;
    if n != 0 {
        return n as u32;
    }

    let handle = {
        let mut map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: [Category 3/4 — Dereference] Recheck under `OBJS` before removal.
        let cur = unsafe { (*o).refs.load(Ordering::Acquire) };
        if cur != 0 {
            return cur as u32;
        }
        // SAFETY: [Category 3/4 — Dereference] `o` is uniquely dead now.
        let h = unsafe { (*o).handle };
        map.remove(&h);
        h
    };

    // SAFETY: [Category 3/4 — Dereference] `o` is exclusively owned by this teardown path.
    let span_idx = unsafe { (*o).span_idx.swap(u32::MAX, Ordering::AcqRel) };
    super::descriptors::release_heap_span(span_idx);
    // SAFETY: [Category 3/4 — Dereference] `o` is exclusively owned by this teardown path.
    let pace = unsafe { (*o).pace.swap(ptr::null_mut(), Ordering::AcqRel) };

    let (release_list, companions, wsi_saved, proxies) = {
        // SAFETY: [Category 3/4 — Dereference] `o` is exclusively owned by this teardown path.
        let mut guard = unsafe { (*o).inner.lock().unwrap_or_else(|e| e.into_inner()) };
        let mut rel: Vec<SendPtr<c_void>> = Vec::new();
        for entry in guard.private_data.drain(..) {
            if entry.is_iface && !entry.iface.0.is_null() {
                rel.push(entry.iface);
            }
        }
        for buf in guard.sc_buffers.drain(..) {
            if !buf.0.is_null() {
                rel.push(buf);
            }
        }
        if !guard.idle.0.is_null() {
            rel.push(guard.idle);
            guard.idle = SendPtr(ptr::null_mut());
        }
        let comps = core::mem::take(&mut guard.companions);
        let wsi_saved = guard.wsi_saved.0;
        guard.wsi_saved = SendPtr(ptr::null_mut());
        let proxies = core::mem::take(&mut guard.proxies);
        (rel, comps, wsi_saved, proxies)
    };

    // Invoke all external callbacks strictly outside all locks.
    for u in release_list {
        cb_com_release(u.0);
    }
    let mut rel_handle = handle;
    cb_d3d_call(MN_D3D_OP_RELEASE, 0, (&raw mut rel_handle).cast());
    cb_end_pacing(pace);
    cb_free_wsi_saved(wsi_saved);
    for (_, comp_obj) in companions {
        // SAFETY: [Category 3/4 — Dereference] Each companion has one reference held by `o`.
        unsafe { release_obj(comp_obj.0) };
    }
    // `primary_proxy` aliases `proxies[created]`; cleared to avoid any dangling alias before drop.
    unsafe { (*o).primary_proxy.store(ptr::null_mut(), Ordering::Relaxed) };
    for p in proxies {
        if !p.0.is_null() {
            // SAFETY: [Category 7 — Allocation] Each proxy was allocated via `Box::into_raw`.
            unsafe { drop(Box::from_raw(p.0)) };
        }
    }
    // SAFETY: [Category 7 — Allocation] `o` was allocated via `Box::into_raw`.
    unsafe { drop(Box::from_raw(o)) };
    0
}

pub(crate) unsafe fn query_interface_by_index(
    this: *mut MnProxy,
    k: i32,
    riid: *const c_void,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `this` and `out` are valid.
    let o_ptr = unsafe { (*this).obj.cast::<MnObj>() };
    // SAFETY: [Category 3/4 — Dereference] `o_ptr` is live while caller holds `this`.
    let o = unsafe { &*o_ptr };
    if !has_bit(&o.answers, k) {
        if LOGGED_NO_IFACE.fetch_add(1, Ordering::Relaxed) < 32 && !riid.is_null() {
            // SAFETY: [Category 3/4 — Dereference] `riid` points to 16 bytes when non-null.
            let b = unsafe { &*riid.cast::<[u8; 16]>() };
            // SAFETY: [Category 3/4 — Dereference] `this` is valid.
            let iface_name = cb_iface_name(unsafe { (*this).iface });
            eprintln!(
                "mn-d3d: {iface_name}: no interface {:02x}{:02x}{:02x}{:02x}-...",
                b[3], b[2], b[1], b[0]
            );
        }
        return E_NOINTERFACE;
    }
    if !has_bit(&o.moved, k) {
        o.refs.fetch_add(1, Ordering::AcqRel);
        // SAFETY: [Category 3/6 — Dereference] `out` is valid and writable.
        unsafe { *out = proxy_of(o_ptr, k).cast() };
        return S_OK;
    }

    let mut have: *mut MnObj = ptr::null_mut();
    {
        let guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
        for &(_, SendPtr(comp_ptr)) in &guard.companions {
            // SAFETY: [Category 3/4 — Dereference] Companion `MnObj` is held alive by `o`.
            let comp = unsafe { &*comp_ptr };
            if has_bit(&comp.answers, k) && !has_bit(&comp.moved, k) {
                comp.refs.fetch_add(1, Ordering::AcqRel);
                have = comp_ptr;
                break;
            }
        }
    }
    if !have.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `have` has an incremented refcount and `out` is writable.
        unsafe { *out = proxy_of(have, k).cast() };
        return S_OK;
    }

    if riid.is_null() {
        return E_NOINTERFACE;
    }
    let mut q = MnD3dQueryArgs {
        handle: o.handle,
        // SAFETY: [Category 3/4 — Dereference] `riid` points to 16 bytes.
        iid: unsafe { *riid.cast::<[u8; 16]>() },
        ..MnD3dQueryArgs::default()
    };
    let s = cb_d3d_call(MN_D3D_OP_QUERY, 0, (&raw mut q).cast());
    let hr = if s != 0 { d3d_hr(s) } else { q.hr };
    if hr < 0 || q.out == 0 {
        return if hr < 0 { hr } else { E_NOINTERFACE };
    }
    // SAFETY: [Category 8 — FFI] `q.ifaces` has 9 elements.
    let p = unsafe { mn_proxy_out(q.out, k, ptr::null(), q.ifaces.as_ptr()) }.cast::<MnProxy>();
    // SAFETY: [Category 3/6 — Dereference] `out` is valid and writable.
    unsafe { *out = p.cast() };
    if p.is_null() {
        return E_NOINTERFACE;
    }
    // SAFETY: [Category 3/4 — Dereference] `p` is newly returned proxy.
    let p_obj = unsafe { (*p).obj.cast::<MnObj>() };
    // SAFETY: [Category 3/4 — Dereference] Check whether `mn_proxy_out` reused an existing object.
    if unsafe { (*p_obj).handle } != q.out {
        return S_OK;
    }
    let parent_root = o.root.load(Ordering::Acquire);
    let arc = o.ensure_shared_recorder();
    let rec_ptr = Arc::as_ptr(&arc).cast_mut();
    // SAFETY: [Category 3/4 — Dereference] Set companion root and shared recorder slot.
    unsafe {
        (*p_obj).root.store(
            if parent_root != 0 {
                parent_root
            } else {
                o.handle
            },
            Ordering::Release,
        );
        if (*p_obj).shared_recorder.set(arc).is_ok() {
            (*p_obj).recorder_ptr.store(rec_ptr, Ordering::Release);
        }
    }
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: [Category 3/4 — Dereference] `o` holds one companion reference for its lifetime.
    unsafe { (*p_obj).refs.fetch_add(1, Ordering::AcqRel) };
    guard.companions.push((k, SendPtr(p_obj)));
    S_OK
}

/// Returns or creates a guest proxy for a newly returned host object (`mn_proxy_out`).
///
/// # Safety
/// `ifaces` must point to 9 `u64` words (`2 * MN_D3D_MASK_WORDS + 1`). If `riid` is non-null, it
/// must point to 16 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_out(
    handle: u64,
    iface: i32,
    riid: *const c_void,
    ifaces: *const u64,
) -> *mut c_void {
    #[cfg(all(not(test), feature = "proxy"))]
    super::hooks::init_proxy_core();
    if ifaces.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees 9 `u64` words at `ifaces`.
    let ifaces_slice = unsafe { core::slice::from_raw_parts(ifaces, 2 * MN_D3D_MASK_WORDS + 1) };
    let k = if iface >= 0 {
        iface
    } else if !riid.is_null() {
        cb_iface_of_iid(riid)
    } else {
        -1
    };

    let mut have: *mut MnObj = ptr::null_mut();
    let first = ifaces_slice[2 * MN_D3D_MASK_WORDS];
    if first != 0 && first != handle {
        let map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&SendPtr(o_ptr)) = map.get(&first) {
            // SAFETY: [Category 3/4 — Dereference] `o_ptr` is protected by `OBJS`.
            let o = unsafe { &*o_ptr };
            if o.refs.load(Ordering::Acquire) > 0
                && (k < 0 || (has_bit(&o.answers, k) && !has_bit(&o.moved, k)))
            {
                o.refs.fetch_add(1, Ordering::AcqRel);
                have = o_ptr;
            }
        }
    }

    if !have.is_null() {
        let mut release_h = handle;
        cb_d3d_call(MN_D3D_OP_RELEASE, 0, (&raw mut release_h).cast());
        // SAFETY: [Category 3/4 — Dereference] `have` has an incremented reference.
        let target_k = if k < 0 { unsafe { (*have).created } } else { k };
        // SAFETY: [Category 3/4 — Dereference] `have` is live.
        return unsafe { proxy_of(have, target_k) }.cast();
    }

    let mut answers = [0u64; MN_D3D_MASK_WORDS];
    let mut moved = [0u64; MN_D3D_MASK_WORDS];
    answers.copy_from_slice(&ifaces_slice[..MN_D3D_MASK_WORDS]);
    moved.copy_from_slice(&ifaces_slice[MN_D3D_MASK_WORDS..2 * MN_D3D_MASK_WORDS]);
    let obj = create_object(handle, k, Some(&answers), Some(&moved));
    // SAFETY: [Category 3/4 — Dereference] `obj` is newly created with refcount 1.
    let created = unsafe { (*obj).created };
    // SAFETY: [Category 3/4 — Dereference] `obj` is live.
    unsafe { proxy_of(obj, created) }.cast()
}

/// Returns a referenced proxy for an existing guest object by `handle` (`mn_proxy_known`).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_known(handle: u64, iface: i32) -> *mut c_void {
    #[cfg(all(not(test), feature = "proxy"))]
    super::hooks::init_proxy_core();
    if handle == 0 {
        return ptr::null_mut();
    }
    let mut have: *mut MnObj = ptr::null_mut();
    {
        let map = objs_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&SendPtr(o_ptr)) = map.get(&handle) {
            // SAFETY: [Category 3/4 — Dereference] `o_ptr` is protected by `OBJS`.
            let o = unsafe { &*o_ptr };
            if o.refs.load(Ordering::Acquire) > 0 {
                o.refs.fetch_add(1, Ordering::AcqRel);
                have = o_ptr;
            }
        }
    }
    if have.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `have` has an incremented refcount.
    let o = unsafe { &*have };
    let target_k = if iface >= 0 && has_bit(&o.answers, iface) {
        iface
    } else {
        o.created
    };
    // SAFETY: [Category 3/4 — Dereference] `have` is live.
    unsafe { proxy_of(have, target_k) }.cast()
}

/// Implements COM `IUnknown::QueryInterface` for guest proxies (`mn_px_QueryInterface`).
///
/// # Safety
/// `this` must be a valid `MnProxy`. If `riid` is non-null, it must point to 16 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_query_interface(
    this: *mut MnProxy,
    riid: *const c_void,
    out: *mut *mut c_void,
) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: [Category 3/6 — Dereference] `out` is non-null and writable.
    unsafe { *out = ptr::null_mut() };
    if this.is_null() || riid.is_null() {
        return E_NOINTERFACE;
    }
    // SAFETY: [Category 3/4 — Dereference] `riid` points to a 16-byte `GUID`.
    let guid = unsafe { core::ptr::read_unaligned(riid.cast::<MnGuid>()) };
    // SAFETY: [Category 3/4 — Dereference] `this` and its `obj` are live.
    let o_ptr = unsafe { (*this).obj.cast::<MnObj>() };
    // SAFETY: [Category 3/4 — Dereference] `o_ptr` is live.
    let o = unsafe { &*o_ptr };

    if guid == PROXY_IID {
        o.refs.fetch_add(1, Ordering::AcqRel);
        // SAFETY: [Category 3/6 — Dereference] `out` is writable.
        unsafe { *out = this.cast() };
        return S_OK;
    }

    let unknown = guid == UNKNOWN_IID;
    let root = o.root.load(Ordering::Acquire);
    if unknown && root != 0 {
        let known = mn_proxy_known(root, -1);
        if !known.is_null() {
            // SAFETY: [Category 3/6 — Dereference] `out` is writable.
            unsafe { *out = known };
            return S_OK;
        }
    }

    let k = if unknown {
        o.created
    } else {
        cb_iface_of_iid(riid)
    };
    // SAFETY: [Category 3/4 — Dereference] `this`, `riid`, `out` are validated.
    unsafe { query_interface_by_index(this, k, riid, out) }
}

/// Implements COM `IUnknown::AddRef` for guest proxies (`mn_px_AddRef`).
///
/// # Safety
/// `this` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_add_ref(this: *mut MnProxy) -> u32 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `this` points to a live `MnProxy` and `MnObj`.
    let o = unsafe { &*((*this).obj.cast::<MnObj>()) };
    (o.refs.fetch_add(1, Ordering::AcqRel) + 1) as u32
}

/// Implements COM `IUnknown::Release` for guest proxies (`mn_px_Release`).
///
/// # Safety
/// `this` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_release(this: *mut MnProxy) -> u32 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `this` points to a live `MnObj`.
    unsafe { release_obj((*this).obj.cast::<MnObj>()) }
}

/// Returns the host handle stored in `proxy`, or `0` if null.
///
/// # Safety
/// If `proxy` is non-null, it must be readable as `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_handle(proxy: *const MnProxy) -> u64 {
    if proxy.is_null() {
        0
    } else {
        // SAFETY: [Category 3/4 — Dereference] Caller guarantees readable `MnProxy`.
        unsafe { (*proxy).handle }
    }
}

/// Returns the interface index stored in `proxy`, or `-1` if null.
///
/// # Safety
/// If `proxy` is non-null, it must be readable as `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_iface(proxy: *const MnProxy) -> i32 {
    if proxy.is_null() {
        -1
    } else {
        // SAFETY: [Category 3/4 — Dereference] Caller guarantees readable `MnProxy`.
        unsafe { (*proxy).iface }
    }
}

/// Acquires the global `ID3D11Multithread` recursive lock (`mt_enter`).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_mt_enter() {
    MULTITHREAD.lock();
    ENTERED.fetch_add(1, Ordering::SeqCst);
}

/// Releases the global `ID3D11Multithread` recursive lock (`mt_leave`).
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_mt_leave() {
    ENTERED.fetch_sub(1, Ordering::SeqCst);
    MULTITHREAD.unlock();
}

/// Returns `1` if any thread is currently inside `ID3D11Multithread::Enter`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_proxy_mt_entered() -> u8 {
    u8::from(ENTERED.load(Ordering::Acquire) > 0)
}

unsafe fn is_excluded(
    proxy: *mut MnProxy,
    get_ctx_type: Option<unsafe extern "C" fn(*mut MnProxy) -> u32>,
) -> bool {
    thread_local! {
        static ASKING: Cell<bool> = const { Cell::new(false) };
    }
    if proxy.is_null() {
        return false;
    }
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `proxy` and its `MnObj` are live.
    let o = unsafe { &*((*proxy).obj.cast::<MnObj>()) };
    let c = o.covered.load(Ordering::Relaxed);
    if c != 0 {
        return c > 0;
    }
    if ASKING.with(Cell::get) {
        return false;
    }
    let mut yes = find_iface_by_name("ID3D10Device").is_some_and(|id| has_bit(&o.answers, id));
    if !yes && find_iface_by_name("ID3D11DeviceContext").is_some_and(|id| has_bit(&o.answers, id)) {
        if let Some(cb) = get_ctx_type {
            ASKING.with(|a| a.set(true));
            // SAFETY: [Category 8 — FFI] `cb` queries `ID3D11DeviceContext::GetType` outside locks.
            yes = unsafe { cb(proxy) } == D3D11_DEVICE_CONTEXT_IMMEDIATE;
            ASKING.with(|a| a.set(false));
        }
    }
    o.covered.store(if yes { 1 } else { -1 }, Ordering::Relaxed);
    yes
}

unsafe fn record_with_flags(
    this: *mut MnProxy,
    id: u32,
    extra_flags: u32,
    params: *mut c_void,
    get_ctx_type: Option<unsafe extern "C" fn(*mut MnProxy) -> u32>,
) -> (i32, bool) {
    if this.is_null() {
        return (super::E_INVALIDARG, false);
    }
    // SAFETY: [Category 3/4 — Dereference] `this` is live.
    let _mt_guard =
        if ENTERED.load(Ordering::Acquire) > 0 && unsafe { is_excluded(this, get_ctx_type) } {
            Some(RecursiveMutexGuard::lock(&MULTITHREAD))
        } else {
            None
        };

    let me = next_thread_token();
    // SAFETY: [Category 3/4 — Dereference] `this` and its `MnObj` are live.
    let o = unsafe { &*(*this).obj.cast::<MnObj>() };
    let shared = o.recorder_ptr.load(Ordering::Acquire);
    let rec: &AtomicU64 = if !shared.is_null() {
        // SAFETY: `o.shared_recorder` owns a strong `Arc<AtomicU64>` to `shared` for `o`'s entire lifetime.
        unsafe { &*shared }
    } else {
        &o.recorder
    };
    let prev = rec.load(Ordering::Relaxed);
    let handoff = if prev == me {
        false
    } else {
        rec.swap(me, Ordering::Relaxed) != me
    };

    let flags = if handoff { MN_D3D_ARG_HANDOFF } else { 0 } | extra_record_flags() | extra_flags;
    (cb_d3d_call(id, flags, params), handoff)
}

/// Records a command list method call with `extra_flags`, returning `(transport_status, handoff)`.
///
/// # Safety
/// `this` must be a valid `MnProxy` and `params` valid for `id`.
#[allow(dead_code)]
pub(crate) unsafe fn mn_proxy_record_flags(
    this: *mut MnProxy,
    id: u32,
    extra_flags: u32,
    params: *mut c_void,
) -> (i32, bool) {
    // SAFETY: Caller guarantees `this` and `params` are valid.
    unsafe { record_with_flags(this, id, extra_flags, params, None) }
}

/// Records a command list / context method call (`mn_d3d_record`), enforcing `ID3D11Multithread`
/// exclusion and computing `MN_D3D_ARG_HANDOFF` on thread transitions.
///
/// # Safety
/// `this` must be a valid `MnProxy` and `params` valid for `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_record(
    this: *mut MnProxy,
    id: u32,
    params: *mut c_void,
    get_ctx_type: Option<unsafe extern "C" fn(*mut MnProxy) -> u32>,
) -> i32 {
    // SAFETY: Caller guarantees `this` and `params` are valid.
    unsafe { record_with_flags(this, id, 0, params, get_ctx_type) }.0
}

/// Checks whether `ctx` supports `ID3D11DeviceContext4` and returns its current `idle` fence and next fence value.
///
/// # Safety
/// `ctx`, `out_fence`, and `out_value` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_take_idle_fence(
    ctx: *mut MnProxy,
    out_fence: *mut *mut c_void,
    out_value: *mut u64,
) -> u8 {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: [Category 3/4 — Dereference] `ctx` and `obj` are live.
    let o = unsafe { &*((*ctx).obj.cast::<MnObj>()) };
    let Some(k4) = find_iface_by_name("ID3D11DeviceContext4") else {
        return 0;
    };
    if !has_bit(&o.answers, k4) || has_bit(&o.moved, k4) {
        return 0;
    }
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.idle_value = guard.idle_value.saturating_add(1);
    if !out_fence.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `out_fence` is writable.
        unsafe { *out_fence = guard.idle.0 };
    }
    if !out_value.is_null() {
        // SAFETY: [Category 3/6 — Dereference] `out_value` is writable.
        unsafe { *out_value = guard.idle_value };
    }
    1
}

/// Installs `fence` as `ctx`'s idle fence if none is set yet; returns the winning fence pointer.
///
/// If another thread installed one first, the caller is responsible for releasing `fence` when
/// the returned pointer differs from `fence`.
///
/// # Safety
/// `ctx` must be a valid `MnProxy`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_install_idle_fence(
    ctx: *mut MnProxy,
    fence: *mut c_void,
) -> *mut c_void {
    if ctx.is_null() || fence.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `ctx` and `obj` are live.
    let o = unsafe { &*((*ctx).obj.cast::<MnObj>()) };
    let mut guard = o.inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard.idle.0.is_null() {
        guard.idle = SendPtr(fence);
    }
    guard.idle.0
}

/// Returns the proxy for interface `iface_name` on `proxy`'s `MnObj` (without incrementing refcount).
///
/// # Safety
/// `proxy` must be a valid `MnProxy` and `iface_name` a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_proxy_proxy_for_iface_name(
    proxy: *mut MnProxy,
    iface_name: *const c_char,
) -> *mut MnProxy {
    if proxy.is_null() || iface_name.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: [Category 10 — Bounds] Caller guarantees NUL-terminated `iface_name`.
    let Ok(name) = unsafe { CStr::from_ptr(iface_name) }.to_str() else {
        return ptr::null_mut();
    };
    let Some(k) = find_iface_by_name(name) else {
        return ptr::null_mut();
    };
    // SAFETY: [Category 3/4 — Dereference] `proxy` and `obj` are live.
    let o_ptr = unsafe { (*proxy).obj.cast::<MnObj>() };
    // SAFETY: [Category 3/4 — Dereference] `o_ptr` is live.
    let o = unsafe { &*o_ptr };
    if !has_bit(&o.answers, k) || has_bit(&o.moved, k) {
        return ptr::null_mut();
    }
    // SAFETY: [Category 3/4 — Dereference] `o_ptr` is live.
    unsafe { proxy_of(o_ptr, k) }
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;
    use crate::proxy::{mn_proxy_init_callbacks, MnProxyCallbacks};
    use core::sync::atomic::AtomicUsize;

    pub static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    pub static LAST_CALL_ID: AtomicU32 = AtomicU32::new(0);
    pub static LAST_CALL_FLAGS: AtomicU32 = AtomicU32::new(0);
    pub static RELEASED_HANDLES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    pub static COM_ADDREF_COUNT: AtomicUsize = AtomicUsize::new(0);
    pub static COM_RELEASE_COUNT: AtomicUsize = AtomicUsize::new(0);
    pub static END_PACING_COUNT: AtomicUsize = AtomicUsize::new(0);
    pub static FREE_WSI_COUNT: AtomicUsize = AtomicUsize::new(0);
    #[repr(transparent)]
    pub struct SyncVtable(pub [*const c_void; 4]);
    // SAFETY: Test vtable contains only null pointers.
    unsafe impl Sync for SyncVtable {}

    pub static VTABLE_DUMMY: SyncVtable = SyncVtable([ptr::null(); 4]);
    pub static LOCK_CHECK_FAILED: AtomicUsize = AtomicUsize::new(0);

    pub static IID_IFACE0: MnGuid = MnGuid {
        data1: 1,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    pub static IID_IFACE1: MnGuid = MnGuid {
        data1: 2,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    pub static IID_IFACE2: MnGuid = MnGuid {
        data1: 3,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    pub static IID_COMPANION: MnGuid = MnGuid {
        data1: 4,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    pub static IID_EXT2: MnGuid = MnGuid {
        data1: 5,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };

    unsafe extern "C" fn mock_iface_count() -> i32 {
        6
    }

    unsafe extern "C" fn mock_iface_base(iface: i32) -> i32 {
        match iface {
            1 => 0,
            2 => 1,
            _ => -1,
        }
    }

    unsafe extern "C" fn mock_iface_of_iid(iid: *const c_void) -> i32 {
        if iid.is_null() {
            return -1;
        }
        // SAFETY: Caller passes valid 16-byte IID.
        let g = unsafe { core::ptr::read_unaligned(iid.cast::<MnGuid>()) };
        if g == IID_IFACE0 {
            0
        } else if g == IID_IFACE1 {
            1
        } else if g == IID_IFACE2 {
            2
        } else if g == IID_COMPANION {
            3
        } else if g == IID_EXT2 {
            4
        } else {
            -1
        }
    }

    unsafe extern "C" fn mock_iface_name(iface: i32) -> *const c_char {
        match iface {
            0 => c"ID3D10Device".as_ptr(),
            1 => c"ID3D11DeviceContext".as_ptr(),
            2 => c"ID3D11DeviceContext4".as_ptr(),
            3 => c"IDXGIDevice1".as_ptr(),
            4 => c"IMTLD3D11ContextExt2".as_ptr(),
            5 => c"ID3D11CommandList".as_ptr(),
            _ => c"Unknown".as_ptr(),
        }
    }

    unsafe extern "C" fn mock_vtable_of(_derived: i32) -> *const *const c_void {
        (&raw const VTABLE_DUMMY).cast()
    }

    unsafe extern "C" fn mock_d3d_call(id: u32, flags: u32, params: *mut c_void) -> i32 {
        if objs_map().try_lock().is_err() {
            LOCK_CHECK_FAILED.fetch_add(1, Ordering::Relaxed);
        }
        CALL_COUNT.fetch_add(1, Ordering::Relaxed);
        LAST_CALL_ID.store(id, Ordering::Relaxed);
        LAST_CALL_FLAGS.store(flags, Ordering::Relaxed);
        if id == MN_D3D_OP_RELEASE && !params.is_null() {
            // SAFETY: `MN_D3D_OP_RELEASE` passes `*mut u64`.
            let h = unsafe { *params.cast::<u64>() };
            RELEASED_HANDLES.lock().unwrap().push(h);
        } else if id == MN_D3D_OP_QUERY && !params.is_null() {
            // SAFETY: `MN_D3D_OP_QUERY` passes `*mut MnD3dQueryArgs`.
            let q = unsafe { &mut *params.cast::<MnD3dQueryArgs>() };
            q.hr = S_OK;
            q.out = q.handle + 1000;
            q.ifaces[0] = 1 << 3;
        }
        0
    }

    unsafe extern "C" fn mock_com_addref(_ptr: *mut c_void) -> u32 {
        if objs_map().try_lock().is_err() {
            LOCK_CHECK_FAILED.fetch_add(1, Ordering::Relaxed);
        }
        COM_ADDREF_COUNT.fetch_add(1, Ordering::Relaxed) as u32 + 1
    }

    unsafe extern "C" fn mock_com_release(_ptr: *mut c_void) -> u32 {
        if objs_map().try_lock().is_err() {
            LOCK_CHECK_FAILED.fetch_add(1, Ordering::Relaxed);
        }
        COM_RELEASE_COUNT.fetch_add(1, Ordering::Relaxed) as u32 + 1
    }

    unsafe extern "C" fn mock_end_pacing(_p: *mut c_void) {
        if objs_map().try_lock().is_err() {
            LOCK_CHECK_FAILED.fetch_add(1, Ordering::Relaxed);
        }
        END_PACING_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn mock_free_wsi(_p: *mut c_void) {
        if objs_map().try_lock().is_err() {
            LOCK_CHECK_FAILED.fetch_add(1, Ordering::Relaxed);
        }
        FREE_WSI_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    pub fn install_mock_callbacks() {
        CALL_COUNT.store(0, Ordering::Relaxed);
        LAST_CALL_ID.store(0, Ordering::Relaxed);
        LAST_CALL_FLAGS.store(0, Ordering::Relaxed);
        RELEASED_HANDLES.lock().unwrap().clear();
        COM_ADDREF_COUNT.store(0, Ordering::Relaxed);
        COM_RELEASE_COUNT.store(0, Ordering::Relaxed);
        END_PACING_COUNT.store(0, Ordering::Relaxed);
        FREE_WSI_COUNT.store(0, Ordering::Relaxed);
        LOCK_CHECK_FAILED.store(0, Ordering::Relaxed);
        objs_map().lock().unwrap().clear();
        let cb = MnProxyCallbacks {
            iface_count: Some(mock_iface_count),
            iface_base: Some(mock_iface_base),
            iface_of_iid: Some(mock_iface_of_iid),
            iface_name: Some(mock_iface_name),
            vtable_of: Some(mock_vtable_of),
            d3d_call: Some(mock_d3d_call),
            com_addref: Some(mock_com_addref),
            com_release: Some(mock_com_release),
            end_pacing: Some(mock_end_pacing),
            free_wsi_saved: Some(mock_free_wsi),
        };
        unsafe { mn_proxy_init_callbacks(&raw const cb) };
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::*;
    use super::*;
    use crate::proxy::test_lock;

    #[test]
    fn proxy_out_deduplicates_first_handle_and_releases_new_handle() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = (1 << 0) | (1 << 1) | (1 << 2);
        let p1 = unsafe { mn_proxy_out(100, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        assert!(!p1.is_null());
        unsafe {
            assert_eq!((*p1).magic, MN_PROXY_MAGIC);
            assert_eq!((*p1).handle, 100);
            assert_eq!((*p1).iface, 0);
            // Widest derived interface is 2 (derived from 1 -> 0).
            assert_eq!((*p1).vtbl, (&raw const VTABLE_DUMMY).cast());
        }

        // Duplicate host object (`first` == 100) reuses existing MnObj and releases handle 101.
        ifaces[8] = 100;
        let p2 = unsafe { mn_proxy_out(101, 1, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();
        assert!(!p2.is_null());
        unsafe {
            assert_eq!((*p2).handle, 100);
            assert_eq!((*p2).iface, 1);
            assert_eq!((*p1).obj, (*p2).obj);
        }
        assert_eq!(*RELEASED_HANDLES.lock().unwrap(), vec![101]);

        unsafe {
            assert_eq!(mn_proxy_release(p2), 1);
            assert_eq!(mn_proxy_release(p1), 0);
        }
        assert_eq!(*RELEASED_HANDLES.lock().unwrap(), vec![101, 100]);
        assert_eq!(LOCK_CHECK_FAILED.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn query_interface_handles_same_ptr_companion_unknown_and_teardown() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = (1 << 0) | (1 << 1) | (1 << 3); // answers 0, 1, 3
        ifaces[4] = 1 << 3; // interface 3 moved to companion
        let p = unsafe { mn_proxy_out(200, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        // Same-pointer QI for iface 1.
        let mut out1: *mut c_void = ptr::null_mut();
        let hr1 =
            unsafe { mn_proxy_query_interface(p, (&raw const IID_IFACE1).cast(), &raw mut out1) };
        assert_eq!(hr1, S_OK);
        assert!(!out1.is_null());
        unsafe {
            assert_eq!((*out1.cast::<MnProxy>()).iface, 1);
            assert_eq!((*out1.cast::<MnProxy>()).obj, (*p).obj);
        }

        // Moved companion QI for iface 3: creates companion 1200 with root = 200.
        let mut comp1: *mut c_void = ptr::null_mut();
        let hrc1 = unsafe {
            mn_proxy_query_interface(p, (&raw const IID_COMPANION).cast(), &raw mut comp1)
        };
        assert_eq!(hrc1, S_OK);
        assert!(!comp1.is_null());
        let comp_px = comp1.cast::<MnProxy>();
        unsafe {
            assert_eq!((*comp_px).handle, 1200);
            let comp_obj = (*comp_px).obj.cast::<MnObj>();
            assert_eq!((*comp_obj).root.load(Ordering::Acquire), 200);
        }

        // Second companion QI returns cached companion without another MN_D3D_OP_QUERY.
        let calls_before = CALL_COUNT.load(Ordering::Relaxed);
        let mut comp2: *mut c_void = ptr::null_mut();
        let hrc2 = unsafe {
            mn_proxy_query_interface(p, (&raw const IID_COMPANION).cast(), &raw mut comp2)
        };
        assert_eq!(hrc2, S_OK);
        assert_eq!(comp1, comp2);
        assert_eq!(CALL_COUNT.load(Ordering::Relaxed), calls_before);

        // IUnknown QI on companion returns root's proxy (COM identity).
        let mut unk_out: *mut c_void = ptr::null_mut();
        let hr_unk = unsafe {
            mn_proxy_query_interface(comp_px, (&raw const UNKNOWN_IID).cast(), &raw mut unk_out)
        };
        assert_eq!(hr_unk, S_OK);
        assert_eq!(unk_out, p.cast());

        // Unsupported IID returns E_NOINTERFACE.
        let bad_iid = MnGuid {
            data1: 999,
            ..MnGuid::default()
        };
        let mut bad_out: *mut c_void = ptr::null_mut();
        assert_eq!(
            unsafe { mn_proxy_query_interface(p, (&raw const bad_iid).cast(), &raw mut bad_out) },
            E_NOINTERFACE
        );
        assert!(bad_out.is_null());

        // Attach pacing & wsi_saved to verify teardown invokes callbacks outside locks.
        unsafe {
            let o = &*((*p).obj.cast::<MnObj>());
            o.pace.store(0x1234usize as *mut c_void, Ordering::Release);
            let mut g = o.inner.lock().unwrap();
            g.wsi_saved = SendPtr(0x5678usize as *mut c_void);
        }

        unsafe {
            mn_proxy_release(unk_out.cast());
            mn_proxy_release(out1.cast());
            mn_proxy_release(comp1.cast());
            mn_proxy_release(comp2.cast());
            assert_eq!(mn_proxy_release(p), 0);
        }
        assert_eq!(END_PACING_COUNT.load(Ordering::Relaxed), 1);
        assert_eq!(FREE_WSI_COUNT.load(Ordering::Relaxed), 1);
        assert_eq!(*RELEASED_HANDLES.lock().unwrap(), vec![200, 1200]);
        assert_eq!(LOCK_CHECK_FAILED.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn multithread_recursive_lock_and_handoff_recording() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = 1 << 0; // ID3D10Device
        let p = unsafe { mn_proxy_out(300, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        // Re-entrant Enter on same thread must not deadlock when mn_proxy_record runs.
        mn_proxy_mt_enter();
        mn_proxy_mt_enter();
        assert_eq!(mn_proxy_mt_entered(), 1);
        let s1 = unsafe { mn_proxy_record(p, 42, ptr::null_mut(), None) };
        assert_eq!(s1, 0);
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);

        // Second call from same thread has no handoff.
        let s2 = unsafe { mn_proxy_record(p, 43, ptr::null_mut(), None) };
        assert_eq!(s2, 0);
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);

        mn_proxy_mt_leave();
        mn_proxy_mt_leave();
        assert_eq!(mn_proxy_mt_entered(), 0);

        // Call from another thread sets HANDOFF again.
        let p_addr = p as usize;
        std::thread::spawn(move || {
            let px = p_addr as *mut MnProxy;
            unsafe { mn_proxy_record(px, 44, ptr::null_mut(), None) };
        })
        .join()
        .unwrap();
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);

        unsafe {
            assert_eq!(mn_proxy_release(p), 0);
        }
    }

    #[test]
    fn companion_recording_tracks_root_and_survives_root_release() {
        let _guard = test_lock();
        install_mock_callbacks();

        let mut ifaces = [0u64; 9];
        ifaces[0] = (1 << 0) | (1 << 3);
        ifaces[4] = 1 << 3;
        let root_px =
            unsafe { mn_proxy_out(400, 0, ptr::null(), ifaces.as_ptr()) }.cast::<MnProxy>();

        let mut comp_out: *mut c_void = ptr::null_mut();
        assert_eq!(
            unsafe {
                mn_proxy_query_interface(
                    root_px,
                    (&raw const IID_COMPANION).cast(),
                    &raw mut comp_out,
                )
            },
            S_OK
        );
        let comp_px = comp_out.cast::<MnProxy>();
        unsafe {
            let root_obj = (*root_px).obj.cast::<MnObj>();
            let comp_obj = (*comp_px).obj.cast::<MnObj>();
            let root_rec = (*root_obj).recorder_ptr.load(Ordering::Acquire);
            assert!(!root_rec.is_null());
            assert_eq!((*comp_obj).recorder_ptr.load(Ordering::Acquire), root_rec);
        }

        // First record on root_px claims recorder for this thread; subsequent record on companion
        // shares the same Arc<AtomicU64> recorder without triggering a false handoff.
        assert_eq!(unsafe { mn_proxy_record(root_px, 42, ptr::null_mut(), None) }, 0);
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);
        assert_eq!(unsafe { mn_proxy_record(comp_px, 43, ptr::null_mut(), None) }, 0);
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);

        // Releasing root_px tears down root_obj; comp_obj keeps its own strong Arc<AtomicU64> safely.
        assert_eq!(unsafe { mn_proxy_release(root_px) }, 0);
        unsafe {
            let comp_obj = (*comp_px).obj.cast::<MnObj>();
            assert!(!(*comp_obj).recorder_ptr.load(Ordering::Acquire).is_null());
        }
        assert_eq!(unsafe { mn_proxy_record(comp_px, 44, ptr::null_mut(), None) }, 0);
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), 0);

        let comp_addr = comp_px as usize;
        std::thread::spawn(move || {
            let px = comp_addr as *mut MnProxy;
            unsafe { mn_proxy_record(px, 45, ptr::null_mut(), None) };
        })
        .join()
        .unwrap();
        assert_eq!(LAST_CALL_FLAGS.load(Ordering::Relaxed), MN_D3D_ARG_HANDOFF);

        assert_eq!(unsafe { mn_proxy_release(comp_px) }, 0);
    }
}
