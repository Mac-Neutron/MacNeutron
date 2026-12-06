//! Guest `winemetal.so` Unix-call table and C4d-6 poll cache (`vm/metal/wm/guest/winemetal.c`).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void, CStr};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Once;

use crate::galloc::{mn_galloc, mn_galloc_forget, mn_gfree, mn_glookup, mn_gptr};
use crate::ghandles::{mn_gh_attach, mn_gh_attached};
use crate::marshal::{
    mn_wm_forget, mn_wm_listener_queue, mn_wm_pack, mn_wm_texture_format, mn_wm_unpack,
    mn_wm_unwind, wm_call_desc,
};
use crate::types::{
    mn_gh_tag, mn_gh_value, AlignU64, MnHandle, MnNotify, MnNotifyRec, MnRegion, MnWmStats,
    NtStatus, UnixcallGenericObjNoret, UnixcallGenericObjRet, UnixcallGenericObjUint64Noret,
    UnixcallGenericObjUint64Ret, UnixcallWmtMemory, UnixcallWmtViewSyncAndPoll, WmUnixFn,
    WmtViewPollOut, MN_GH_FORMAT, MN_NOTIFY_EVENT, MN_NOTIFY_SLOTS, MN_NOTIFY_STOP, MN_OP_WM,
    MN_REC_MAX, MN_REPLY_BYTES, MN_STATUS_INVALID_PARAMETER, MN_STATUS_NO_MEMORY,
    MN_STATUS_UNSUCCESSFUL, MN_WM_REFUSED, MN_WM_SLOTS, MN_WM_STATS,
    WMT_VIEW_POLL_FLAG_CLIENT_SURFACE_DIRTY, WMT_VIEW_POLL_FLAG_COLORSPACE_CHANGED,
    WMT_VIEW_POLL_FLAG_CURSOR_KICK, WMT_VIEW_SYNC_FLAG_FORCE_REFRESH,
    WMT_VIEW_SYNC_FLAG_SOURCE_EXTENT,
};

#[cfg(all(target_os = "linux", feature = "transport"))]
mod tr_api {
    pub(super) use crate::transport::{mn_call, mn_forget, mn_notify_wait, mn_open, mn_send};
}

#[cfg(all(not(test), not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use core::ffi::{c_int, c_void};
    extern "C" {
        pub(super) fn mn_open() -> c_int;
        pub(super) fn mn_send(op: u32, p: *const c_void, len: u32) -> c_int;
        pub(super) fn mn_call(
            op: u32,
            p: *const c_void,
            len: u32,
            reply: *mut c_void,
            cap: u32,
            reply_len: *mut u32,
        ) -> c_int;
        pub(super) fn mn_notify_wait(blob_id: u64, seen: u64, timeout_ms: c_int) -> c_int;
        pub(super) fn mn_forget();
    }
}

#[cfg(all(test, not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use core::ffi::{c_int, c_void};
    pub(super) unsafe fn mn_open() -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_send(_op: u32, _p: *const c_void, _len: u32) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_call(
        _op: u32,
        _p: *const c_void,
        _len: u32,
        _reply: *mut c_void,
        _cap: u32,
        _reply_len: *mut u32,
    ) -> c_int {
        -libc::ENOSYS
    }
    pub(super) unsafe fn mn_notify_wait(_blob_id: u64, _seen: u64, _timeout_ms: c_int) -> c_int {
        0
    }
    pub(super) unsafe fn mn_forget() {}
}

#[cfg(not(all(test, not(feature = "stub-ntdll"))))]
extern "C" {
    fn NtSetEvent(handle: *mut c_void, prev_state: *mut c_void) -> u32;
}

#[cfg(all(test, not(feature = "stub-ntdll")))]
unsafe fn NtSetEvent(_handle: *mut c_void, _prev_state: *mut c_void) -> u32 {
    0
}

#[repr(C)]
struct Buffers {
    rec: [u8; MN_REC_MAX as usize],
    reply: [u8; MN_REPLY_BYTES],
}

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: Synchronized via `pthread_once` or `POLL_LOCK`.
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

static KEY: SyncCell<libc::pthread_key_t> = SyncCell::new(0);
static KEY_ONCE: Once = Once::new();
static INIT_ONCE: Once = Once::new();

#[allow(clippy::declare_interior_mutable_const)]
const ZERO_AT_U64: AtomicU64 = AtomicU64::new(0);
static REFUSED_LOGGED: [AtomicU64; MN_WM_SLOTS.div_ceil(64)] =
    [ZERO_AT_U64; MN_WM_SLOTS.div_ceil(64)];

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

unsafe fn listener_loop(h: MnHandle) {
    let mut blob = 0u64;
    // SAFETY: `mn_wm_listener_queue` returns null or a valid `MnNotify`.
    let q = unsafe { mn_wm_listener_queue(h, &raw mut blob) };
    if q.is_null() {
        return;
    }
    loop {
        let mut r = MnNotifyRec::default();
        // SAFETY: `q` is valid for the listener's lifetime.
        while unsafe { notify_next(q, &mut r) } {
            if r.msg_type == MN_NOTIFY_STOP {
                return;
            }
            if r.msg_type == MN_NOTIFY_EVENT {
                // SAFETY: `r.value` is a Win32 event handle passed from guest.
                unsafe {
                    NtSetEvent((r.value.0 as usize) as *mut c_void, ptr::null_mut());
                }
            }
        }
        let seen = unsafe { (*q).tail.0.load(Ordering::Relaxed) };
        #[allow(unused_unsafe)]
        unsafe {
            tr_api::mn_notify_wait(blob, seen, 1000);
        }
    }
}

unsafe fn buffers() -> *mut Buffers {
    KEY_ONCE.call_once(|| {
        // SAFETY: Registers thread destructor `libc::free` for `Buffers`.
        unsafe {
            libc::pthread_key_create(KEY.get(), Some(libc::free));
        }
    });
    // SAFETY: `KEY` is initialized above.
    unsafe {
        let k = *KEY.get();
        let mut b = libc::pthread_getspecific(k).cast::<Buffers>();
        if b.is_null() {
            b = libc::malloc(size_of::<Buffers>()).cast::<Buffers>();
            if !b.is_null() {
                libc::pthread_setspecific(k, b.cast());
            }
        }
        b
    }
}

unsafe extern "C" fn texture_format(t: MnHandle) -> u32 {
    let att = mn_gh_attached(t);
    if mn_gh_tag(att) == MN_GH_FORMAT {
        return mn_gh_value(att) as u32;
    }
    let q = UnixcallGenericObjUint64Ret {
        handle: AlignU64(t),
        ret: AlignU64(0),
    };
    let mut r = UnixcallGenericObjUint64Ret {
        handle: AlignU64(0),
        ret: AlignU64(0),
    };
    let mut n = 0u32;
    // SAFETY: Valid stack structs for slot 39 query.
    let rc = unsafe {
        tr_api::mn_call(
            MN_OP_WM + 39,
            (&raw const q).cast(),
            size_of::<UnixcallGenericObjUint64Ret>() as u32,
            (&raw mut r).cast(),
            size_of::<UnixcallGenericObjUint64Ret>() as u32,
            &raw mut n,
        )
    };
    if rc != 0 || (n as usize) < size_of::<UnixcallGenericObjUint64Ret>() || r.ret.0 == 0 {
        return 0;
    }
    mn_gh_attach(t, MN_GH_FORMAT | r.ret.0);
    r.ret.0 as u32
}

const WMT_VIEW_POLL_THROTTLE: u32 = 32;
const WMT_VIEW_POLL_CACHE_CAP: usize = 16;
const WMT_VIEW_POLL_EDGE_FLAGS: u32 = WMT_VIEW_POLL_FLAG_CLIENT_SURFACE_DIRTY
    | WMT_VIEW_POLL_FLAG_CURSOR_KICK
    | WMT_VIEW_POLL_FLAG_COLORSPACE_CHANGED;

#[derive(Clone, Copy)]
struct ViewPollEntry {
    view: u64,
    hits: u32,
    stamp: u64,
    out: WmtViewPollOut,
}

impl ViewPollEntry {
    const ZERO: Self = Self {
        view: 0,
        hits: 0,
        stamp: 0,
        out: WmtViewPollOut {
            drawable_width: 0,
            drawable_height: 0,
            backing_scale: 0,
            edr_current: 0.0,
            edr_potential: 0.0,
            panel_max_hz: 0,
            flags: 0,
            reserved: 0,
            screen_sizes: AlignU64(0),
        },
    };
}

struct PollState {
    cache: [ViewPollEntry; WMT_VIEW_POLL_CACHE_CAP],
    stamp: u64,
}

static POLL_LOCK: SyncCell<libc::pthread_mutex_t> = SyncCell::new(libc::PTHREAD_MUTEX_INITIALIZER);
static POLL_STATE: SyncCell<PollState> = SyncCell::new(PollState {
    cache: [ViewPollEntry::ZERO; WMT_VIEW_POLL_CACHE_CAP],
    stamp: 0,
});

unsafe fn view_poll_drop(view: u64) {
    if view == 0 {
        return;
    }
    // SAFETY: `POLL_LOCK` guards `POLL_STATE`.
    unsafe {
        libc::pthread_mutex_lock(POLL_LOCK.get());
        let st = &mut *POLL_STATE.get();
        for entry in &mut st.cache {
            if entry.view == view {
                entry.view = 0;
            }
        }
        libc::pthread_mutex_unlock(POLL_LOCK.get());
    }
}

extern "C" fn forget() {
    // SAFETY: Called in forked child where parent's locks/transport must be reset.
    unsafe {
        libc::pthread_mutex_init(POLL_LOCK.get(), ptr::null());
        let st = &mut *POLL_STATE.get();
        st.cache = [ViewPollEntry::ZERO; WMT_VIEW_POLL_CACHE_CAP];
        st.stamp = 0;
        tr_api::mn_forget();
        mn_galloc_forget();
        mn_wm_forget();
    }
}

unsafe extern "C" fn init() {
    ensure_init();
}

#[inline]
fn ensure_init() {
    INIT_ONCE.call_once(|| {
        mn_wm_texture_format.store(texture_format as *mut c_void, Ordering::Release);
        // SAFETY: Registers child fork handler.
        unsafe {
            libc::pthread_atfork(None, None, Some(forget));
        }
    });
}

#[cfg(target_os = "linux")]
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".init_array")]
pub static MN_WM_INIT_ENTRY: unsafe extern "C" fn() = init;

#[cfg(target_os = "macos")]
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,__mod_init_func")]
pub static MN_WM_INIT_ENTRY: unsafe extern "C" fn() = init;

unsafe fn forward(slot: u32, params: *mut c_void) -> NtStatus {
    ensure_init();
    // SAFETY: Caller passes valid `params` for `slot`.
    unsafe {
        let b = buffers();
        if b.is_null() || tr_api::mn_open() != 0 {
            return MN_STATUS_UNSUCCESSFUL;
        }
        let b = &mut *b;
        let mut out = core::mem::zeroed::<crate::types::MnWmOut>();
        out.buf = b.rec.as_mut_ptr();
        out.cap = b.rec.len() as u32;
        let s = mn_wm_pack(slot, params, &raw mut out);
        if s != 0 {
            let desc = wm_call_desc(slot as usize);
            let bit = 1u64 << (slot % 64);
            if desc.mode == MN_WM_REFUSED
                && (REFUSED_LOGGED[(slot as usize) / 64].fetch_or(bit, Ordering::Relaxed) & bit)
                    == 0
            {
                let name = if desc.name.is_null() {
                    c"?".to_str().unwrap()
                } else {
                    CStr::from_ptr(desc.name).to_str().unwrap_or("?")
                };
                eprintln!("mn-winemetal: {name} (slot {slot}) is refused: {s:#x}");
            }
            return s;
        }
        if out.sync == 0 {
            if tr_api::mn_send(MN_OP_WM + slot, out.buf.cast(), out.len) == 0 {
                if slot == 109 {
                    listener_loop((*params.cast::<UnixcallGenericObjNoret>()).handle.0);
                }
                return 0;
            }
            mn_wm_unwind(&raw const out, 0);
            return MN_STATUS_UNSUCCESSFUL;
        }
        let mut len = 0u32;
        let r = tr_api::mn_call(
            MN_OP_WM + slot,
            out.buf.cast(),
            out.len,
            b.reply.as_mut_ptr().cast(),
            b.reply.len() as u32,
            &raw mut len,
        );
        if r != 0 {
            let transport = r > -4096 && r < 0;
            mn_wm_unwind(&raw const out, i32::from(!transport));
            return if transport {
                MN_STATUS_UNSUCCESSFUL
            } else {
                r as NtStatus
            };
        }
        mn_wm_unpack(slot, params, &raw const out, b.reply.as_ptr().cast(), len)
    }
}

/// Queries live handles, deferred releases, and failed queued calls from the host context.
///
/// # Safety
/// `st` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_wm_stats(st: *mut MnWmStats) -> c_int {
    ensure_init();
    // SAFETY: Caller guarantees `st` is valid.
    unsafe {
        if tr_api::mn_open() != 0 {
            return -1;
        }
        let mut len = 0u32;
        let r = tr_api::mn_call(
            MN_OP_WM + MN_WM_STATS,
            ptr::null(),
            0,
            st.cast(),
            size_of::<MnWmStats>() as u32,
            &raw mut len,
        );
        if r != 0 || (len as usize) != size_of::<MnWmStats>() {
            -1
        } else {
            0
        }
    }
}

unsafe extern "C" fn stub<const SLOT: usize>(p: *mut c_void) -> NtStatus {
    // SAFETY: Caller passes valid `p` for `SLOT`.
    unsafe { forward(SLOT as u32, p) }
}

unsafe extern "C" fn slot153(p: *mut c_void) -> NtStatus {
    ensure_init();
    // SAFETY: Caller passes valid `UnixcallWmtMemory`.
    unsafe {
        let m = &mut *p.cast::<UnixcallWmtMemory>();
        let mut r = MnRegion::default();
        m.ptr.set_ptr(ptr::null_mut());
        if tr_api::mn_open() != 0 || mn_galloc(m.length.0, &raw mut r) != 0 {
            return MN_STATUS_NO_MEMORY;
        }
        m.ptr.set_ptr(r.ptr);
        0
    }
}

unsafe extern "C" fn slot154(p: *mut c_void) -> NtStatus {
    ensure_init();
    // SAFETY: Caller passes valid `UnixcallWmtMemory`.
    unsafe {
        let m = &*p.cast::<UnixcallWmtMemory>();
        let ptr = m.ptr.as_ptr();
        if ptr.is_null() {
            return 0;
        }
        let mut id = 0u64;
        let mut blob = 0u64;
        let mut off = 0u64;
        if mn_glookup(ptr.cast(), 1, &raw mut id, &raw mut blob, &raw mut off) != 0
            || mn_gptr(id) != ptr
        {
            return MN_STATUS_INVALID_PARAMETER;
        }
        mn_gfree(id);
        0
    }
}

unsafe extern "C" fn d3d(args: *mut c_void) -> NtStatus {
    #[cfg(feature = "d3d-unix")]
    {
        // SAFETY: Delegates to `d3d_unix::mn_d3d_unix_call`.
        unsafe { crate::d3d_unix::mn_d3d_unix_call(args) as NtStatus }
    }
    #[cfg(not(feature = "d3d-unix"))]
    {
        let _ = args;
        crate::types::MN_STATUS_NOT_IMPLEMENTED
    }
}

unsafe extern "C" fn slot158(p: *mut c_void) -> NtStatus {
    if !p.is_null() {
        // SAFETY: Caller passes valid `UnixcallGenericObjRet`.
        unsafe {
            (*p.cast::<UnixcallGenericObjRet>()).ret = AlignU64(1);
        }
    }
    0
}

unsafe extern "C" fn slot160(p: *mut c_void) -> NtStatus {
    ensure_init();
    if p.is_null() {
        return 0;
    }
    // SAFETY: Caller passes valid `UnixcallGenericObjUint64Noret`.
    unsafe {
        let a = &*p.cast::<UnixcallGenericObjUint64Noret>();
        if a.handle.0 == 0 {
            return 0;
        }
        view_poll_drop(a.handle.0);
        forward(160, p)
    }
}

unsafe extern "C" fn slot161(p: *mut c_void) -> NtStatus {
    ensure_init();
    if p.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller passes valid `UnixcallWmtViewSyncAndPoll`.
    unsafe {
        let a = &*p.cast::<UnixcallWmtViewSyncAndPoll>();
        let out = a.out.as_ptr().cast::<WmtViewPollOut>();
        if a.view.0 != 0
            && !out.is_null()
            && (a.flags & (WMT_VIEW_SYNC_FLAG_FORCE_REFRESH | WMT_VIEW_SYNC_FLAG_SOURCE_EXTENT))
                == 0
        {
            libc::pthread_mutex_lock(POLL_LOCK.get());
            let st = &mut *POLL_STATE.get();
            for entry in &mut st.cache {
                if entry.view == a.view.0 {
                    if entry.hits < WMT_VIEW_POLL_THROTTLE {
                        entry.hits += 1;
                        st.stamp += 1;
                        entry.stamp = st.stamp;
                        *out = entry.out;
                        libc::pthread_mutex_unlock(POLL_LOCK.get());
                        return 0;
                    }
                    break;
                }
            }
            libc::pthread_mutex_unlock(POLL_LOCK.get());
        }
        let s = forward(161, p);
        if s == 0 && a.view.0 != 0 && !out.is_null() {
            let mut cached = *out;
            cached.flags &= !WMT_VIEW_POLL_EDGE_FLAGS;
            libc::pthread_mutex_lock(POLL_LOCK.get());
            let st = &mut *POLL_STATE.get();
            let mut slot_idx = WMT_VIEW_POLL_CACHE_CAP;
            let mut empty_idx = WMT_VIEW_POLL_CACHE_CAP;
            let mut lru_idx = 0usize;
            for i in 0..WMT_VIEW_POLL_CACHE_CAP {
                if st.cache[i].view == a.view.0 {
                    slot_idx = i;
                    break;
                }
                if st.cache[i].view == 0 && empty_idx == WMT_VIEW_POLL_CACHE_CAP {
                    empty_idx = i;
                } else if st.cache[i].view != 0 && st.cache[i].stamp < st.cache[lru_idx].stamp {
                    lru_idx = i;
                }
            }
            if slot_idx == WMT_VIEW_POLL_CACHE_CAP {
                slot_idx = if empty_idx < WMT_VIEW_POLL_CACHE_CAP {
                    empty_idx
                } else {
                    lru_idx
                };
            }
            st.stamp += 1;
            st.cache[slot_idx] = ViewPollEntry {
                view: a.view.0,
                hits: 1,
                stamp: st.stamp,
                out: cached,
            };
            libc::pthread_mutex_unlock(POLL_LOCK.get());
        }
        s
    }
}

unsafe extern "C" fn slot162(_p: *mut c_void) -> NtStatus {
    0
}

unsafe extern "C" fn slot164(_p: *mut c_void) -> NtStatus {
    0
}

const fn make_table64() -> [WmUnixFn; MN_WM_SLOTS] {
    [
        stub::<0>,
        stub::<1>,
        stub::<2>,
        stub::<3>,
        stub::<4>,
        stub::<5>,
        stub::<6>,
        stub::<7>,
        stub::<8>,
        stub::<9>,
        stub::<10>,
        stub::<11>,
        stub::<12>,
        stub::<13>,
        stub::<14>,
        stub::<15>,
        stub::<16>,
        stub::<17>,
        stub::<18>,
        stub::<19>,
        stub::<20>,
        stub::<21>,
        stub::<22>,
        stub::<23>,
        stub::<24>,
        stub::<25>,
        stub::<26>,
        stub::<27>,
        stub::<28>,
        stub::<29>,
        stub::<30>,
        stub::<31>,
        stub::<32>,
        stub::<33>,
        stub::<34>,
        stub::<35>,
        stub::<36>,
        stub::<37>,
        stub::<38>,
        stub::<39>,
        stub::<40>,
        stub::<41>,
        stub::<42>,
        stub::<43>,
        stub::<44>,
        stub::<45>,
        stub::<46>,
        stub::<47>,
        stub::<48>,
        stub::<49>,
        stub::<50>,
        stub::<51>,
        stub::<52>,
        stub::<53>,
        stub::<54>,
        stub::<55>,
        stub::<56>,
        stub::<57>,
        stub::<58>,
        stub::<59>,
        stub::<60>,
        stub::<61>,
        stub::<62>,
        stub::<63>,
        stub::<64>,
        stub::<65>,
        stub::<66>,
        stub::<67>,
        stub::<68>,
        stub::<69>,
        stub::<70>,
        stub::<71>,
        stub::<72>,
        stub::<73>,
        stub::<74>,
        stub::<75>,
        stub::<76>,
        stub::<77>,
        stub::<78>,
        stub::<79>,
        stub::<80>,
        stub::<81>,
        stub::<82>,
        stub::<83>,
        stub::<84>,
        stub::<85>,
        stub::<86>,
        stub::<87>,
        stub::<88>,
        stub::<89>,
        stub::<90>,
        stub::<91>,
        stub::<92>,
        stub::<93>,
        stub::<94>,
        stub::<95>,
        stub::<96>,
        stub::<97>,
        stub::<98>,
        stub::<99>,
        stub::<100>,
        stub::<101>,
        stub::<102>,
        stub::<103>,
        stub::<104>,
        stub::<105>,
        stub::<106>,
        stub::<107>,
        stub::<108>,
        stub::<109>,
        stub::<110>,
        stub::<111>,
        stub::<112>,
        stub::<113>,
        stub::<114>,
        stub::<115>,
        stub::<116>,
        stub::<117>,
        stub::<118>,
        stub::<119>,
        stub::<120>,
        stub::<121>,
        stub::<122>,
        stub::<123>,
        stub::<124>,
        stub::<125>,
        stub::<126>,
        stub::<127>,
        stub::<128>,
        stub::<129>,
        stub::<130>,
        stub::<131>,
        stub::<132>,
        stub::<133>,
        stub::<134>,
        stub::<135>,
        stub::<136>,
        stub::<137>,
        stub::<138>,
        stub::<139>,
        stub::<140>,
        stub::<141>,
        stub::<142>,
        stub::<143>,
        stub::<144>,
        stub::<145>,
        stub::<146>,
        stub::<147>,
        stub::<148>,
        stub::<149>,
        stub::<150>,
        stub::<151>,
        stub::<152>,
        slot153,
        slot154,
        d3d,
        stub::<156>,
        stub::<157>,
        slot158,
        stub::<159>,
        slot160,
        slot161,
        slot162,
        stub::<163>,
        slot164,
        stub::<165>,
        stub::<166>,
        stub::<167>,
    ]
}

#[cfg(not(target_arch = "x86"))]
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static __wine_unix_call_funcs: [WmUnixFn; MN_WM_SLOTS] = make_table64();

#[cfg(target_arch = "x86")]
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mn_wm_table64: [WmUnixFn; MN_WM_SLOTS] = make_table64();
