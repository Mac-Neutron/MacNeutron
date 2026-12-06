//! Direct3D CPU-visible buffer arenas (`vm/d3d/host/memory.c`).

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{fence, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

const PIECE: u64 = 16384;
const ARENA_SNAP_MAX: usize = 2048;

pub type AllocHookFn = unsafe extern "C" fn(length: u64, ctx: *mut c_void) -> *mut c_void;
pub type FreeHookFn = unsafe extern "C" fn(ptr: *mut c_void, ctx: *mut c_void);
pub type MemoryHooksSetter =
    unsafe extern "C" fn(alloc: AllocHookFn, free: FreeHookFn, ctx: *mut c_void);

#[cfg(not(test))]
extern "C" {
    fn mn_executor_blob_hold(
        ctx_id: u32,
        blob_id: u64,
        offset: u64,
        len: u64,
        hold: *mut *mut c_void,
    ) -> *mut c_void;
    fn mn_executor_blob_release(hold: *mut c_void);
}

#[derive(Clone, Copy)]
struct Span {
    off: u64,
    len: u64,
}

struct Arena {
    ctx_id: u32,
    dead: bool,
    blob: u64,
    offset: u64,
    len: u64,
    used: u64,
    ptr: *mut u8,
    hold: *mut c_void,
    free: Vec<Span>,
    taken: Vec<Span>,
}

struct Own {
    ptr: *mut u8,
    len: usize,
}

#[derive(Default)]
struct MemoryState {
    arenas: Vec<Arena>,
    owns: Vec<Own>,
    snap_scratch: Vec<(usize, usize, u64, u64)>,
}

// SAFETY: `Arena.ptr`, `Arena.hold`, and `Own.ptr` are only accessed/mutated under `STATE` mutex.
unsafe impl Send for MemoryState {}

static STATE: Mutex<MemoryState> = Mutex::new(MemoryState {
    arenas: Vec::new(),
    owns: Vec::new(),
    snap_scratch: Vec::new(),
});

struct ArenaSnapSlot {
    base: AtomicUsize,
    end: AtomicUsize,
    blob: AtomicU64,
    offset: AtomicU64,
}

impl ArenaSnapSlot {
    const fn zeroed() -> Self {
        Self {
            base: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            blob: AtomicU64::new(0),
            offset: AtomicU64::new(0),
        }
    }
}

static ARENA_SEQ: AtomicU64 = AtomicU64::new(0);
static ARENA_N: AtomicUsize = AtomicUsize::new(0);
static ARENA_SNAP: [ArenaSnapSlot; ARENA_SNAP_MAX] =
    [const { ArenaSnapSlot::zeroed() }; ARENA_SNAP_MAX];

#[derive(Clone, Copy, Default)]
struct CallMem {
    ctx_id: u32,
    creation: bool,
    need: u64,
    largest: u64,
}

thread_local! {
    static CALL: Cell<CallMem> = const {
        Cell::new(CallMem {
            ctx_id: 0,
            creation: false,
            need: 0,
            largest: 0,
        })
    };
}

#[inline]
fn lock_state() -> MutexGuard<'static, MemoryState> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn round_piece(len: u64) -> Option<u64> {
    if len == 0 {
        return Some(PIECE);
    }
    len.checked_add(PIECE - 1).map(|v| (v / PIECE) * PIECE)
}

fn snap_rebuild(state: &mut MemoryState) {
    let s = ARENA_SEQ.load(Ordering::Relaxed);
    ARENA_SEQ.store(s + 1, Ordering::Release);
    fence(Ordering::AcqRel);

    state.snap_scratch.clear();
    let mut over = false;
    for a in &state.arenas {
        if a.dead {
            continue;
        }
        if state.snap_scratch.len() == ARENA_SNAP_MAX {
            over = true;
            break;
        }
        let base = a.ptr.addr();
        let end = base.saturating_add(a.len as usize);
        state.snap_scratch.push((base, end, a.blob, a.offset));
    }
    if state.snap_scratch.len() > 1 {
        state.snap_scratch.sort_unstable_by_key(|entry| entry.0);
    }
    for (i, &(base, end, blob, offset)) in state.snap_scratch.iter().enumerate() {
        ARENA_SNAP[i].base.store(base, Ordering::Relaxed);
        ARENA_SNAP[i].end.store(end, Ordering::Relaxed);
        ARENA_SNAP[i].blob.store(blob, Ordering::Relaxed);
        ARENA_SNAP[i].offset.store(offset, Ordering::Relaxed);
    }
    ARENA_N.store(
        if over {
            usize::MAX
        } else {
            state.snap_scratch.len()
        },
        Ordering::Relaxed,
    );
    ARENA_SEQ.store(s + 2, Ordering::Release);
}

fn take(a: &mut Arena, len: u64) -> *mut u8 {
    let Some(idx) = a.free.iter().position(|s| s.len >= len) else {
        return ptr::null_mut();
    };
    let off = a.free[idx].off;
    a.taken.push(Span { off, len });
    a.free[idx].off += len;
    a.free[idx].len -= len;
    if a.free[idx].len == 0 {
        a.free.remove(idx);
    }
    a.used += len;
    // SAFETY: `off < a.len` and `a.ptr` is valid for `a.len` bytes while `a.hold` is held.
    unsafe { a.ptr.add(off as usize) }
}

fn give(a: &mut Arena, off: u64, len: u64) {
    let i = a.free.partition_point(|s| s.off < off);
    let before = i > 0 && a.free[i - 1].off + a.free[i - 1].len == off;
    let after = i < a.free.len() && off + len == a.free[i].off;
    a.used -= len;
    match (before, after) {
        (true, true) => {
            a.free[i - 1].len += len + a.free[i].len;
            a.free.remove(i);
        }
        (true, false) => {
            a.free[i - 1].len += len;
        }
        (false, true) => {
            a.free[i].off = off;
            a.free[i].len += len;
        }
        (false, false) => {
            a.free.insert(i, Span { off, len });
        }
    }
}

unsafe extern "C" fn hook_alloc(length: u64, _ctx: *mut c_void) -> *mut c_void {
    let Some(len) = round_piece(length) else {
        return ptr::null_mut();
    };
    let Ok(len_usize) = usize::try_from(len) else {
        return ptr::null_mut();
    };
    let mut c = CALL.get();
    if len > c.largest {
        c.largest = len;
    }
    let mut p = ptr::null_mut();
    if c.creation {
        {
            let mut state = lock_state();
            for a in state.arenas.iter_mut().rev() {
                if a.ctx_id == c.ctx_id && !a.dead {
                    p = take(a, len);
                    if !p.is_null() {
                        break;
                    }
                }
            }
        }
        if !p.is_null() {
            // SAFETY: `p` points to `len_usize` writable bytes carved from a live arena.
            unsafe { ptr::write_bytes(p, 0, len_usize) };
        } else {
            c.need += len;
        }
    }
    CALL.set(c);

    if p.is_null() {
        // SAFETY: Anonymous private mmap allocation of `len_usize` bytes.
        let mapped = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len_usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return ptr::null_mut();
        }
        let m_ptr = mapped.cast::<u8>();
        lock_state().owns.push(Own {
            ptr: m_ptr,
            len: len_usize,
        });
        p = m_ptr;
    }
    p.cast::<c_void>()
}

unsafe extern "C" fn hook_free(ptr: *mut c_void, _ctx: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let p_addr = ptr.addr();
    let mut reap_hold: Option<*mut c_void> = None;
    let mut unmap_own: Option<Own> = None;
    {
        let mut state = lock_state();
        let arena_idx = state.arenas.iter().position(|a| {
            let base = a.ptr.addr();
            p_addr >= base && p_addr < base.saturating_add(a.len as usize)
        });
        if let Some(idx) = arena_idx {
            let a = &mut state.arenas[idx];
            let off = (p_addr - a.ptr.addr()) as u64;
            if let Some(t_idx) = a.taken.iter().position(|s| s.off == off) {
                let piece_len = a.taken[t_idx].len;
                give(a, off, piece_len);
                a.taken.swap_remove(t_idx);
            }
            if a.dead && a.used == 0 {
                let dead_arena = state.arenas.swap_remove(idx);
                reap_hold = Some(dead_arena.hold);
                snap_rebuild(&mut state);
            }
            drop(state);
            if let Some(hold) = reap_hold {
                // SAFETY: `hold` came from `mn_executor_blob_hold` and the arena is no longer referenced.
                unsafe { mn_executor_blob_release(hold) };
            }
            return;
        }
        if let Some(o_idx) = state.owns.iter().position(|o| o.ptr.addr() == p_addr) {
            unmap_own = Some(state.owns.swap_remove(o_idx));
        }
    }
    if let Some(own) = unmap_own {
        // SAFETY: `own.ptr` was allocated by `libc::mmap` with length `own.len`.
        unsafe { libc::munmap(own.ptr.cast::<c_void>(), own.len) };
        return;
    }
    eprintln!("mn-d3d: error: a buffer's memory the hooks never gave ({ptr:p})");
}

/// Registers guest-arena CPU buffer allocation hooks with `mn-d3d`'s memory setter.
///
/// # Safety
/// `set` must be a valid function pointer accepting `(alloc, free, ctx)` callbacks.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_memory_hooks(set: Option<MemoryHooksSetter>) {
    if let Some(f) = set {
        // SAFETY: `hook_alloc` and `hook_free` have the expected C ABI signature and static lifetime.
        unsafe { f(hook_alloc, hook_free, ptr::null_mut()) };
    }
}

/// Adds a guest memory blob region as a D3D arena for `ctx_id`.
///
/// Returns `0` on success or `-1` on unaligned/zero length or invalid blob.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_arena_add(ctx_id: u32, blob: u64, offset: u64, len: u64) -> c_int {
    if len == 0
        || !offset.is_multiple_of(PIECE)
        || !len.is_multiple_of(PIECE)
        || usize::try_from(len).is_err()
    {
        return -1;
    }
    let mut hold = ptr::null_mut();
    // SAFETY: `hold` points to a valid stack pointer; `mn_executor_blob_hold` returns null or a mapped region of `len` bytes.
    let ptr =
        unsafe { mn_executor_blob_hold(ctx_id, blob, offset, len, &raw mut hold) }.cast::<u8>();
    if ptr.is_null() {
        return -1;
    }
    let arena = Arena {
        ctx_id,
        dead: false,
        blob,
        offset,
        len,
        used: 0,
        ptr,
        hold,
        free: vec![Span { off: 0, len }],
        taken: Vec::new(),
    };
    let mut state = lock_state();
    state.arenas.push(arena);
    snap_rebuild(&mut state);
    0
}

/// Begins tracking memory hook allocations for the current thread's D3D call.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_memory_begin(ctx_id: u32, creation: c_int) {
    CALL.set(CallMem {
        ctx_id,
        creation: creation != 0,
        need: 0,
        largest: 0,
    });
}

/// Ends tracking for the current thread's D3D call and returns extra arena bytes needed (`0` if satisfied).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_memory_end() -> u64 {
    let mut c = CALL.get();
    let need = c.need;
    c.creation = false;
    c.need = 0;
    CALL.set(c);
    need
}

/// Returns the largest allocation size (rounded up to 16 KiB pieces) seen during the current call.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_memory_largest() -> u64 {
    CALL.get().largest
}

/// Records `len` additional bytes (rounded up to 16 KiB pieces) wanted from guest arenas in the current call.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_memory_want(len: u64) {
    if let Some(rounded) = round_piece(len) {
        let mut c = CALL.get();
        c.need = c.need.saturating_add(rounded);
        CALL.set(c);
    }
}

/// Returns `1` if a live arena of `ctx_id` has a contiguous free span of at least `len` bytes, else `0`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_arena_fits(ctx_id: u32, len: u64) -> c_int {
    let Some(need) = round_piece(len) else {
        return 0;
    };
    let state = lock_state();
    let fits = state
        .arenas
        .iter()
        .rev()
        .any(|a| a.ctx_id == ctx_id && !a.dead && a.free.iter().any(|span| span.len >= need));
    c_int::from(fits)
}

/// Resolves `ptr` to its guest arena `(blob, offset)` using the lock-free seqlock snapshot.
///
/// # Safety
/// `blob` and `offset` must be valid, non-null writable pointers when `0` is returned.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_d3d_arena_of(
    ptr: *const c_void,
    blob: *mut u64,
    offset: *mut u64,
) -> c_int {
    if ptr.is_null() || blob.is_null() || offset.is_null() {
        return -1;
    }
    let p = ptr.addr();
    loop {
        let s0 = ARENA_SEQ.load(Ordering::Acquire);
        if (s0 & 1) != 0 {
            core::hint::spin_loop();
            continue;
        }
        let n = ARENA_N.load(Ordering::Relaxed);
        if n == usize::MAX {
            break;
        }
        let mut lo = 0usize;
        let mut hi = n;
        let mut base = 0usize;
        let mut b = 0u64;
        let mut off = 0u64;
        let mut hit = false;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let bmid = ARENA_SNAP[mid].base.load(Ordering::Relaxed);
            let emid = ARENA_SNAP[mid].end.load(Ordering::Relaxed);
            if p < bmid {
                hi = mid;
            } else if p >= emid {
                lo = mid + 1;
            } else {
                base = bmid;
                b = ARENA_SNAP[mid].blob.load(Ordering::Relaxed);
                off = ARENA_SNAP[mid].offset.load(Ordering::Relaxed);
                hit = true;
                break;
            }
        }
        fence(Ordering::Acquire);
        if ARENA_SEQ.load(Ordering::Relaxed) == s0 {
            if !hit {
                return -1;
            }
            // SAFETY: Caller guarantees `blob` and `offset` are valid writable pointers.
            unsafe {
                *blob = b;
                *offset = off + (p - base) as u64;
            }
            return 0;
        }
    }

    let state = lock_state();
    for a in &state.arenas {
        let base = a.ptr.addr();
        if p >= base && p < base.saturating_add(a.len as usize) {
            // SAFETY: Caller guarantees `blob` and `offset` are valid writable pointers.
            unsafe {
                *blob = a.blob;
                *offset = a.offset + (p - base) as u64;
            }
            return 0;
        }
    }
    -1
}

/// Marks all arenas of `ctx_id` dead and immediately reaps those with zero active allocations.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_arenas_end(ctx_id: u32) {
    let mut holds = Vec::new();
    {
        let mut state = lock_state();
        let mut i = 0;
        while i < state.arenas.len() {
            if state.arenas[i].ctx_id == ctx_id {
                state.arenas[i].dead = true;
            }
            if state.arenas[i].dead && state.arenas[i].used == 0 {
                holds.push(state.arenas.swap_remove(i).hold);
            } else {
                i += 1;
            }
        }
        snap_rebuild(&mut state);
    }
    for hold in holds {
        // SAFETY: `hold` came from `mn_executor_blob_hold` and the arena was removed from `STATE`.
        unsafe { mn_executor_blob_release(hold) };
    }
}

/// Returns the total free bytes across all live arenas belonging to `ctx_id`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_d3d_arena_free(ctx_id: u32) -> u64 {
    let state = lock_state();
    state
        .arenas
        .iter()
        .filter(|a| a.ctx_id == ctx_id && !a.dead)
        .map(|a| a.len - a.used)
        .sum()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
unsafe fn mn_executor_blob_hold(
    _ctx_id: u32,
    blob_id: u64,
    offset: u64,
    len: u64,
    hold: *mut *mut c_void,
) -> *mut c_void {
    tests::mock_blob_hold(blob_id, offset, len, hold)
}

#[cfg(test)]
unsafe fn mn_executor_blob_release(hold: *mut c_void) {
    tests::mock_blob_release(hold);
}
