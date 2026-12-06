//! Guest winemetal handle table (`vm/metal/wm/guest/ghandles.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::transmute;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

use crate::types::{
    mn_h_gen, mn_h_index, MnHandle, MnOwn, MN_H_MAX, MN_H_QUARANTINE, MN_OWN_AUTORELEASED,
};

const CHUNK: usize = 4096;
const NUM_CHUNKS: usize = (MN_H_MAX as usize) / CHUNK;

#[repr(C)]
struct GEntry {
    refs: AtomicU32,
    gen: AtomicU32,
    pool: AtomicU8,
    attached: AtomicU64,
}

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static mn_gh_on_free: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[allow(clippy::declare_interior_mutable_const)]
const NULL_CHUNK: AtomicPtr<GEntry> = AtomicPtr::new(ptr::null_mut());
static CHUNKS: [AtomicPtr<GEntry>; NUM_CHUNKS] = [NULL_CHUNK; NUM_CHUNKS];

struct TableState {
    fifo: Vec<u32>,
    fifo_head: usize,
    fifo_count: usize,
    fresh: u32,
}

static STATE: Mutex<TableState> = Mutex::new(TableState {
    fifo: Vec::new(),
    fifo_head: 0,
    fifo_count: 0,
    fresh: 1,
});

struct GPool {
    h: MnHandle,
    items: Vec<MnHandle>,
}

thread_local! {
    static POOLS: RefCell<Vec<GPool>> = const { RefCell::new(Vec::new()) };
}

fn entry(i: u32) -> Option<&'static GEntry> {
    if i == 0 || i >= MN_H_MAX {
        return None;
    }
    let idx = i as usize;
    let c = CHUNKS[idx / CHUNK].load(Ordering::Acquire);
    if c.is_null() {
        return None;
    }
    // SAFETY: Chunks are allocated with `CHUNK` elements and live for process lifetime.
    Some(unsafe { &*c.add(idx % CHUNK) })
}

fn live(h: MnHandle) -> Option<&'static GEntry> {
    let e = entry(mn_h_index(h))?;
    if e.gen.load(Ordering::Acquire).wrapping_add(1) == mn_h_gen(h)
        && e.refs.load(Ordering::Acquire) != 0
    {
        Some(e)
    } else {
        None
    }
}

fn free_index(e: &GEntry, i: u32) {
    let attached = e.attached.swap(0, Ordering::SeqCst);
    {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        e.pool.store(0, Ordering::SeqCst);
        e.gen.fetch_add(1, Ordering::SeqCst);
        if st.fifo.is_empty() {
            st.fifo.resize(MN_H_MAX as usize, 0);
        }
        let pos = (st.fifo_head + st.fifo_count) % (MN_H_MAX as usize);
        st.fifo[pos] = i;
        st.fifo_count += 1;
    }
    if attached != 0 {
        let cb = mn_gh_on_free.load(Ordering::Acquire);
        if !cb.is_null() {
            // SAFETY: `mn_gh_on_free` is an `extern "C" fn(u64)` installed by `galloc`.
            let f: unsafe extern "C" fn(u64) = unsafe { transmute(cb) };
            // SAFETY: Valid callback pointer.
            unsafe { f(attached) };
        }
    }
}

/// Allocates a guest handle with initial reference count 1.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_alloc(own: MnOwn) -> MnHandle {
    let h = {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let i = if st.fifo_count > MN_H_QUARANTINE as usize
            || (st.fresh >= MN_H_MAX && st.fifo_count != 0)
        {
            let i = st.fifo[st.fifo_head];
            st.fifo_head = (st.fifo_head + 1) % (MN_H_MAX as usize);
            st.fifo_count -= 1;
            i
        } else if st.fresh < MN_H_MAX {
            let i = st.fresh;
            st.fresh += 1;
            let chunk_idx = (i as usize) / CHUNK;
            if CHUNKS[chunk_idx].load(Ordering::Acquire).is_null() {
                // SAFETY: Allocates zero-initialized chunk of `CHUNK` `GEntry` structs.
                let c =
                    unsafe { libc::calloc(CHUNK, core::mem::size_of::<GEntry>()).cast::<GEntry>() };
                if c.is_null() {
                    st.fresh -= 1;
                    return 0;
                }
                CHUNKS[chunk_idx].store(c, Ordering::Release);
            }
            i
        } else {
            return 0;
        };
        let Some(e) = entry(i) else {
            return 0;
        };
        e.pool.store(0, Ordering::SeqCst);
        e.attached.store(0, Ordering::SeqCst);
        e.refs.store(1, Ordering::SeqCst);
        let gen = e.gen.load(Ordering::SeqCst).wrapping_add(1);
        ((gen as u64) << 32) | (i as u64)
    };
    if own == MN_OWN_AUTORELEASED {
        POOLS.with(|pools| {
            let mut pools = pools.borrow_mut();
            if let Some(p) = pools.last_mut() {
                p.items.push(h);
            }
        });
    }
    h
}

/// Attaches an opaque 64-bit tag/value to a live handle.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_attach(h: MnHandle, value: u64) {
    if let Some(e) = live(h) {
        e.attached.store(value, Ordering::SeqCst);
    }
}

/// Returns the attached value for a live handle, or `0`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_attached(h: MnHandle) -> u64 {
    live(h).map_or(0, |e| e.attached.load(Ordering::SeqCst))
}

/// Increments the reference count of a live non-pool handle. Returns `0` or `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_retain(h: MnHandle) -> c_int {
    let Some(e) = live(h) else {
        return -1;
    };
    if e.pool.load(Ordering::SeqCst) != 0 {
        return -1;
    }
    let mut r = e.refs.load(Ordering::SeqCst);
    loop {
        if r == 0 {
            return -1;
        }
        match e
            .refs
            .compare_exchange_weak(r, r + 1, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => return 0,
            Err(cur) => r = cur,
        }
    }
}

/// Decrements the reference count of `h`. Returns `1` if freed, `0` if still live, or `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_release(h: MnHandle) -> c_int {
    let Some(e) = live(h) else {
        return -1;
    };
    if e.pool.load(Ordering::SeqCst) != 0 && e.refs.load(Ordering::SeqCst) == 1 {
        mn_gh_pool_pop(h);
    }
    let mut r = e.refs.load(Ordering::SeqCst);
    loop {
        if r == 0 {
            return -1;
        }
        match e
            .refs
            .compare_exchange_weak(r, r - 1, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => break,
            Err(cur) => r = cur,
        }
    }
    if r > 1 {
        return 0;
    }
    free_index(e, mn_h_index(h));
    1
}

/// Drops a handle that failed synchronous creation without sending a host release.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_drop(h: MnHandle) {
    let Some(e) = live(h) else {
        return;
    };
    POOLS.with(|pools| {
        let mut pools = pools.borrow_mut();
        for p in pools.iter_mut().rev() {
            if let Some(idx) = p.items.iter().rposition(|&item| item == h) {
                p.items.swap_remove(idx);
                break;
            }
        }
    });
    e.refs.store(0, Ordering::SeqCst);
    free_index(e, mn_h_index(h));
}

/// Pushes an autorelease pool handle onto the current thread's pool stack.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_pool_push(pool: MnHandle) {
    let Some(e) = live(pool) else {
        return;
    };
    e.pool.store(1, Ordering::SeqCst);
    POOLS.with(|pools| {
        pools.borrow_mut().push(GPool {
            h: pool,
            items: Vec::new(),
        });
    });
}

/// Pops `pool` and all inner pools on this thread, releasing their autoreleased handles.
#[unsafe(no_mangle)]
pub extern "C" fn mn_gh_pool_pop(pool: MnHandle) {
    let target_idx = POOLS.with(|pools| {
        let pools = pools.borrow();
        pools.iter().rposition(|p| p.h == pool)
    });
    let Some(k) = target_idx else {
        return;
    };
    loop {
        let popped = POOLS.with(|pools| {
            let mut pools = pools.borrow_mut();
            if pools.len() > k {
                pools.pop()
            } else {
                None
            }
        });
        let Some(p) = popped else {
            break;
        };
        for item in p.items {
            mn_gh_release(item);
        }
        if p.h != pool {
            if let Some(e) = live(p.h) {
                e.refs.store(0, Ordering::SeqCst);
                free_index(e, mn_h_index(p.h));
            }
        }
    }
}

#[cfg(test)]
pub(crate) static TEST_ON_FREE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MN_GH_REGION, MN_OWN_PLUS1};
    use core::sync::atomic::AtomicU64 as StdAtomicU64;

    static LAST_FREED: StdAtomicU64 = StdAtomicU64::new(0);

    unsafe extern "C" fn record_free(val: u64) {
        LAST_FREED.store(val, Ordering::SeqCst);
    }

    #[test]
    fn alloc_retain_release_and_attach() {
        let _guard = TEST_ON_FREE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = mn_gh_on_free.swap(record_free as *mut c_void, Ordering::SeqCst);
        let h = mn_gh_alloc(MN_OWN_PLUS1);
        assert_ne!(h, 0);
        mn_gh_attach(h, MN_GH_REGION | 0x1234);
        assert_eq!(mn_gh_attached(h), MN_GH_REGION | 0x1234);

        assert_eq!(mn_gh_retain(h), 0);
        assert_eq!(mn_gh_release(h), 0);
        assert_eq!(mn_gh_attached(h), MN_GH_REGION | 0x1234);
        assert_eq!(mn_gh_release(h), 1);
        assert_eq!(LAST_FREED.load(Ordering::SeqCst), MN_GH_REGION | 0x1234);

        // Stale handle is rejected.
        assert_eq!(mn_gh_retain(h), -1);
        assert_eq!(mn_gh_release(h), -1);
        assert_eq!(mn_gh_attached(h), 0);
        mn_gh_on_free.store(prev, Ordering::SeqCst);
    }

    #[test]
    fn drop_removes_from_pool_and_frees_index() {
        let _guard = TEST_ON_FREE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let pool = mn_gh_alloc(MN_OWN_PLUS1);
        mn_gh_pool_push(pool);
        let item = mn_gh_alloc(MN_OWN_AUTORELEASED);
        mn_gh_attach(item, MN_GH_REGION | 0x42);
        mn_gh_drop(item);
        assert_eq!(mn_gh_attached(item), 0);
        assert_eq!(mn_gh_release(item), -1);
        assert_eq!(mn_gh_release(pool), 1);
    }

    #[test]
    fn pool_push_pop_releases_items_and_inner_pools() {
        let outer = mn_gh_alloc(MN_OWN_PLUS1);
        mn_gh_pool_push(outer);
        assert_eq!(mn_gh_retain(outer), -1);

        let a = mn_gh_alloc(MN_OWN_AUTORELEASED);
        let inner = mn_gh_alloc(MN_OWN_PLUS1);
        mn_gh_pool_push(inner);
        let b = mn_gh_alloc(MN_OWN_AUTORELEASED);

        assert_eq!(mn_gh_release(outer), 1);
        assert_eq!(mn_gh_release(a), -1);
        assert_eq!(mn_gh_release(b), -1);
        assert_eq!(mn_gh_release(inner), -1);
    }
}
