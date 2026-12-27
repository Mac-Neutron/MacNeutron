//! Guest virtio-gpu Metal transport (`vm/metal/guest/transport.c`).

use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(not(target_arch = "x86"))]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{fence, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;

use crate::ring::{mn_ring_publish, mn_ring_reserve, mn_ring_view_init};
use crate::types::{
    AlignU64, DrmGemClose, DrmVirtgpuContextInit, DrmVirtgpuContextSetParam, DrmVirtgpuExecbuffer,
    DrmVirtgpuMap, DrmVirtgpuResourceCreateBlob, MnBlob, MnCtrl, MnRing, MnRingView,
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_VIRTGPU_CONTEXT_INIT, DRM_IOCTL_VIRTGPU_EXECBUFFER,
    DRM_IOCTL_VIRTGPU_MAP, DRM_IOCTL_VIRTGPU_RESOURCE_CREATE_BLOB, MN_ATTACHED, MN_CAPSET_DXMT,
    MN_CTRL_NOTIFY_WAIT, MN_CTRL_RING_ATTACH, MN_CTRL_RING_DETACH, MN_CTRL_WAIT, MN_CTRL_WAKE,
    MN_OP_BLOB_RELEASE, MN_OP_NOP, MN_OP_WM, MN_OP_WRAP, MN_PAGE, MN_REC_MAX, MN_REC_SUBMIT,
    MN_REC_SYNC, MN_RING_BLOB_BYTES, MN_TRAP_BLOB_ID, VIRTGPU_BLOB_FLAG_USE_MAPPABLE,
    VIRTGPU_BLOB_MEM_HOST3D, VIRTGPU_CONTEXT_PARAM_CAPSET_ID, VIRTGPU_CONTEXT_PARAM_NUM_RINGS,
    VIRTGPU_EXECBUF_FENCE_FD_OUT, VIRTGPU_EXECBUF_RING_IDX,
};

#[repr(C)]
struct ThreadRing {
    blob: MnBlob,
    v: MnRingView,
    head: u64,
    seq: u64,
    fence_idx: i32,
    drained: bool,
}

struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: Synchronized via `OPEN_LOCK` / `IDX_LOCK`.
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

static FD: AtomicI32 = AtomicI32::new(-1);
static NEXT_BLOB_ID: AtomicU64 = AtomicU64::new(1);
static TRAP_BLOB: SyncCell<MnBlob> = SyncCell::new(MnBlob {
    gem: 0,
    blob_id: AlignU64(0),
    size: AlignU64(0),
    ptr: ptr::null_mut(),
    low: 0,
});
static TRAP: AtomicPtr<u64> = AtomicPtr::new(ptr::null_mut());
static SPIN_US: AtomicU32 = AtomicU32::new(20);
static IDX_LOCK: SyncCell<libc::pthread_mutex_t> = SyncCell::new(libc::PTHREAD_MUTEX_INITIALIZER);
static OPEN_LOCK: SyncCell<libc::pthread_mutex_t> = SyncCell::new(libc::PTHREAD_MUTEX_INITIALIZER);
static IDX_USED: SyncCell<u64> = SyncCell::new(1);
static RING_KEY: SyncCell<libc::pthread_key_t> = SyncCell::new(0);
static RING_KEY_INIT: AtomicI32 = AtomicI32::new(0);
static SPIN_PARSED: AtomicI32 = AtomicI32::new(0);

thread_local! {
    static TR: Cell<*mut ThreadRing> = const { Cell::new(ptr::null_mut()) };
}

type NtAllocFn = unsafe extern "C" fn(
    process: *mut c_void,
    addr: *mut *mut c_void,
    zero_bits: usize,
    size: *mut usize,
    alloc_type: u32,
    protect: u32,
) -> i32;
type NtFreeFn = unsafe extern "C" fn(
    process: *mut c_void,
    addr: *mut *mut c_void,
    size: *mut usize,
    free_type: u32,
) -> i32;
#[cfg(not(target_arch = "x86"))]
type NtQueryFn = unsafe extern "C" fn(cls: u32, info: *mut c_void, size: u32, ret: *mut u32) -> i32;

struct NtSyms {
    alloc: Option<NtAllocFn>,
    free: Option<NtFreeFn>,
    #[cfg(not(target_arch = "x86"))]
    query: Option<NtQueryFn>,
}

static NT_SYMS: OnceLock<NtSyms> = OnceLock::new();

unsafe fn resolve_sym<F>(ntdll_handle: *mut c_void, name: &core::ffi::CStr) -> Option<F> {
    // SAFETY: Caller passes a valid C symbol name.
    unsafe {
        let mut sym = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        if sym.is_null() && !ntdll_handle.is_null() {
            sym = libc::dlsym(ntdll_handle, name.as_ptr());
        }
        if sym.is_null() {
            None
        } else {
            Some(core::mem::transmute_copy(&sym))
        }
    }
}

fn nt_syms() -> &'static NtSyms {
    NT_SYMS.get_or_init(|| {
        // SAFETY: `dlopen` with `RTLD_NOLOAD | RTLD_LAZY` only queries an already-loaded `ntdll.so`.
        unsafe {
            let ntdll = libc::dlopen(c"ntdll.so".as_ptr(), libc::RTLD_NOLOAD | libc::RTLD_LAZY);
            NtSyms {
                alloc: resolve_sym::<NtAllocFn>(ntdll, c"NtAllocateVirtualMemory"),
                free: resolve_sym::<NtFreeFn>(ntdll, c"NtFreeVirtualMemory"),
                #[cfg(not(target_arch = "x86"))]
                query: resolve_sym::<NtQueryFn>(ntdll, c"NtQuerySystemInformation"),
            }
        }
    })
}

const CURRENT_PROCESS: *mut c_void = usize::MAX as *mut c_void;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_READWRITE: u32 = 0x04;

#[inline]
fn last_errno() -> i32 {
    // SAFETY: `__errno_location()` always returns a valid thread-local `errno` pointer.
    unsafe { *libc::__errno_location() }
}

fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: Valid stack `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

unsafe fn ctrl(
    msg_type: u32,
    ring_blob: u64,
    arg: u64,
    ring_idx: u32,
    fence_fd: Option<&mut i32>,
) -> i32 {
    let c = MnCtrl {
        msg_type,
        reserved: 0,
        ring_blob: AlignU64(ring_blob),
        arg: AlignU64(arg),
    };
    let mut eb = DrmVirtgpuExecbuffer {
        flags: 0,
        size: size_of::<MnCtrl>() as u32,
        command: AlignU64((&raw const c) as usize as u64),
        bo_handles: AlignU64(0),
        num_bo_handles: 0,
        fence_fd: -1,
        ring_idx: 0,
        syncobj_stride: 0,
        num_in_syncobjs: 0,
        num_out_syncobjs: 0,
        in_syncobjs: AlignU64(0),
        out_syncobjs: AlignU64(0),
    };
    if fence_fd.is_some() {
        eb.flags = VIRTGPU_EXECBUF_RING_IDX | VIRTGPU_EXECBUF_FENCE_FD_OUT;
        eb.ring_idx = ring_idx;
    }
    // SAFETY: Valid `eb` pointer for `DRM_IOCTL_VIRTGPU_EXECBUFFER`.
    if unsafe {
        libc::ioctl(
            FD.load(Ordering::Relaxed),
            DRM_IOCTL_VIRTGPU_EXECBUFFER as _,
            &raw mut eb,
        )
    } != 0
    {
        return -last_errno();
    }
    if let Some(out) = fence_fd {
        *out = eb.fence_fd;
    }
    0
}

fn zero_bits() -> usize {
    #[cfg(target_arch = "x86")]
    {
        0
    }
    #[cfg(not(target_arch = "x86"))]
    {
        static BITS: AtomicUsize = AtomicUsize::new(0);
        let cached = BITS.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        let mut info = [0u8; 64];
        let mut highest = 0u64;
        if let Some(query) = nt_syms().query {
            // SAFETY: `info` is 64 bytes (`SYSTEM_BASIC_INFORMATION` size).
            if unsafe {
                query(
                    62,
                    info.as_mut_ptr().cast(),
                    info.len() as u32,
                    ptr::null_mut(),
                )
            } == 0
            {
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&info[40..48]);
                highest = u64::from_ne_bytes(bytes);
            }
        }
        let computed = (highest as usize) | 0x7fff_ffff;
        BITS.store(computed, Ordering::Relaxed);
        computed
    }
}

unsafe fn mn_low_alloc(size: u64) -> *mut c_void {
    let Some(alloc) = nt_syms().alloc else {
        return ptr::null_mut();
    };
    let mut at: *mut c_void = ptr::null_mut();
    let mut n = size as usize;
    // SAFETY: Valid pointers for `NtAllocateVirtualMemory`.
    let st = unsafe {
        alloc(
            CURRENT_PROCESS,
            &raw mut at,
            zero_bits(),
            &raw mut n,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if st != 0 {
        ptr::null_mut()
    } else {
        at
    }
}

unsafe fn mn_low_free(mut p: *mut c_void) -> i32 {
    if p.is_null() {
        return 0;
    }
    let Some(free_fn) = nt_syms().free else {
        return -1;
    };
    let mut n = 0usize;
    // SAFETY: Valid pointers for `NtFreeVirtualMemory`.
    if unsafe { free_fn(CURRENT_PROCESS, &raw mut p, &raw mut n, MEM_RELEASE) } == 0 {
        0
    } else {
        -1
    }
}

unsafe fn blob_close(b: &MnBlob) {
    let mut gc = DrmGemClose {
        handle: b.gem,
        pad: 0,
    };
    // SAFETY: `b.ptr` and `b.size` came from `blob_alloc`.
    unsafe {
        if b.low == 0 {
            libc::munmap(b.ptr, b.size.0 as usize);
        } else if mn_low_free(b.ptr) != 0 {
            libc::mmap(
                b.ptr,
                b.size.0 as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
        }
        libc::ioctl(
            FD.load(Ordering::Relaxed),
            DRM_IOCTL_GEM_CLOSE as _,
            &raw mut gc,
        );
    }
}

fn op_spin_us(op: u32) -> u32 {
    if (MN_OP_WM..(MN_OP_WM + 256)).contains(&op) {
        match op - MN_OP_WM {
            13 | 67 | 126 | 25 | 29 | 34 | 35 | 74 | 76 | 81 | 82 | 84 | 85 | 112 | 113 | 131
            | 144 | 156 => return 0,
            _ => {}
        }
    }
    SPIN_US.load(Ordering::Relaxed)
}

#[inline]
unsafe fn flush(t: &ThreadRing) {
    fence(Ordering::Release);
    let trap = TRAP.load(Ordering::Relaxed);
    // SAFETY: `trap` points to the trap page mapped in `mn_drained()`.
    unsafe {
        ptr::write_volatile(trap, t.blob.blob_id.0);
    }
}

#[inline]
unsafe fn done_seq(t: &ThreadRing) -> u64 {
    // SAFETY: `t.v.hdr` is valid for the lifetime of `ThreadRing`.
    unsafe { (*t.v.hdr).done_seq.0.load(Ordering::Acquire) }
}

unsafe extern "C" fn wake_cb(ctx: *mut c_void) {
    let t = unsafe { &*ctx.cast::<ThreadRing>() };
    // SAFETY: `t` is valid during `mn_ring_publish`.
    unsafe {
        ctrl(MN_CTRL_WAKE, t.blob.blob_id.0, 0, 0, None);
    }
}

/// G2: publishes `t.head` — the drained case is a single Release store (drained rings
/// never park a consumer, so the wrapper's wake machinery is dead weight per record).
#[inline]
unsafe fn publish_ring(t: &mut ThreadRing) {
    if t.drained {
        // SAFETY: `t.v.hdr` is valid for the lifetime of `ThreadRing`.
        unsafe { (*t.v.hdr).head.0.store(t.head, Ordering::Release) };
    } else {
        // SAFETY: `t.v` is valid and `wake_cb` is safe with `t` as its context.
        unsafe {
            mn_ring_publish(
                &raw mut t.v,
                t.head,
                Some(wake_cb),
                (t as *mut ThreadRing).cast(),
            );
        }
    }
}

#[inline]
unsafe fn put_with<F: FnOnce(*mut u8)>(t: &mut ThreadRing, op: u32, len: u32, fill: F) -> u64 {
    let mut r;
    loop {
        // SAFETY: `t.v` and `t.head` are valid.
        r = unsafe { mn_ring_reserve(&raw mut t.v, &raw mut t.head, len) };
        if !r.is_null() {
            break;
        }
        if t.drained {
            // SAFETY: `t.drained` implies `TRAP` is initialized.
            unsafe { flush(t) };
        } else {
            // SAFETY: Standard POSIX yield.
            unsafe { libc::sched_yield() };
        }
    }
    t.seq += 1;
    // SAFETY: `r` points to reserved ring record slot with `len` payload bytes.
    unsafe {
        (*r).op = op;
        (*r).seq = AlignU64(t.seq);
        if len != 0 {
            fill(r.add(1).cast::<u8>());
        }
        publish_ring(t);
    }
    t.seq
}

#[inline]
unsafe fn put(t: &mut ThreadRing, op: u32, p: *const c_void, len: u32) -> u64 {
    // SAFETY: Caller guarantees `p` has `len` readable bytes if `len > 0`.
    unsafe {
        put_with(t, op, len, |dst| {
            ptr::copy_nonoverlapping(p.cast::<u8>(), dst, len as usize);
        })
    }
}

unsafe fn wait_done(t: &ThreadRing, seq: u64, budget_us: u32) {
    // SAFETY: `t.v.hdr` is valid.
    unsafe {
        if done_seq(t) >= seq {
            return;
        }
        if budget_us > 0 {
            let until = now_ns() + (budget_us as u64) * 1000;
            let mut i = 1u32;
            while done_seq(t) < seq {
                if (i & 63) == 0 && now_ns() >= until {
                    break;
                }
                core::hint::spin_loop();
                i = i.wrapping_add(1);
            }
        }
        while done_seq(t) < seq {
            fence(Ordering::SeqCst);
            let mut ffd = -1;
            if t.fence_idx != 0
                && ctrl(
                    MN_CTRL_WAIT,
                    t.blob.blob_id.0,
                    seq,
                    t.fence_idx as u32,
                    Some(&mut ffd),
                ) == 0
            {
                let mut pf = libc::pollfd {
                    fd: ffd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                libc::poll(&raw mut pf, 1, 1000);
                libc::close(ffd);
            } else {
                libc::usleep(100);
            }
        }
    }
}

unsafe extern "C" fn thread_exit(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` was allocated by `Box::into_raw` in `ring()`.
    unsafe {
        let mut t = Box::from_raw(p.cast::<ThreadRing>());
        let seq = put(&mut t, MN_OP_NOP | MN_REC_SYNC, ptr::null(), 0);
        if t.drained {
            flush(&t);
        } else {
            wait_done(&t, seq, op_spin_us(MN_OP_NOP));
        }
        ctrl(MN_CTRL_RING_DETACH, t.blob.blob_id.0, 0, 0, None);
        blob_close(&t.blob);
        libc::pthread_mutex_lock(IDX_LOCK.0.get());
        *IDX_USED.get() &= !(1u64 << t.fence_idx);
        libc::pthread_mutex_unlock(IDX_LOCK.0.get());
        TR.with(|c| c.set(ptr::null_mut()));
    }
}

unsafe fn parse_spin_env() {
    if SPIN_PARSED.swap(1, Ordering::Relaxed) != 0 {
        return;
    }
    // SAFETY: Standard libc `getenv` and `strtoul`.
    unsafe {
        let s = libc::getenv(c"MN_TRANSPORT_SPIN_US".as_ptr());
        if s.is_null() {
            return;
        }
        let ch = *s as u8;
        if !ch.is_ascii_digit() {
            return;
        }
        *libc::__errno_location() = 0;
        let mut end: *mut c_char = ptr::null_mut();
        let v = libc::strtoul(s, &raw mut end, 10);
        if *libc::__errno_location() != 0
            || end.is_null()
            || *end != 0
            || v > u32::MAX as libc::c_ulong
        {
            return;
        }
        SPIN_US.store(v as u32, Ordering::Relaxed);
    }
}

unsafe fn open_locked() -> i32 {
    // SAFETY: Caller holds `OPEN_LOCK`.
    unsafe {
        parse_spin_env();
        if FD.load(Ordering::Relaxed) >= 0 {
            return 0;
        }
        let f = libc::open(
            c"/dev/dri/renderD128".as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC,
        );
        if f < 0 {
            return -last_errno();
        }
        let ps = [
            DrmVirtgpuContextSetParam {
                param: AlignU64(VIRTGPU_CONTEXT_PARAM_CAPSET_ID),
                value: AlignU64(MN_CAPSET_DXMT as u64),
            },
            DrmVirtgpuContextSetParam {
                param: AlignU64(VIRTGPU_CONTEXT_PARAM_NUM_RINGS),
                value: AlignU64(64),
            },
        ];
        let mut ci = DrmVirtgpuContextInit {
            num_params: 2,
            pad: 0,
            ctx_set_params: AlignU64(ps.as_ptr() as usize as u64),
        };
        if libc::ioctl(f, DRM_IOCTL_VIRTGPU_CONTEXT_INIT as _, &raw mut ci) != 0 {
            let e = last_errno();
            libc::close(f);
            return -e;
        }
        if RING_KEY_INIT.load(Ordering::Relaxed) == 0 {
            libc::pthread_key_create(RING_KEY.get(), Some(thread_exit));
            RING_KEY_INIT.store(1, Ordering::Relaxed);
        }
        FD.store(f, Ordering::Relaxed);
        0
    }
}

/// Opens the per-process virtio-gpu Metal context once. Returns `0` or `-errno`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_open() -> c_int {
    // SAFETY: `OPEN_LOCK` synchronizes context initialization.
    unsafe {
        libc::pthread_mutex_lock(OPEN_LOCK.0.get());
        let r = open_locked();
        libc::pthread_mutex_unlock(OPEN_LOCK.0.get());
        r
    }
}

unsafe fn blob_alloc_inner(mut size: u64, blob_id: u64, b: *mut MnBlob, low: bool) -> c_int {
    size = size.div_ceil(MN_PAGE as u64) * (MN_PAGE as u64);
    let mut cb = DrmVirtgpuResourceCreateBlob {
        blob_mem: VIRTGPU_BLOB_MEM_HOST3D,
        blob_flags: VIRTGPU_BLOB_FLAG_USE_MAPPABLE,
        bo_handle: 0,
        res_handle: 0,
        size: AlignU64(size),
        pad: 0,
        cmd_size: 0,
        cmd: AlignU64(0),
        blob_id: AlignU64(blob_id),
        blob_hints: 0,
        pad2: 0,
    };
    let fd = FD.load(Ordering::Relaxed);
    // SAFETY: Valid DRM ioctls and `mmap64`.
    unsafe {
        if libc::ioctl(fd, DRM_IOCTL_VIRTGPU_RESOURCE_CREATE_BLOB as _, &raw mut cb) != 0 {
            return -last_errno();
        }
        let mut m = DrmVirtgpuMap {
            offset: AlignU64(0),
            handle: cb.bo_handle,
            pad: 0,
        };
        let mut p = libc::MAP_FAILED;
        let at = if low {
            mn_low_alloc(size)
        } else {
            ptr::null_mut()
        };
        if (!low || !at.is_null()) && libc::ioctl(fd, DRM_IOCTL_VIRTGPU_MAP as _, &raw mut m) == 0 {
            p = libc::mmap64(
                at,
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | if !at.is_null() { libc::MAP_FIXED } else { 0 },
                fd,
                m.offset.0 as libc::off64_t,
            );
        }
        if p == libc::MAP_FAILED {
            let e = if low && at.is_null() {
                libc::ENOMEM
            } else {
                last_errno()
            };
            mn_low_free(at);
            let mut gc = DrmGemClose {
                handle: cb.bo_handle,
                pad: 0,
            };
            libc::ioctl(fd, DRM_IOCTL_GEM_CLOSE as _, &raw mut gc);
            return -e;
        }
        *b = MnBlob {
            gem: cb.bo_handle,
            blob_id: cb.blob_id,
            size: AlignU64(size),
            ptr: p,
            low: u8::from(!at.is_null()),
        };
    }
    0
}

/// Allocates a shared guest/host blob rounded up to `MN_PAGE`.
///
/// # Safety
/// `b` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_blob_alloc(size: u64, b: *mut MnBlob) -> c_int {
    let id = NEXT_BLOB_ID.fetch_add(1, Ordering::Relaxed);
    // SAFETY: Caller guarantees `b` is valid.
    unsafe { blob_alloc_inner(size, id, b, false) }
}

/// Allocates a shared guest/host blob inside the 32-bit address space via Wine's allocator.
///
/// # Safety
/// `b` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_blob_alloc_low(size: u64, b: *mut MnBlob) -> c_int {
    let id = NEXT_BLOB_ID.fetch_add(1, Ordering::Relaxed);
    // SAFETY: Caller guarantees `b` is valid.
    unsafe { blob_alloc_inner(size, id, b, true) }
}

/// Switches future rings in this process into drained (trap-flushed) mode.
#[unsafe(no_mangle)]
pub extern "C" fn mn_drained() -> c_int {
    // SAFETY: `OPEN_LOCK` guards `TRAP` and `TRAP_BLOB`.
    unsafe {
        libc::pthread_mutex_lock(OPEN_LOCK.0.get());
        let mut r = if !TRAP.load(Ordering::Relaxed).is_null() {
            0
        } else {
            open_locked()
        };
        if r == 0 && TRAP.load(Ordering::Relaxed).is_null() {
            let id = MN_TRAP_BLOB_ID | NEXT_BLOB_ID.fetch_add(1, Ordering::Relaxed);
            r = blob_alloc_inner(MN_PAGE as u64, id, TRAP_BLOB.get(), false);
            if r == 0 {
                TRAP.store((*TRAP_BLOB.get()).ptr.cast::<u64>(), Ordering::Relaxed);
            }
        }
        libc::pthread_mutex_unlock(OPEN_LOCK.0.get());
        r
    }
}

unsafe fn ring() -> *mut ThreadRing {
    let cur = TR.with(Cell::get);
    if !cur.is_null() {
        return cur;
    }
    let mut t = Box::new(ThreadRing {
        blob: MnBlob::default(),
        v: MnRingView {
            hdr: ptr::null_mut(),
            data: ptr::null_mut(),
            reply: ptr::null_mut(),
            seen: AlignU64(0),
            pending: 0,
            cur: Default::default(),
            payload: ptr::null(),
            broken: 0,
        },
        head: 0,
        seq: 0,
        fence_idx: 0,
        drained: false,
    });
    // SAFETY: Allocates ring blob and registers TLS key destructor.
    unsafe {
        if mn_blob_alloc(MN_RING_BLOB_BYTES as u64, &raw mut t.blob) != 0 {
            return ptr::null_mut();
        }
        mn_ring_view_init(&raw mut t.v, t.blob.ptr);
        libc::pthread_mutex_lock(IDX_LOCK.0.get());
        let used = &mut *IDX_USED.get();
        for i in 1..64 {
            if (*used & (1u64 << i)) == 0 {
                *used |= 1u64 << i;
                t.fence_idx = i;
                break;
            }
        }
        libc::pthread_mutex_unlock(IDX_LOCK.0.get());

        let mut ffd = -1;
        let mut attached = false;
        t.drained = !TRAP.load(Ordering::Relaxed).is_null();
        if ctrl(
            MN_CTRL_RING_ATTACH,
            t.blob.blob_id.0,
            t.drained as u64,
            0,
            Some(&mut ffd),
        ) == 0
        {
            let mut pf = libc::pollfd {
                fd: ffd,
                events: libc::POLLIN,
                revents: 0,
            };
            libc::poll(&raw mut pf, 1, 5000);
            libc::close(ffd);
            attached = (*t.v.hdr).reply_len.load(Ordering::Relaxed) == MN_ATTACHED;
        }
        if !attached {
            libc::pthread_mutex_lock(IDX_LOCK.0.get());
            *IDX_USED.get() &= !(1u64 << t.fence_idx);
            libc::pthread_mutex_unlock(IDX_LOCK.0.get());
            blob_close(&t.blob);
            return ptr::null_mut();
        }
        let raw = Box::into_raw(t);
        libc::pthread_setspecific(*RING_KEY.get(), raw.cast());
        TR.with(|c| c.set(raw));
        raw
    }
}

/// Resets transport state in a forked child process.
#[unsafe(no_mangle)]
pub extern "C" fn mn_forget() {
    // SAFETY: Called in forked child where parent's context/rings must be forgotten.
    unsafe {
        let fd = FD.swap(-1, Ordering::Relaxed);
        if fd >= 0 {
            libc::close(fd);
        }
        let tr = TR.with(Cell::get);
        if !tr.is_null() && RING_KEY_INIT.load(Ordering::Relaxed) != 0 {
            libc::pthread_setspecific(*RING_KEY.get(), ptr::null());
        }
        TR.with(|c| c.set(ptr::null_mut()));
        TRAP.store(ptr::null_mut(), Ordering::Relaxed);
        *IDX_USED.get() = 1;
        libc::pthread_mutex_init(IDX_LOCK.0.get(), ptr::null());
        libc::pthread_mutex_init(OPEN_LOCK.0.get(), ptr::null());
    }
}

/// Waits on the host notify queue `blob_id` until its head passes `seen` or `timeout_ms` elapses.
#[unsafe(no_mangle)]
pub extern "C" fn mn_notify_wait(blob_id: u64, seen: u64, timeout_ms: c_int) -> c_int {
    // SAFETY: Acquires current thread's ring and waits on `MN_CTRL_NOTIFY_WAIT`.
    unsafe {
        let t = ring();
        if t.is_null() {
            return -libc::ENODEV;
        }
        let t = &*t;
        let mut ffd = -1;
        if t.fence_idx != 0
            && ctrl(
                MN_CTRL_NOTIFY_WAIT,
                blob_id,
                seen,
                t.fence_idx as u32,
                Some(&mut ffd),
            ) == 0
        {
            let mut pf = libc::pollfd {
                fd: ffd,
                events: libc::POLLIN,
                revents: 0,
            };
            libc::poll(&raw mut pf, 1, timeout_ms);
            libc::close(ffd);
        } else {
            libc::usleep(100);
        }
    }
    0
}

#[inline]
const fn bad_op(op: u32) -> bool {
    op == MN_OP_WRAP || (op & (MN_REC_SYNC | MN_REC_SUBMIT)) != 0
}

#[cfg(feature = "d3d-unix")]
#[inline]
pub(crate) unsafe fn mn_queue_with<F: FnOnce(*mut u8)>(op: u32, len: u32, fill: F) -> c_int {
    if bad_op(op) {
        return -libc::EINVAL;
    }
    // SAFETY: `ring()` returns null or a valid thread-local `ThreadRing`; `fill` initializes `len` payload bytes.
    unsafe {
        let t = ring();
        if t.is_null() {
            return -libc::ENODEV;
        }
        if len > MN_REC_MAX {
            return -libc::E2BIG;
        }
        put_with(&mut *t, op, len, fill);
    }
    0
}

/// G1: packs one record directly into this thread's ring slot (two-phase peek/commit),
/// removing the generic path's record-buffer copy. `pack` fills the peeked slot and
/// decides async/sync/retry; the protocol lives in [`crate::d3d_unix::pack_send_proto`].
///
/// # Safety
/// `pack` must only write the `cap` payload bytes it is given and must not call back
/// into this thread's ring (a nested ring call would advance `head` under the slot).
#[cfg(feature = "d3d-unix")]
pub(crate) unsafe fn mn_pack_send<F>(min_cap: u32, mut pack: F) -> c_int
where
    F: FnMut(*mut u8, u32) -> crate::d3d_unix::PackDecision,
{
    // SAFETY: `ring()` returns null or a valid thread-local `ThreadRing` that stays
    // alive for the call (thread-local, detached only at thread exit).
    unsafe {
        let t = ring();
        if t.is_null() {
            return -libc::ENODEV;
        }
        let ctx = t;
        crate::d3d_unix::pack_send_proto(
            &raw mut (*ctx).v,
            &raw mut (*ctx).head,
            &raw mut (*ctx).seq,
            min_cap,
            // Ring full: drained rings flush (trap) like `put_with`; others yield.
            // (The closure bodies inherit this function's unsafe context.)
            || {
                // SAFETY: `ctx` is this thread's live `ThreadRing`.
                let t = &mut *ctx;
                if t.drained {
                    flush(t);
                } else {
                    libc::sched_yield();
                }
                true
            },
            // Publish exactly like `put_with` (G2: the drained store is inlined).
            |_v, head| {
                // SAFETY: `ctx` is this thread's live `ThreadRing`; `head` is its new head.
                let t = &mut *ctx;
                if t.drained {
                    (*t.v.hdr).head.0.store(head, Ordering::Release);
                } else {
                    mn_ring_publish(&raw mut t.v, head, Some(wake_cb), ctx.cast());
                }
            },
            // Sync completion: drained flushes and checks `done_seq`; others fence-wait.
            |_v, seq, op| {
                // SAFETY: `ctx` is this thread's live `ThreadRing`.
                let t = &mut *ctx;
                if t.drained {
                    flush(t);
                    done_seq(t) >= seq
                } else {
                    wait_done(t, seq, op_spin_us(op));
                    true
                }
            },
            &mut pack,
        )
    }
}

unsafe fn queue_inner(op: u32, p: *const c_void, len: u32, flush_now: bool) -> c_int {
    if bad_op(op) {
        return -libc::EINVAL;
    }
    // SAFETY: Caller guarantees `p` has `len` readable bytes if `len > 0`.
    unsafe {
        let t = ring();
        if t.is_null() {
            return -libc::ENODEV;
        }
        if len > MN_REC_MAX {
            return -libc::E2BIG;
        }
        let t = &mut *t;
        put(t, op, p, len);
        if t.drained && flush_now {
            flush(t);
        }
    }
    0
}

/// Sends an asynchronous record on this thread's ring (flushes immediately in drained mode).
///
/// # Safety
/// `p` must be valid for `len` bytes if `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_send(op: u32, p: *const c_void, len: u32) -> c_int {
    // SAFETY: Caller guarantees `p`/`len`.
    unsafe { queue_inner(op, p, len, true) }
}

/// Queues an asynchronous record without an immediate trap flush in drained mode.
///
/// # Safety
/// `p` must be valid for `len` bytes if `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_queue(op: u32, p: *const c_void, len: u32) -> c_int {
    // SAFETY: Caller guarantees `p`/`len`.
    unsafe { queue_inner(op, p, len, false) }
}

/// Flushes this thread's drained ring immediately.
#[unsafe(no_mangle)]
pub extern "C" fn mn_flush() {
    let tr = TR.with(Cell::get);
    if !tr.is_null() {
        // SAFETY: `tr` is valid for this thread.
        unsafe {
            if (*tr).drained {
                flush(&*tr);
            }
        }
    }
}

/// Sends a synchronous record in drained mode (flushing via trap store).
///
/// # Safety
/// `p`, `reply`, and `reply_len` must be valid if non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_call_flush(
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> c_int {
    if bad_op(op & !MN_REC_SUBMIT) {
        return -libc::EINVAL;
    }
    // SAFETY: Caller guarantees `p`, `reply`, `reply_len` validity.
    unsafe {
        let t = ring();
        if t.is_null() {
            return -libc::ENODEV;
        }
        let t = &mut *t;
        if !t.drained {
            return mn_call(op & !MN_REC_SUBMIT, p, len, reply, cap, reply_len);
        }
        if len > MN_REC_MAX {
            return -libc::E2BIG;
        }
        let seq = put(t, op | MN_REC_SYNC, p, len);
        flush(t);
        if done_seq(t) < seq {
            return -libc::EIO;
        }
        let hdr = &*t.v.hdr;
        let n = hdr.reply_len.load(Ordering::Relaxed);
        if !reply.is_null() && n != 0 {
            ptr::copy_nonoverlapping(t.v.reply, reply.cast::<u8>(), n.min(cap) as usize);
        }
        if !reply_len.is_null() {
            *reply_len = n;
        }
        hdr.reply_status.load(Ordering::Relaxed)
    }
}

/// Sends a synchronous record on this thread's ring and waits for the reply.
///
/// # Safety
/// `p`, `reply`, and `reply_len` must be valid if non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_call(
    op: u32,
    p: *const c_void,
    len: u32,
    reply: *mut c_void,
    cap: u32,
    reply_len: *mut u32,
) -> c_int {
    if bad_op(op) {
        return -libc::EINVAL;
    }
    // SAFETY: Caller guarantees `p`, `reply`, `reply_len` validity.
    unsafe {
        let t = ring();
        if t.is_null() {
            return -libc::ENODEV;
        }
        let t = &mut *t;
        if t.drained {
            return mn_call_flush(op, p, len, reply, cap, reply_len);
        }
        if len > MN_REC_MAX {
            return -libc::E2BIG;
        }
        let seq = put(t, op | MN_REC_SYNC, p, len);
        wait_done(t, seq, op_spin_us(op));
        let hdr = &*t.v.hdr;
        let n = hdr.reply_len.load(Ordering::Relaxed);
        if !reply.is_null() && n != 0 {
            ptr::copy_nonoverlapping(t.v.reply, reply.cast::<u8>(), n.min(cap) as usize);
        }
        if !reply_len.is_null() {
            *reply_len = n;
        }
        hdr.reply_status.load(Ordering::Relaxed)
    }
}

/// Releases a shared blob synchronously on the host, then closes its GEM handle and unmaps it.
///
/// # Safety
/// `b` must point to a valid `MnBlob`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_blob_free(b: *mut MnBlob) -> c_int {
    let mut n = 0u32;
    // SAFETY: `b` is valid per caller contract.
    unsafe {
        let id = (*b).blob_id.0;
        let r = mn_call(
            MN_OP_BLOB_RELEASE,
            (&raw const id).cast(),
            size_of::<u64>() as u32,
            ptr::null_mut(),
            0,
            &raw mut n,
        );
        blob_close(&*b);
        r
    }
}

/// Reports records sent and completed on this thread's ring.
///
/// # Safety
/// `sent` and `done` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_ring_stats(sent: *mut u64, done: *mut u64) {
    let tr = TR.with(Cell::get);
    // SAFETY: Caller guarantees `sent` and `done` are valid.
    unsafe {
        if tr.is_null() {
            *sent = 0;
            *done = 0;
        } else {
            let t = &*tr;
            *sent = t.seq;
            *done = done_seq(t);
        }
    }
}

/// Returns `1` if this thread's ring uses fences, `0` if polling, `-1` without a ring.
#[unsafe(no_mangle)]
pub extern "C" fn mn_ring_fenced() -> c_int {
    let tr = TR.with(Cell::get);
    if tr.is_null() {
        -1
    } else {
        // SAFETY: `tr` is valid for this thread.
        unsafe { i32::from((*tr).fence_idx != 0) }
    }
}

/// Returns this thread's ring header pointer, or `NULL` without a ring.
#[unsafe(no_mangle)]
pub extern "C" fn mn_ring_header() -> *mut MnRing {
    let tr = TR.with(Cell::get);
    if tr.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `tr` is valid for this thread.
        unsafe { (*tr).v.hdr }
    }
}

/// Sets the spin budget in microseconds before `mn_call` sleeps on a fence.
#[unsafe(no_mangle)]
pub extern "C" fn mn_set_spin_us(us: u32) {
    SPIN_US.store(us, Ordering::SeqCst);
}
