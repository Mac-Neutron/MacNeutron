//! Host-side presentation accounting, pixel probe, stats timer, and special slots
//! (`vm/metal/wm/host/present.m`).

use core::ffi::c_void;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

use block2::RcBlock;
use dispatch2::{
    DispatchObject, DispatchQoS, DispatchQueue, DispatchSource, DispatchTime, GlobalQueueIdentifier,
};
use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::msg_send;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyObject, Bool};

use super::htable::mn_ht_release;
use super::invoke::mn_wm_invoke;
use super::types::{
    MnHandle, MnWmCtx, MnWmState, NtStatus, UnixcallGenericObjPtrNoret, WmtLayerProps,
    MN_STATUS_INVALID_HANDLE, MN_STATUS_INVALID_PARAMETER, MN_STATUS_NOT_IMPLEMENTED,
};

#[link(name = "Metal", kind = "framework")]
extern "C" {}

extern "C" {
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MtlOrigin {
    x: usize,
    y: usize,
    z: usize,
}

// SAFETY: Metal `@encode(MTLOrigin)` is `{?=QQQ}`.
unsafe impl Encode for MtlOrigin {
    const ENCODING: Encoding =
        Encoding::Struct("?", &[usize::ENCODING, usize::ENCODING, usize::ENCODING]);
}

// SAFETY: Pointer encoding to `MtlOrigin`.
unsafe impl RefEncode for MtlOrigin {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MtlSize {
    width: usize,
    height: usize,
    depth: usize,
}

// SAFETY: Metal `@encode(MTLSize)` is `{?=QQQ}`.
unsafe impl Encode for MtlSize {
    const ENCODING: Encoding =
        Encoding::Struct("?", &[usize::ENCODING, usize::ENCODING, usize::ENCODING]);
}

// SAFETY: Pointer encoding to `MtlSize`.
unsafe impl RefEncode for MtlSize {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

const MTL_PIXEL_FORMAT_RGBA8_UNORM: usize = 70;
const MTL_PIXEL_FORMAT_RGBA8_UNORM_SRGB: usize = 71;
const MTL_PIXEL_FORMAT_BGRA8_UNORM: usize = 80;
const MTL_PIXEL_FORMAT_BGRA8_UNORM_SRGB: usize = 81;
const MTL_PIXEL_FORMAT_RGB10A2_UNORM: usize = 90;
const MTL_PIXEL_FORMAT_BGR10A2_UNORM: usize = 94;
const MTL_RESOURCE_STORAGE_MODE_SHARED: usize = 0;
const MTL_COMMAND_BUFFER_STATUS_COMPLETED: usize = 4;

static WINDOW_FRAMES: AtomicU64 = AtomicU64::new(0);
static UNCOUNTED: AtomicU64 = AtomicU64::new(0);

pub(super) fn probing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MN_PRESENT_PROBE").is_some_and(|v| v == "1"))
}

fn count_frame() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let Some(path) = std::env::var_os("MN_PRESENT_STATS").filter(|v| !v.is_empty()) else {
            return;
        };
        let period = std::env::var("MN_PRESENT_STATS_PERIOD")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|&p| p > 0.0)
            .unwrap_or(5.0);
        let out = match File::create(&path) {
            Ok(f) => f,
            Err(err) => {
                eprintln!(
                    "mn-present: MN_PRESENT_STATS={}: {err}",
                    path.to_string_lossy()
                );
                return;
            }
        };
        // SAFETY: `CLOCK_UPTIME_RAW` is a valid macOS clock identifier.
        let last = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
        let state = Mutex::new((out, last));
        let q = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::Utility,
        ));
        // SAFETY: Creating a timer dispatch source on the global utility queue.
        let timer = unsafe {
            DispatchSource::new(
                (&raw const dispatch2::_dispatch_source_type_timer).cast_mut(),
                0,
                0,
                Some(&q),
            )
        };
        let period_ns = (period * 1e9) as u64;
        timer.set_timer(
            DispatchTime::NOW.time(period_ns as i64),
            period_ns,
            100_000_000,
        );
        let blk = RcBlock::new(move || {
            // SAFETY: `CLOCK_UPTIME_RAW` is a valid macOS clock identifier.
            let now = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
            let n = WINDOW_FRAMES.swap(0, Ordering::Relaxed);
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let (file, prev) = &mut *guard;
            let s = now.wrapping_sub(*prev) as f64 / 1e9;
            *prev = now;
            // SAFETY: `libc::time` and `libc::localtime_r` operate on valid stack variables.
            let tm = unsafe {
                let wall = libc::time(ptr::null_mut());
                let mut tm = core::mem::zeroed::<libc::tm>();
                libc::localtime_r(&wall, &mut tm);
                tm
            };
            let fps = if s > 0.0 { n as f64 / s } else { 0.0 };
            let _ = writeln!(
                file,
                "# {:02}:{:02}:{:02} {:.1} s, {n} frames ({fps:.1} fps), every {period} s",
                tm.tm_hour, tm.tm_min, tm.tm_sec, s
            );
            let _ = file.flush();
        });
        // SAFETY: Event handler block is set before resuming `timer`.
        unsafe { timer.set_event_handler_with_block(RcBlock::as_ptr(&blk)) };
        timer.resume();
        std::mem::forget(timer);
    });
    WINDOW_FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// # Safety
/// `cb` must be a valid `id<MTLCommandBuffer>` and `drawable` must be a valid `id<CAMetalDrawable>`.
unsafe fn probe(cb: *mut AnyObject, drawable: *mut AnyObject, frame: u64) {
    autoreleasepool(|_| {
        // SAFETY: Caller guarantees `drawable` is a valid `CAMetalDrawable`.
        let t: *mut AnyObject = unsafe { msg_send![drawable, texture] };
        if t.is_null() {
            return;
        }
        // SAFETY: `t` is a valid `MTLTexture`.
        let f: usize = unsafe { msg_send![t, pixelFormat] };
        let (rs, gs, bs, bits): (u32, u32, u32, u32) = match f {
            MTL_PIXEL_FORMAT_RGBA8_UNORM | MTL_PIXEL_FORMAT_RGBA8_UNORM_SRGB => (0, 8, 16, 8),
            MTL_PIXEL_FORMAT_BGRA8_UNORM | MTL_PIXEL_FORMAT_BGRA8_UNORM_SRGB => (16, 8, 0, 8),
            MTL_PIXEL_FORMAT_RGB10A2_UNORM => (0, 10, 20, 10),
            MTL_PIXEL_FORMAT_BGR10A2_UNORM => (20, 10, 0, 10),
            _ => (32, 8, 32, 8),
        };
        // SAFETY: `t` is a valid `MTLTexture`.
        let fb_only: Bool = unsafe { msg_send![t, isFramebufferOnly] };
        if rs == 32 || fb_only.as_bool() {
            eprintln!(
                "mn-present: probe {frame} format {f}{} not read",
                if fb_only.as_bool() {
                    " framebuffer-only"
                } else {
                    ""
                }
            );
            return;
        }
        // SAFETY: `t` is a valid `MTLTexture`.
        let (w, h): (usize, usize) = unsafe { (msg_send![t, width], msg_send![t, height]) };
        // SAFETY: `cb` is a valid `MTLCommandBuffer`.
        let dev: *mut AnyObject = unsafe { msg_send![cb, device] };
        let byte_len = w * h * 4;
        // SAFETY: `dev` is a valid `MTLDevice`.
        let buf: *mut AnyObject = unsafe {
            msg_send![dev, newBufferWithLength: byte_len, options: MTL_RESOURCE_STORAGE_MODE_SHARED]
        };
        if buf.is_null() {
            return;
        }
        // SAFETY: `cb` and `t` and `buf` are valid Metal objects; copying full texture level 0 slice 0.
        unsafe {
            let blit: *mut AnyObject = msg_send![cb, blitCommandEncoder];
            let _: () = msg_send![
                blit,
                copyFromTexture: t,
                sourceSlice: 0usize,
                sourceLevel: 0usize,
                sourceOrigin: MtlOrigin { x: 0, y: 0, z: 0 },
                sourceSize: MtlSize {
                    width: w,
                    height: h,
                    depth: 1,
                },
                toBuffer: buf,
                destinationOffset: 0usize,
                destinationBytesPerRow: w * 4,
                destinationBytesPerImage: byte_len
            ];
            let _: () = msg_send![blit, endEncoding];
        }
        let buf_addr = buf as usize;
        let blk = RcBlock::new(move |done: NonNull<AnyObject>| {
            let buf_ptr = buf_addr as *mut AnyObject;
            // SAFETY: `done` is a valid `MTLCommandBuffer` passed by Metal's completion callback.
            let status: usize = unsafe { msg_send![done.as_ptr(), status] };
            if status != MTL_COMMAND_BUFFER_STATUS_COMPLETED {
                eprintln!("mn-present: probe {frame} failed");
            } else {
                // SAFETY: `buf_ptr` is a shared `MTLBuffer` owned until released below.
                let contents: *const u32 = unsafe { msg_send![buf_ptr, contents] };
                let n = w * h;
                if !contents.is_null() {
                    let mut green = 0usize;
                    let mut white = 0usize;
                    let mut colors = 0usize;
                    let mut seen = [0u64; 4096 / 64];
                    let top = bits - 8;
                    for i in 0..n {
                        // SAFETY: `i < w * h`, matching `buf_ptr` allocation size `w * h * 4`.
                        let px = unsafe { *contents.add(i) };
                        let r = (px >> (rs + top)) & 255;
                        let g = (px >> (gs + top)) & 255;
                        let b = (px >> (bs + top)) & 255;
                        if (60..=95).contains(&g) {
                            green += 1;
                        }
                        if r > 200 && g > 200 && b > 200 {
                            white += 1;
                        }
                        let c = (((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4)) as usize;
                        if (seen[c / 64] >> (c % 64)) & 1 == 0 {
                            seen[c / 64] |= 1u64 << (c % 64);
                            colors += 1;
                        }
                    }
                    let green_pct = (green * 100).checked_div(n).unwrap_or(0);
                    let white_pct = (white * 100).checked_div(n).unwrap_or(0);
                    eprintln!(
                        "mn-present: probe {frame} pixels {n} green {green_pct} white {white_pct} colors {colors}"
                    );
                }
            }
            // SAFETY: Matches the +1 retain from `newBufferWithLength:options:`.
            unsafe {
                let _: () = msg_send![buf_ptr, release];
            }
        });
        // SAFETY: `cb` is a valid `MTLCommandBuffer` and `blk` is a valid completion handler block.
        unsafe {
            let _: () = msg_send![cb, addCompletedHandler: &*blk];
        }
    });
}

/// Counts and optionally probes a native DXMT present.
///
/// # Safety
/// `c` may be null or point to a valid `MnWmCtx`; `cmdbuf` and `drawable` must be null or valid Metal objects.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_present_native(
    c: *mut MnWmCtx,
    cmdbuf: *mut c_void,
    drawable: *mut c_void,
) {
    let counter = if c.is_null() {
        &UNCOUNTED
    } else {
        // SAFETY: Caller guarantees `c` is valid when non-null.
        unsafe { &(*c).presented }
    };
    let frame = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if probing() && frame % 60 == 30 && !cmdbuf.is_null() && !drawable.is_null() {
        // SAFETY: Caller guarantees `cmdbuf` and `drawable` are valid Metal objects when non-null.
        unsafe {
            probe(
                cmdbuf.cast::<AnyObject>(),
                drawable.cast::<AnyObject>(),
                frame,
            )
        };
    }
    count_frame();
}

/// Counts a D3D11 present on `c`.
///
/// # Safety
/// `c` must point to a valid `MnWmCtx`.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_present_count(c: *mut MnWmCtx) {
    if c.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `c` points to a valid `MnWmCtx`.
    unsafe { (*c).presented.fetch_add(1, Ordering::Relaxed) };
    count_frame();
}

/// Probes the context's latest presented frame if `MN_PRESENT_PROBE=1` and `frame % 60 == 30`.
///
/// # Safety
/// `c` may be null or valid; `cmdbuf` and `drawable` must be null or valid Metal objects.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_present_probe(
    c: *mut MnWmCtx,
    cmdbuf: *mut c_void,
    drawable: *mut c_void,
) {
    // H3: bail before touching `c` when probing is off or either object is null — the probe
    // below is a no-op in exactly those cases, so this only skips the `presented` load.
    if !probing() || cmdbuf.is_null() || drawable.is_null() {
        return;
    }
    let frame = if c.is_null() {
        0
    } else {
        // SAFETY: Caller guarantees `c` points to a valid `MnWmCtx`.
        unsafe { (*c).presented.load(Ordering::Relaxed) }
    };
    if frame % 60 == 30 {
        // SAFETY: Caller guarantees `cmdbuf` and `drawable` are valid Metal objects when non-null.
        unsafe {
            probe(
                cmdbuf.cast::<AnyObject>(),
                drawable.cast::<AnyObject>(),
                frame,
            )
        };
    }
}

fn desired_max_drawables_from(v: Option<&str>, warned: &AtomicBool) -> u32 {
    match v {
        None | Some("") | Some("3") => 3,
        Some("2") => 2,
        Some(other) => {
            if !warned.swap(true, Ordering::Relaxed) {
                eprintln!("mn-window: MN_MAX_DRAWABLES={other} isn't 2 or 3, using 3");
            }
            3
        }
    }
}

/// Returns the desired `CAMetalLayer.maximumDrawableCount` from `MN_MAX_DRAWABLES` (`"2"` -> 2, `"3"`/default -> 3).
#[cfg_attr(not(test), unsafe(no_mangle))]
pub extern "C" fn mn_desired_max_drawables() -> u32 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let v = std::env::var("MN_MAX_DRAWABLES").ok();
    desired_max_drawables_from(v.as_deref(), &WARNED)
}

/// Registers `fn_ptr(ctx)` to run once Metal presents (or drops) `drawable`.
///
/// # Safety
/// `drawable` must be null or a valid `id<MTLDrawable>`, and `ctx` must remain valid until `fn_ptr` runs.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn mn_wm_on_shown(
    drawable: *mut c_void,
    fn_ptr: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    ctx: *mut c_void,
) {
    let (Some(f), false) = (fn_ptr, drawable.is_null()) else {
        return;
    };
    let ctx_addr = ctx as usize;
    let blk = RcBlock::new(move |_d: NonNull<AnyObject>| {
        // SAFETY: Caller guarantees `f` and `ctx` are valid when the presented handler fires.
        unsafe { f(ctx_addr as *mut c_void) };
    });
    // SAFETY: `drawable` is a valid `id<MTLDrawable>` and `blk` is a valid presented handler block.
    unsafe {
        let _: () = msg_send![drawable.cast::<AnyObject>(), addPresentedHandler: &*blk];
    }
}

/// Reusable Metal `MTLDrawable` presented-handler block.
///
/// Wraps an immutable heap block capturing only `Copy` scalars, so one instance can be cached
/// per context and cloned on every present (an atomic `_Block_copy` refcount bump, no heap
/// allocation) instead of allocating a fresh block per present.
#[derive(Clone)]
pub struct ShownHandler(RcBlock<dyn Fn(NonNull<AnyObject>)>);

// SAFETY: `ShownHandler` wraps an immutable heap-allocated ObjC block capturing only `Copy`
// scalars (`fn_ptr` and `ctx_addr`); ObjC blocks refcount atomically via `_Block_copy` /
// `_Block_release`, and invoking the same immutable block concurrently is thread-safe.
unsafe impl Send for ShownHandler {}
// SAFETY: Cloning and invoking the immutable `Fn` heap block concurrently is thread-safe
// (atomic refcounting, no captured mutable state).
unsafe impl Sync for ShownHandler {}

impl ShownHandler {
    /// Allocates one reusable heap block calling `fn_ptr(ctx)`.
    ///
    /// # Safety
    /// `fn_ptr` must be safe to call with `ctx` from Metal's presented-handler queue for as
    /// long as any drawable retains this handler.
    pub unsafe fn new(fn_ptr: unsafe extern "C" fn(ctx: *mut c_void), ctx: *mut c_void) -> Self {
        let ctx_addr = ctx as usize;
        let blk = RcBlock::new(move |_d: NonNull<AnyObject>| {
            // SAFETY: Caller guarantees `fn_ptr` and `ctx` remain valid when the handler fires.
            unsafe { fn_ptr(ctx_addr as *mut c_void) };
        });
        Self(blk)
    }

    /// Registers this cached handler on `drawable` via `addPresentedHandler:`.
    ///
    /// # Safety
    /// `drawable` must be null or a valid `id<MTLDrawable>`.
    pub unsafe fn attach(&self, drawable: *mut c_void) {
        if drawable.is_null() {
            return;
        }
        // SAFETY: `drawable` is a valid `id<MTLDrawable>` and `&*self.0` is a valid heap block.
        unsafe {
            let _: () = msg_send![drawable.cast::<AnyObject>(), addPresentedHandler: &*self.0];
        }
    }

    /// Returns the underlying ObjC block pointer.
    ///
    /// Only meaningful for identity comparison (tests asserting a cached handler is reused
    /// rather than reallocated); never dereference or free it.
    pub fn block_ptr(&self) -> *const c_void {
        RcBlock::as_ptr(&self.0).cast::<c_void>()
    }
}

/// Handles presentation special slots (`47`, `48`, `71`, `73`, `160`).
///
/// # Safety
/// `k` must point to a valid `MnWmState` whose context, parameters, and record buffers are initialized.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C-unwind" fn mn_wm_present_special(k: *mut MnWmState) -> NtStatus {
    if k.is_null() {
        return MN_STATUS_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees `k` points to a valid `MnWmState`.
    let state = unsafe { &*k };
    match state.slot {
        47 | 48 => {
            if state.p.is_null() || state.c.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: Both slot 47 and slot 48 params start with `(cmdbuf, drawable)` 8-byte handles.
            let (cb, drawable) = unsafe {
                (
                    ptr::read_unaligned(state.p.cast::<*mut AnyObject>()),
                    ptr::read_unaligned(state.p.add(8).cast::<*mut AnyObject>()),
                )
            };
            if cb.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.c` is valid per caller.
            let ctx = unsafe { &*state.c };
            if drawable.is_null() {
                if ctx.nil_present_logs.fetch_add(1, Ordering::Relaxed) < 4 {
                    eprintln!(
                        "mn-present: slot {} skipped nil drawable (ctx {})",
                        state.slot, ctx.ctx_id
                    );
                }
                return 0;
            }
            let frame = ctx.presented.fetch_add(1, Ordering::Relaxed) + 1;
            if probing() && frame % 60 == 30 {
                // SAFETY: `cb` and `drawable` are non-null Metal objects from translated handles.
                unsafe { probe(cb, drawable, frame) };
            }
            // SAFETY: `state.p` points to translated params for `state.slot`.
            let s = unsafe { mn_wm_invoke(state.slot, state.p.cast::<c_void>()) };
            if s != 0 {
                ctx.presented.fetch_sub(1, Ordering::Relaxed);
            } else {
                count_frame();
            }
            s
        }
        71 => {
            if state.p.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is `UnixcallGenericObjPtrNoret`.
            let a = unsafe { &*(state.p.cast::<UnixcallGenericObjPtrNoret>()) };
            let props = a.arg.ptr.cast::<WmtLayerProps>();
            if props.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.p` is valid for slot 71 (`MetalLayer_getProps`).
            let s = unsafe { mn_wm_invoke(71, state.p.cast::<c_void>()) };
            // SAFETY: `props` was verified non-null.
            unsafe { (*props).device = 0 };
            s
        }
        73 | 160 => {
            if state.rec.is_null() || state.c.is_null() {
                return MN_STATUS_INVALID_PARAMETER;
            }
            // SAFETY: `state.rec` begins with the guest handle (`MnHandle`), and `state.c` is valid.
            let h = unsafe { ptr::read_unaligned(state.rec.cast::<MnHandle>()) };
            // SAFETY: `(*state.c).ht` is valid for this context.
            let r = unsafe { mn_ht_release((*state.c).ht, state.ring, h) };
            if r != 0 {
                MN_STATUS_INVALID_HANDLE
            } else {
                0
            }
        }
        _ => MN_STATUS_NOT_IMPLEMENTED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desired_max_drawables_values_and_warn_once() {
        let warned = AtomicBool::new(false);
        assert_eq!(desired_max_drawables_from(None, &warned), 3);
        assert!(!warned.load(Ordering::Relaxed));

        assert_eq!(desired_max_drawables_from(Some(""), &warned), 3);
        assert!(!warned.load(Ordering::Relaxed));

        assert_eq!(desired_max_drawables_from(Some("2"), &warned), 2);
        assert!(!warned.load(Ordering::Relaxed));

        assert_eq!(desired_max_drawables_from(Some("3"), &warned), 3);
        assert!(!warned.load(Ordering::Relaxed));

        // Invalid value falls back to 3 and sets `warned` once.
        assert_eq!(desired_max_drawables_from(Some("4"), &warned), 3);
        assert!(warned.load(Ordering::Relaxed));
        assert_eq!(desired_max_drawables_from(Some("bogus"), &warned), 3);
        assert!(warned.load(Ordering::Relaxed));
    }

    #[test]
    fn desired_max_drawables_env_integration() {
        let _guard = super::super::tests::test_lock();
        let prev = std::env::var_os("MN_MAX_DRAWABLES");

        std::env::remove_var("MN_MAX_DRAWABLES");
        assert_eq!(mn_desired_max_drawables(), 3);

        std::env::set_var("MN_MAX_DRAWABLES", "2");
        assert_eq!(mn_desired_max_drawables(), 2);

        std::env::set_var("MN_MAX_DRAWABLES", "3");
        assert_eq!(mn_desired_max_drawables(), 3);

        match prev {
            Some(v) => std::env::set_var("MN_MAX_DRAWABLES", v),
            None => std::env::remove_var("MN_MAX_DRAWABLES"),
        }
    }

    #[test]
    fn shown_handler_clone_shares_block_and_fires() {
        static HIT: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn record(ctx: *mut c_void) {
            HIT.store(ctx as usize as u64, Ordering::SeqCst);
        }
        let ctx = ptr::without_provenance_mut::<c_void>(0x1234);
        // SAFETY: `record` only stores an integer; safe to call with any ctx from any thread.
        let h = unsafe { ShownHandler::new(record, ctx) };
        let c = h.clone();
        // Clone bumps the block refcount — it must not allocate a new block (H2).
        assert_eq!(h.block_ptr(), c.block_ptr());
        // Invoking the cached block runs the captured callback with the captured ctx.
        // SAFETY: The block ignores its drawable argument, so `NonNull::dangling()` is never
        // dereferenced; the callback only stores an integer.
        h.0.call((NonNull::<AnyObject>::dangling(),));
        assert_eq!(HIT.load(Ordering::SeqCst), 0x1234);
        // A null drawable is a no-op by contract.
        // SAFETY: Null drawable is explicitly allowed by `attach`'s contract.
        unsafe { h.attach(ptr::null_mut()) };
    }
}
