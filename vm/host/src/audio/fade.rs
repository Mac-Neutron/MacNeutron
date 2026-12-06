// 150 ms C1 smoothstep focus mute/unmute ramp and background-mute state (ported from vm/host/audio.c).

use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

/// Focus mute state: starts active (unmuted) for headless tests and pre-window boot.
static G_FOCUS_ACTIVE: AtomicBool = AtomicBool::new(true);
static G_MUTE_IN_BACKGROUND: AtomicBool = AtomicBool::new(true);
static G_MUTE_ONCE: Once = Once::new();

pub(crate) fn parse_mute_background_env(val: Option<&str>) -> bool {
    !matches!(val, Some("0"))
}

pub(crate) fn ensure_mute_env() {
    G_MUTE_ONCE.call_once(|| {
        let enabled =
            parse_mute_background_env(std::env::var("MN_AUDIO_MUTE_BACKGROUND").ok().as_deref());
        if !enabled {
            G_MUTE_IN_BACKGROUND.store(false, Ordering::Release);
        }
    });
}

/// Controls whether the VM window is currently active/visible. When inactive and background muting
/// is enabled, active playback streams ramp smoothly to silence over 150 ms while keeping the
/// guest audio clock advancing.
pub fn set_focus_active(active: bool) {
    G_FOCUS_ACTIVE.store(active, Ordering::Release);
}

/// Overrides `MN_AUDIO_MUTE_BACKGROUND` (default enabled unless env var is `"0"`).
pub fn set_mute_in_background(enabled: bool) {
    ensure_mute_env();
    G_MUTE_IN_BACKGROUND.store(enabled, Ordering::Release);
}

/// Returns whether background muting is currently enabled (initializes from
/// `MN_AUDIO_MUTE_BACKGROUND` once).
pub fn mute_in_background_enabled() -> bool {
    ensure_mute_env();
    G_MUTE_IN_BACKGROUND.load(Ordering::Acquire)
}

pub(crate) fn want_mute_now() -> bool {
    !G_FOCUS_ACTIVE.load(Ordering::Relaxed) && G_MUTE_IN_BACKGROUND.load(Ordering::Relaxed)
}

/// Applies a 150 ms C1 smoothstep focus mute/unmute ramp across `frames` interleaved samples in
/// `buf`, advancing and returning the new fade phase in `[0.0, 1.0]`.
pub fn apply_fade(
    buf: &mut [u8],
    frames: u64,
    channels: u32,
    f32_fmt: bool,
    rate: u32,
    phase: f32,
    want_mute: bool,
) -> f32 {
    let mut phase = phase.clamp(0.0, 1.0);
    if frames == 0 || channels == 0 || buf.is_empty() {
        return phase;
    }
    if phase >= 1.0 && !want_mute {
        return 1.0;
    }
    let sample_bytes = if f32_fmt { 4usize } else { 2usize };
    let Some(frame_bytes) = (channels as usize).checked_mul(sample_bytes) else {
        return phase;
    };
    let max_frames = (buf.len() / frame_bytes) as u64;
    let frames = frames.min(max_frames);
    if frames == 0 {
        return phase;
    }
    let total_bytes = (frames as usize) * frame_bytes;
    if phase <= 0.0 && want_mute {
        buf[..total_bytes].fill(0);
        return 0.0;
    }

    let rate = if rate == 0 { 48_000 } else { rate };
    let mut p = f64::from(phase);
    let dp = 1.0 / (f64::from(rate) * 0.150);
    let snap = 0.5 * dp;

    for i in 0..(frames as usize) {
        if want_mute {
            p -= dp;
            if p <= snap {
                buf[(i * frame_bytes)..total_bytes].fill(0);
                p = 0.0;
                break;
            }
        } else {
            p += dp;
            if p >= 1.0 - snap {
                p = 1.0;
                break;
            }
        }
        let g = (p * p * (3.0 - 2.0 * p)) as f32;
        let frame_off = i * frame_bytes;
        if f32_fmt {
            for c in 0..(channels as usize) {
                let off = frame_off + c * 4;
                let s = f32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
                let scaled = (s * g).to_ne_bytes();
                buf[off..off + 4].copy_from_slice(&scaled);
            }
        } else {
            for c in 0..(channels as usize) {
                let off = frame_off + c * 2;
                let s = i16::from_ne_bytes([buf[off], buf[off + 1]]);
                let v = (f32::from(s) * g).round_ties_even();
                let clamped = v.clamp(-32768.0, 32767.0) as i16;
                buf[off..off + 2].copy_from_slice(&clamped.to_ne_bytes());
            }
        }
    }
    phase = p as f32;
    phase
}

/// C ABI wrapper for [`set_focus_active`].
#[no_mangle]
pub extern "C" fn mn_audio_set_focus_active(active: c_int) {
    set_focus_active(active != 0);
}

/// C ABI wrapper for [`set_mute_in_background`].
#[no_mangle]
pub extern "C" fn mn_audio_set_mute_in_background(enabled: c_int) {
    set_mute_in_background(enabled != 0);
}

/// C ABI wrapper for [`mute_in_background_enabled`].
#[no_mangle]
pub extern "C" fn mn_audio_mute_in_background_enabled() -> c_int {
    i32::from(mute_in_background_enabled())
}

/// C ABI wrapper for [`apply_fade`].
///
/// # Safety
/// If `buf` is non-null, it must point to at least `frames * channels * (4 if f32 else 2)`
/// writable bytes.
#[no_mangle]
pub unsafe extern "C" fn mn_audio_apply_fade(
    buf: *mut u8,
    frames: u64,
    channels: u32,
    f32_fmt: c_int,
    rate: u32,
    phase: f32,
    want_mute: c_int,
) -> f32 {
    let clamped = phase.clamp(0.0, 1.0);
    if buf.is_null() || frames == 0 || channels == 0 {
        return clamped;
    }
    let is_f32 = f32_fmt != 0;
    let sample_bytes = if is_f32 { 4usize } else { 2usize };
    let Some(frame_bytes) = (channels as usize).checked_mul(sample_bytes) else {
        return clamped;
    };
    let Some(total_bytes) = usize::try_from(frames)
        .ok()
        .and_then(|f| f.checked_mul(frame_bytes))
    else {
        return clamped;
    };
    // SAFETY: Caller guarantees `buf` points to `total_bytes` writable bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf, total_bytes) };
    apply_fade(slice, frames, channels, is_f32, rate, phase, want_mute != 0)
}
