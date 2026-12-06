//! Guest blob sub-allocator (`vm/metal/wm/guest/galloc.c`).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_uint, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, Ordering};

use crate::ghandles::mn_gh_on_free;
use crate::types::{
    mn_gh_tag, mn_gh_value, mn_region, AlignU64, MnBlob, MnNotify, MnNotifyRec, MnRegion,
    MnWmNotifyAttach, MN_GH_REGION, MN_NOTIFY_BYTES, MN_NOTIFY_REGION_FREE, MN_NOTIFY_SLOTS,
    MN_OP_WM, MN_PAGE, MN_WM_NOTIFY_ATTACH,
};

const BLOB_BYTES: u64 = 64u64 << 20;
const BLOB_PAGES: u32 = (BLOB_BYTES / MN_PAGE as u64) as u32;

const FREE: u8 = 0;
const USED: u8 = 1;
const DIRTY: u8 = 2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RInfo {
    pages: u32,
    holders: u32,
    live: u8,
    freed: u8,
}

struct GBlob {
    b: MnBlob,
    npages: u32,
    used_pages: u32,
    used: Vec<u8>,
    r: Vec<RInfo>,
}

struct GallocState {
    blobs: Vec<GBlob>,
    empty_std_blobs: usize,
    queue: *mut MnNotify,
    queue_tried: bool,
}

struct RawMutex(UnsafeCell<libc::pthread_mutex_t>);

// SAFETY: Synchronized via `pthread_mutex_lock` / `pthread_mutex_unlock`.
unsafe impl Sync for RawMutex {}

struct RawState(UnsafeCell<GallocState>);

// SAFETY: Accesses are strictly guarded by `LOCK`.
unsafe impl Sync for RawState {}

static LOCK: RawMutex = RawMutex(UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER));
static STATE: RawState = RawState(UnsafeCell::new(GallocState {
    blobs: Vec::new(),
    empty_std_blobs: 0,
    queue: ptr::null_mut(),
    queue_tried: false,
}));

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mn_wm_wow64: AtomicI32 = AtomicI32::new(0);

#[cfg(all(target_os = "linux", feature = "transport"))]
mod tr_api {
    pub(super) use crate::transport::{mn_blob_alloc, mn_blob_alloc_low, mn_blob_free, mn_call};
}

#[cfg(all(not(test), not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::MnBlob;
    use core::ffi::{c_int, c_void};
    extern "C" {
        pub(super) fn mn_blob_alloc(size: u64, b: *mut MnBlob) -> c_int;
        pub(super) fn mn_blob_alloc_low(size: u64, b: *mut MnBlob) -> c_int;
        pub(super) fn mn_blob_free(b: *mut MnBlob) -> c_int;
        pub(super) fn mn_call(
            op: u32,
            p: *const c_void,
            len: u32,
            reply: *mut c_void,
            cap: u32,
            reply_len: *mut u32,
        ) -> c_int;
    }
}

#[cfg(all(test, not(all(target_os = "linux", feature = "transport"))))]
mod tr_api {
    use crate::types::{AlignU64, MnBlob, MN_PAGE};
    use core::ffi::{c_int, c_void};
    use core::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    pub(super) unsafe fn mn_blob_alloc(size: u64, b: *mut MnBlob) -> c_int {
        let sz = size.div_ceil(MN_PAGE as u64) * (MN_PAGE as u64);
        // SAFETY: Test-only zeroed page-aligned allocation.
        let p = unsafe { libc::calloc(1, sz as usize) };
        if p.is_null() {
            return -libc::ENOMEM;
        }
        // SAFETY: `b` is valid.
        unsafe {
            *b = MnBlob {
                gem: 1,
                blob_id: AlignU64(NEXT_ID.fetch_add(1, Ordering::Relaxed)),
                size: AlignU64(sz),
                ptr: p,
                low: 0,
            };
        }
        0
    }

    pub(super) unsafe fn mn_blob_alloc_low(size: u64, b: *mut MnBlob) -> c_int {
        // SAFETY: Test stub delegates to `mn_blob_alloc`.
        unsafe { mn_blob_alloc(size, b) }
    }

    pub(super) unsafe fn mn_blob_free(b: *mut MnBlob) -> c_int {
        // SAFETY: `b.ptr` was allocated by `calloc` in `mn_blob_alloc`.
        unsafe {
            libc::free((*b).ptr);
        }
        0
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

unsafe extern "C" fn on_free(value: u64) {
    if mn_gh_tag(value) == MN_GH_REGION {
        mn_gfree(mn_gh_value(value));
    }
}

unsafe fn lock_state<'a>() -> &'a mut GallocState {
    // SAFETY: Paired with `unlock_state`; `LOCK` is initialized or reset on fork.
    unsafe {
        libc::pthread_mutex_lock(LOCK.0.get());
        &mut *STATE.0.get()
    }
}

unsafe fn unlock_state() {
    // SAFETY: Caller holds `LOCK`.
    unsafe {
        libc::pthread_mutex_unlock(LOCK.0.get());
    }
}

unsafe fn attach_queue(st: &mut GallocState) {
    st.queue_tried = true;
    mn_gh_on_free.store(on_free as *mut c_void, Ordering::Release);
    let mut b = MnBlob::default();
    // SAFETY: Valid local `MnBlob`.
    if unsafe { tr_api::mn_blob_alloc(MN_NOTIFY_BYTES as u64, &raw mut b) } != 0 {
        return;
    }
    // SAFETY: `b.ptr` has `MN_NOTIFY_BYTES` writable bytes.
    unsafe { ptr::write_bytes(b.ptr.cast::<u8>(), 0, MN_NOTIFY_BYTES) };
    let a = MnWmNotifyAttach {
        blob_id: b.blob_id,
        listener: AlignU64(0),
    };
    let mut n = 0u32;
    // SAFETY: Valid `MnWmNotifyAttach` payload.
    if unsafe {
        tr_api::mn_call(
            MN_OP_WM + MN_WM_NOTIFY_ATTACH,
            (&raw const a).cast(),
            core::mem::size_of::<MnWmNotifyAttach>() as u32,
            ptr::null_mut(),
            0,
            &raw mut n,
        )
    } == 0
    {
        st.queue = b.ptr.cast::<MnNotify>();
    }
}

fn find_blob_idx(st: &GallocState, blob_id: u64) -> Option<usize> {
    st.blobs.iter().position(|b| b.b.blob_id.0 == blob_id)
}

fn region_mut(st: &mut GallocState, id: u64) -> Option<(usize, u32)> {
    let idx = find_blob_idx(st, id >> 32)?;
    let page = id as u32;
    let b = &st.blobs[idx];
    if page >= b.npages || b.r[page as usize].live == 0 {
        return None;
    }
    Some((idx, page))
}

fn detach_blob_locked(st: &mut GallocState, idx: usize, to_free: &mut Vec<GBlob>) {
    let b = st.blobs.swap_remove(idx);
    if b.npages == BLOB_PAGES && b.used_pages == 0 && st.empty_std_blobs > 0 {
        st.empty_std_blobs -= 1;
    }
    to_free.push(b);
}

unsafe fn free_detached(list: Vec<GBlob>) {
    for mut b in list {
        // SAFETY: `b.b` was allocated by `tr_api::mn_blob_alloc*`.
        unsafe {
            tr_api::mn_blob_free(&raw mut b.b);
        }
    }
}

fn release_pages_locked(st: &mut GallocState, idx: usize, page: u32, to_free: &mut Vec<GBlob>) {
    let b = &mut st.blobs[idx];
    let n = b.r[page as usize].pages;
    if b.npages > BLOB_PAGES {
        detach_blob_locked(st, idx, to_free);
        return;
    }
    let p = page as usize;
    b.used[p..p + n as usize].fill(DIRTY);
    b.r[p] = RInfo::default();
    debug_assert!(b.used_pages >= n);
    b.used_pages -= n;
    if b.used_pages == 0 {
        st.empty_std_blobs += 1;
        if st.empty_std_blobs > 1 {
            detach_blob_locked(st, idx, to_free);
        }
    }
}

unsafe fn drop_holder(st: &mut GallocState, id: u64, to_free: &mut Vec<GBlob>) {
    let Some((idx, page)) = region_mut(st, id) else {
        return;
    };
    let r = &mut st.blobs[idx].r[page as usize];
    if r.holders == 0 {
        return;
    }
    r.holders -= 1;
    if r.holders == 0 && r.freed != 0 {
        release_pages_locked(st, idx, page, to_free);
    }
}

unsafe fn drain_locked(st: &mut GallocState, to_free: &mut Vec<GBlob>) {
    let mut rec = MnNotifyRec::default();
    // SAFETY: `st.queue` is null or a valid `MnNotify` queue.
    while !st.queue.is_null() && unsafe { notify_next(st.queue, &mut rec) } {
        if rec.msg_type == MN_NOTIFY_REGION_FREE {
            // SAFETY: Holding `LOCK`.
            unsafe { drop_holder(st, rec.value.0, to_free) };
        }
    }
}

unsafe fn new_blob(st: &mut GallocState, pages: u32) -> Option<usize> {
    let mut b = MnBlob::default();
    let bytes = (pages as u64) * (MN_PAGE as u64);
    let r = if mn_wm_wow64.load(Ordering::Relaxed) != 0 {
        // SAFETY: Valid `MnBlob` out pointer.
        unsafe { tr_api::mn_blob_alloc_low(bytes, &raw mut b) }
    } else {
        // SAFETY: Valid `MnBlob` out pointer.
        unsafe { tr_api::mn_blob_alloc(bytes, &raw mut b) }
    };
    if r != 0 {
        return None;
    }
    st.blobs.push(GBlob {
        b,
        npages: pages,
        used_pages: 0,
        used: vec![FREE; pages as usize],
        r: vec![RInfo::default(); pages as usize],
    });
    Some(st.blobs.len() - 1)
}

fn fit(b: &GBlob, pages: u32) -> Option<u32> {
    let mut run = 0u32;
    for (p, &u) in b.used.iter().enumerate() {
        run = if u == USED { 0 } else { run + 1 };
        if run == pages {
            return Some((p as u32) + 1 - pages);
        }
    }
    None
}

/// Allocates a page-aligned guest region of at least `len` bytes. Returns `0` or `-errno`.
///
/// # Safety
/// `out` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_galloc(len: u64, out: *mut MnRegion) -> c_int {
    if len > (u32::MAX as u64) * (MN_PAGE as u64) {
        return -libc::ENOMEM;
    }
    let pages64 = if len != 0 {
        len.div_ceil(MN_PAGE as u64)
    } else {
        1
    };
    if pages64 > u32::MAX as u64 {
        return -libc::ENOMEM;
    }
    let pages = pages64 as u32;
    let mut at = 0u32;
    let mut to_free = Vec::new();

    // SAFETY: `LOCK` guards `STATE`; `out` is valid per caller contract.
    unsafe {
        let st = lock_state();
        if !st.queue_tried {
            attach_queue(st);
        }
        drain_locked(st, &mut to_free);

        let mut found_idx = None;
        if pages <= BLOB_PAGES {
            for (idx, blob) in st.blobs.iter().enumerate() {
                if blob.npages == BLOB_PAGES {
                    if let Some(pos) = fit(blob, pages) {
                        at = pos;
                        found_idx = Some(idx);
                        break;
                    }
                }
            }
        }
        if let Some(idx) = found_idx {
            if st.blobs[idx].used_pages == 0 && st.empty_std_blobs > 0 {
                st.empty_std_blobs -= 1;
            }
        } else {
            at = 0;
            found_idx = new_blob(
                st,
                if pages > BLOB_PAGES {
                    pages
                } else {
                    BLOB_PAGES
                },
            );
        }

        let Some(idx) = found_idx else {
            unlock_state();
            free_detached(to_free);
            return -libc::ENOMEM;
        };

        let b = &mut st.blobs[idx];
        b.used_pages += pages;
        for p in at..(at + pages) {
            if b.used[p as usize] == DIRTY {
                ptr::write_bytes(b.b.ptr.cast::<u8>().add((p as usize) * MN_PAGE), 0, MN_PAGE);
            }
        }
        b.used[(at as usize)..(at + pages) as usize].fill(USED);
        b.r[at as usize] = RInfo {
            pages,
            holders: 0,
            live: 1,
            freed: 0,
        };
        *out = MnRegion {
            id: AlignU64(mn_region(b.b.blob_id.0, at)),
            ptr: b.b.ptr.cast::<u8>().add((at as usize) * MN_PAGE).cast(),
            len: AlignU64((pages as u64) * (MN_PAGE as u64)),
        };
        unlock_state();
        free_detached(to_free);
    }
    0
}

/// Marks region `id` as freed by the guest and releases its pages once all host holders drop.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gfree(id: u64) {
    let mut to_free = Vec::new();
    // SAFETY: `LOCK` guards `STATE`.
    unsafe {
        let st = lock_state();
        if let Some((idx, page)) = region_mut(st, id) {
            let r = &mut st.blobs[idx].r[page as usize];
            if r.freed == 0 {
                r.freed = 1;
                if r.holders == 0 {
                    release_pages_locked(st, idx, page, &mut to_free);
                }
            }
        }
        unlock_state();
        free_detached(to_free);
    }
}

/// Increments the host-holder count of region `id`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_ghold(id: u64) {
    // SAFETY: `LOCK` guards `STATE`.
    unsafe {
        let st = lock_state();
        if let Some((idx, page)) = region_mut(st, id) {
            st.blobs[idx].r[page as usize].holders += 1;
        }
        unlock_state();
    }
}

/// Decrements the host-holder count of region `id` when a call never reached the host.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gunhold(id: u64) {
    let mut to_free = Vec::new();
    // SAFETY: `LOCK` guards `STATE`.
    unsafe {
        let st = lock_state();
        drop_holder(st, id, &mut to_free);
        unlock_state();
        free_detached(to_free);
    }
}

/// Looks up the region containing `[p, p + len)`. Returns `0` on hit or `-1`.
///
/// # Safety
/// `id`, `blob_id`, and `offset` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_glookup(
    p: *const c_void,
    len: u64,
    id: *mut u64,
    blob_id: *mut u64,
    offset: *mut u64,
) -> c_int {
    let mut found = -1;
    let addr = p as usize;
    // SAFETY: `LOCK` guards `STATE`; output pointers are valid per caller contract.
    unsafe {
        let st = lock_state();
        for b in &st.blobs {
            let base = b.b.ptr as usize;
            let span = (b.npages as usize) * MN_PAGE;
            if addr < base || addr >= base + span {
                continue;
            }
            let off = (addr - base) as u64;
            let page = (off / MN_PAGE as u64) as u32;
            let mut head = page;
            while head > 0 && b.r[head as usize].live == 0 {
                head -= 1;
            }
            let r = &b.r[head as usize];
            if r.live == 0
                || page >= head + r.pages
                || len > ((head + r.pages) as u64) * (MN_PAGE as u64) - off
            {
                break;
            }
            *id = mn_region(b.b.blob_id.0, head);
            *blob_id = b.b.blob_id.0;
            *offset = off;
            found = 0;
            break;
        }
        unlock_state();
    }
    found
}

/// Returns the guest virtual address of region `id`, or `NULL`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gptr(id: u64) -> *mut c_void {
    // SAFETY: `LOCK` guards `STATE`.
    unsafe {
        let st = lock_state();
        let ptr = region_mut(st, id).map_or(ptr::null_mut(), |(idx, page)| {
            st.blobs[idx]
                .b
                .ptr
                .cast::<u8>()
                .add((page as usize) * MN_PAGE)
                .cast()
        });
        unlock_state();
        ptr
    }
}

/// Returns the current host-holder count of region `id`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gholders(id: u64) -> c_uint {
    // SAFETY: `LOCK` guards `STATE`.
    unsafe {
        let st = lock_state();
        let n = region_mut(st, id).map_or(0, |(idx, page)| st.blobs[idx].r[page as usize].holders);
        unlock_state();
        n
    }
}

/// Drains the context notify queue immediately.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gdrain() {
    let mut to_free = Vec::new();
    // SAFETY: `LOCK` guards `STATE`.
    unsafe {
        let st = lock_state();
        drain_locked(st, &mut to_free);
        unlock_state();
        free_detached(to_free);
    }
}

/// Resets allocator state in a forked child process (`fork` child handler).
#[unsafe(no_mangle)]
pub extern "C" fn mn_galloc_forget() {
    // SAFETY: Called in forked child where parent's blobs/locks must be abandoned cleanly.
    unsafe {
        let st = &mut *STATE.0.get();
        // Intentionally leak parent's `Vec` buffer so we don't free or close parent blobs in child.
        ptr::write(
            st,
            GallocState {
                blobs: Vec::new(),
                empty_std_blobs: 0,
                queue: ptr::null_mut(),
                queue_tried: false,
            },
        );
        libc::pthread_mutex_init(LOCK.0.get(), ptr::null());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_lookup_hold_free() {
        let _guard = crate::ghandles::TEST_ON_FREE_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut r = MnRegion::default();
        // SAFETY: `r` is a valid stack struct.
        unsafe {
            assert_eq!(mn_galloc(4096, &raw mut r), 0);
            assert!(!r.ptr.is_null());
            assert_eq!(r.len.0, MN_PAGE as u64);
            assert_eq!(mn_gptr(r.id.0), r.ptr);

            let mut id = 0u64;
            let mut blob_id = 0u64;
            let mut off = 0u64;
            assert_eq!(
                mn_glookup(
                    r.ptr.cast::<u8>().add(512).cast(),
                    1024,
                    &raw mut id,
                    &raw mut blob_id,
                    &raw mut off
                ),
                0
            );
            assert_eq!(id, r.id.0);
            assert_eq!(off, 512);

            mn_ghold(r.id.0);
            assert_eq!(mn_gholders(r.id.0), 1);
            mn_gfree(r.id.0);
            // Still held, so still live.
            assert_eq!(mn_gptr(r.id.0), r.ptr);
            mn_gunhold(r.id.0);
            // Last holder gone -> released.
            assert!(mn_gptr(r.id.0).is_null());
        }
    }
}
