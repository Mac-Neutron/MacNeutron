// AudioToolbox DefaultOutput AudioUnit playback ring buffer and stream handler
// (ported from vm/host/audio.c).

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::ca;
use super::{
    fade, last_errno, read_all, AudioConfig, MnAudioHello, MnAudioMsg, MN_AUDIO_DATA, MN_AUDIO_F32,
    MN_AUDIO_PAUSE, MN_AUDIO_START, MN_AUDIO_STOP,
};

const REPORT_MS: i32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputMode {
    Live,
    None,
    Slow,
}

impl OutputMode {
    pub(crate) fn from_env() -> Self {
        match std::env::var("MN_AUDIO_OUTPUT").ok().as_deref() {
            Some("none") => Self::None,
            Some("slow") => Self::Slow,
            _ => Self::Live,
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlaybackStats {
    pub played_frames: u64,
    pub dropped_frames: u64,
    pub turns: u64,
    pub messages: u64,
    pub reports: u64,
    pub secs: f64,
}

static ANSWERED: AtomicBool = AtomicBool::new(false);
static ASK_RUNNING: AtomicBool = AtomicBool::new(false);

const DEFAULT_OUTPUT: ca::AudioComponentDescription = ca::AudioComponentDescription {
    component_type: ca::K_AUDIO_UNIT_TYPE_OUTPUT,
    component_sub_type: ca::K_AUDIO_UNIT_SUB_TYPE_DEFAULT_OUTPUT,
    component_manufacturer: ca::K_AUDIO_UNIT_MANUFACTURER_APPLE,
    component_flags: 0,
    component_flags_mask: 0,
};

#[cfg(test)]
pub(crate) fn coreaudio_answered() -> bool {
    ANSWERED.load(Ordering::Acquire)
}

pub(crate) fn spawn_ask_coreaudio() {
    if ANSWERED.load(Ordering::Acquire) || ASK_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = thread::Builder::new()
        .name("mn-audio-ask".to_string())
        .spawn(|| {
            for asked in 0u64.. {
                // SAFETY: `DEFAULT_OUTPUT` is a valid `AudioComponentDescription` static.
                let comp = unsafe { ca::AudioComponentFindNext(ptr::null_mut(), &DEFAULT_OUTPUT) };
                let mut unit: ca::AudioUnit = ptr::null_mut();
                if !comp.is_null()
                    // SAFETY: `comp` is non-null from `AudioComponentFindNext`; `unit` is valid out ptr.
                    && unsafe { ca::AudioComponentInstanceNew(comp, &mut unit) } == ca::NO_ERR
                {
                    // SAFETY: `unit` was just created by `AudioComponentInstanceNew`.
                    unsafe { ca::AudioComponentInstanceDispose(unit) };
                    ANSWERED.store(true, Ordering::Release);
                    ASK_RUNNING.store(false, Ordering::Release);
                    return;
                }
                if asked == 0 {
                    eprintln!("mn-audio: no audio output yet");
                }
                thread::sleep(Duration::from_secs(5));
            }
        });
}

struct PlaybackStream {
    id: u32,
    rate: u32,
    channels: u32,
    frame: u32,
    f32_fmt: bool,
    fade_phase: AtomicU32, // f32 bits, owned exclusively by render() thread
    ring_ptr: *mut u8,
    size: u64, // power of two
    w: AtomicU64,
    r: AtomicU64,
    drop_to: AtomicU64,
    dropped: AtomicU64,
    playing: AtomicBool,
    closing: AtomicBool,
    turns: AtomicU64,
    messages: AtomicU64,
    reports: AtomicU64,
    report_ms: i32,
    mode: OutputMode,
}

// SAFETY: `ring_ptr` is a heap allocation exclusively partitioned as a lock-free SPSC ring
// between the connection writer (`w`) and the output reader (`r`), synchronized via Acquire/Release
// atomics on `w`, `r`, and `drop_to`, and freed only in `Drop` when the last `Arc` drops.
unsafe impl Send for PlaybackStream {}
// SAFETY: Same SPSC synchronization invariants as `Send`; all other fields are atomic or immutable.
unsafe impl Sync for PlaybackStream {}

impl Drop for PlaybackStream {
    fn drop(&mut self) {
        if !self.ring_ptr.is_null() {
            // SAFETY: `ring_ptr` was allocated from a `Vec<u8>` of capacity `self.size as usize`
            // with `std::mem::forget` / `into_raw_parts` equivalent.
            unsafe {
                drop(Vec::from_raw_parts(self.ring_ptr, 0, self.size as usize));
            }
        }
    }
}

impl PlaybackStream {
    fn new(id: u32, h: &MnAudioHello, buffer: u32, cfg: &AudioConfig) -> Option<Self> {
        fade::ensure_mute_env();
        let want_mute = fade::want_mute_now();
        let fade_phase = if want_mute { 0.0f32 } else { 1.0f32 };
        let f32_fmt = h.format == MN_AUDIO_F32;
        let quarter = u64::from(buffer) * 1000 / u64::from(h.rate) / 4;
        let report_ms = if buffer == 0 || quarter >= REPORT_MS as u64 {
            REPORT_MS
        } else if quarter < 2 {
            2
        } else {
            quarter as i32
        };
        let frame = h.channels * if f32_fmt { 4 } else { 2 };
        let min_size = u64::from(h.rate) * u64::from(frame);
        let mut size = 256u64 * 1024;
        while size < min_size {
            size <<= 1;
        }
        let alloc_len = usize::try_from(size).ok()?;
        let mut buf = Vec::new();
        if buf.try_reserve_exact(alloc_len).is_err() {
            return None;
        }
        buf.resize(alloc_len, 0);
        let mut boxed = buf.into_boxed_slice();
        let ring_ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        Some(Self {
            id,
            rate: h.rate,
            channels: h.channels,
            frame,
            f32_fmt,
            fade_phase: AtomicU32::new(fade_phase.to_bits()),
            ring_ptr,
            size,
            w: AtomicU64::new(0),
            r: AtomicU64::new(0),
            drop_to: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            turns: AtomicU64::new(0),
            messages: AtomicU64::new(0),
            reports: AtomicU64::new(0),
            report_ms,
            mode: cfg.output,
        })
    }

    /// Output side (one thread at a time: the unit's render callback or `play`): whole frames from
    /// the ring into `dst` (if `Some`), silence for the rest, after dropping what a `STOP` marked.
    fn take(&self, mut dst: Option<&mut [u8]>, want: u64) {
        let mark = self.drop_to.load(Ordering::Acquire);
        let w = self.w.load(Ordering::Acquire);
        let mut r = self.r.load(Ordering::Relaxed);
        if r < mark {
            self.dropped.fetch_add(mark - r, Ordering::Relaxed);
            r = mark;
        }
        let mut got = 0u64;
        if self.playing.load(Ordering::Relaxed) {
            got = w.saturating_sub(r).min(want);
            got -= got % u64::from(self.frame);
            let at = r & (self.size - 1);
            let first = got.min(self.size - at);
            if let Some(ref mut dst_slice) = dst {
                let got_usize = got as usize;
                let first_usize = first as usize;
                if got_usize <= dst_slice.len() {
                    // SAFETY: `ring_ptr` has `size` bytes, `at + first <= size`, `got - first <= size`,
                    // and SPSC writer only writes past `w >= r + got`, so `[at..at+first]` and
                    // `[0..got-first]` are immutable during this copy.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            self.ring_ptr.add(at as usize),
                            dst_slice.as_mut_ptr(),
                            first_usize,
                        );
                        ptr::copy_nonoverlapping(
                            self.ring_ptr,
                            dst_slice.as_mut_ptr().add(first_usize),
                            got_usize - first_usize,
                        );
                    }
                }
            }
        }
        if let Some(dst_slice) = dst {
            let start = (got as usize).min(dst_slice.len());
            let end = (want as usize).min(dst_slice.len());
            if start < end {
                dst_slice[start..end].fill(0);
            }
        }
        self.r.store(r + got, Ordering::Release);
    }
}

unsafe extern "C" fn render(
    in_ref_con: *mut c_void,
    _io_action_flags: *mut u32,
    _in_time_stamp: *const ca::AudioTimeStamp,
    _in_bus_number: u32,
    _in_number_frames: u32,
    io_data: *mut ca::AudioBufferList,
) -> ca::OSStatus {
    if in_ref_con.is_null() || io_data.is_null() {
        return ca::NO_ERR;
    }
    // SAFETY: `in_ref_con` is a borrowed `*const PlaybackStream` kept alive by `play()` until
    // `AudioUnitUninitialize` and `AudioComponentInstanceDispose` finish.
    let s = unsafe { &*(in_ref_con as *const PlaybackStream) };
    // SAFETY: `io_data` is a CoreAudio-supplied `AudioBufferList` with at least 1 buffer.
    let buf0 = unsafe { &(*io_data).m_buffers[0] };
    if buf0.m_data.is_null() || buf0.m_data_byte_size == 0 {
        return ca::NO_ERR;
    }
    let want = u64::from(buf0.m_data_byte_size);
    // SAFETY: CoreAudio guarantees `m_data` points to `m_data_byte_size` writable bytes.
    let dst = unsafe { std::slice::from_raw_parts_mut(buf0.m_data.cast::<u8>(), want as usize) };
    let want_mute = fade::want_mute_now();
    let phase = f32::from_bits(s.fade_phase.load(Ordering::Relaxed));
    if phase <= 0.0 && want_mute {
        s.take(None, want);
    } else {
        s.take(Some(dst), want);
    }
    let new_phase = fade::apply_fade(
        dst,
        want / u64::from(s.frame),
        s.channels,
        s.f32_fmt,
        s.rate,
        phase,
        want_mute,
    );
    s.fade_phase.store(new_phase.to_bits(), Ordering::Relaxed);
    ca::NO_ERR
}

fn create_output_unit(s: &PlaybackStream) -> Option<ca::AudioUnit> {
    if !ANSWERED.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: `DEFAULT_OUTPUT` is a valid `AudioComponentDescription`.
    let comp = unsafe { ca::AudioComponentFindNext(ptr::null_mut(), &DEFAULT_OUTPUT) };
    if comp.is_null() {
        return None;
    }
    let mut unit: ca::AudioUnit = ptr::null_mut();
    // SAFETY: `comp` is non-null and `unit` is a valid out pointer.
    if unsafe { ca::AudioComponentInstanceNew(comp, &mut unit) } != ca::NO_ERR || unit.is_null() {
        return None;
    }
    let fmt = ca::AudioStreamBasicDescription {
        m_sample_rate: f64::from(s.rate),
        m_format_id: ca::K_AUDIO_FORMAT_LINEAR_PCM,
        m_format_flags: (if s.f32_fmt {
            ca::K_AUDIO_FORMAT_FLAG_IS_FLOAT
        } else {
            ca::K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER
        }) | ca::K_AUDIO_FORMAT_FLAG_IS_PACKED,
        m_bytes_per_packet: s.frame,
        m_frames_per_packet: 1,
        m_bytes_per_frame: s.frame,
        m_channels_per_frame: s.channels,
        m_bits_per_channel: if s.f32_fmt { 32 } else { 16 },
        m_reserved: 0,
    };
    let cb = ca::AURenderCallbackStruct {
        input_proc: Some(render),
        input_proc_ref_con: (s as *const PlaybackStream).cast_mut().cast(),
    };
    // SAFETY: `unit` is valid and `fmt` / `cb` match CoreAudio property sizes and scopes.
    let ok = unsafe {
        ca::AudioUnitSetProperty(
            unit,
            ca::K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            ca::K_AUDIO_UNIT_SCOPE_INPUT,
            0,
            (&fmt as *const ca::AudioStreamBasicDescription).cast(),
            std::mem::size_of::<ca::AudioStreamBasicDescription>() as u32,
        ) == ca::NO_ERR
            && ca::AudioUnitSetProperty(
                unit,
                ca::K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
                ca::K_AUDIO_UNIT_SCOPE_INPUT,
                0,
                (&cb as *const ca::AURenderCallbackStruct).cast(),
                std::mem::size_of::<ca::AURenderCallbackStruct>() as u32,
            ) == ca::NO_ERR
            && ca::AudioUnitInitialize(unit) == ca::NO_ERR
            && ca::AudioOutputUnitStart(unit) == ca::NO_ERR
    };
    if !ok {
        // SAFETY: `unit` was created above and failed initialization/start.
        unsafe { ca::AudioComponentInstanceDispose(unit) };
        return None;
    }
    Some(unit)
}

fn play(s: Arc<PlaybackStream>) {
    let none = s.mode == OutputMode::None;
    if s.mode == OutputMode::Slow {
        thread::sleep(Duration::from_secs(3));
    }
    let mut unit = if none { None } else { create_output_unit(&s) };
    if unit.is_none() {
        eprintln!(
            "mn-audio: stream {}: no output yet: played into nothing",
            s.id
        );
    }
    let t0 = Instant::now();
    let mut taken = 0u64;
    let mut tick = 1u64;
    while unit.is_none() && !s.closing.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_micros(4000));
        let due = (t0.elapsed().as_secs_f64() * f64::from(s.rate)) as u64;
        s.take(None, due.saturating_sub(taken) * u64::from(s.frame));
        taken = due;
        if !none && tick.is_multiple_of(200) {
            unit = create_output_unit(&s);
            if unit.is_some() {
                eprintln!("mn-audio: stream {}: on the Mac's output now", s.id);
            }
        }
        tick += 1;
    }
    while unit.is_some() && !s.closing.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_micros(10000));
    }
    if let Some(u) = unit {
        // SAFETY: `u` is a started `AudioUnit` and `s` outlives this teardown on the stack.
        unsafe {
            ca::AudioOutputUnitStop(u);
            ca::AudioUnitUninitialize(u);
            ca::AudioComponentInstanceDispose(u);
        }
    }
}

fn report(fd: i32, s: &PlaybackStream, told: &mut u64) -> Result<(), ()> {
    let played = s.r.load(Ordering::Acquire) / u64::from(s.frame);
    if played == *told {
        return Ok(());
    }
    *told = played;
    s.reports.fetch_add(1, Ordering::Relaxed);
    let buf = played.to_le_bytes();
    // SAFETY: `fd` is a valid socket and `buf` is an 8-byte stack buffer.
    let sent = unsafe { libc::send(fd, buf.as_ptr().cast(), buf.len(), 0) };
    if sent == buf.len() as isize {
        Ok(())
    } else {
        Err(())
    }
}

fn queue(fd: i32, s: &PlaybackStream, mut bytes: u32, told: &mut u64) -> Result<(), ()> {
    while bytes > 0 {
        let w = s.w.load(Ordering::Relaxed);
        let r = s.r.load(Ordering::Acquire);
        let room = s.size.saturating_sub(w.wrapping_sub(r));
        if room == 0 {
            thread::sleep(Duration::from_millis(s.report_ms as u64));
            s.turns.fetch_add(1, Ordering::Relaxed);
            report(fd, s, told)?;
            continue;
        }
        let at = w & (s.size - 1);
        let n = u64::from(bytes).min(room).min(s.size - at);
        // SAFETY: `fd` is a valid socket; `at + n <= size`, and SPSC consumer only reads `< w`,
        // so `[at..at+n]` is exclusively writable by this producer thread.
        let got = unsafe { libc::read(fd, s.ring_ptr.add(at as usize).cast(), n as usize) };
        if got < 0 && last_errno() == libc::EINTR {
            continue;
        }
        if got <= 0 {
            return Err(());
        }
        s.w.store(w + (got as u64), Ordering::Release);
        bytes -= got as u32;
    }
    Ok(())
}

pub(crate) fn serve_playback(fd: i32, h: &MnAudioHello, buffer: u32, id: u32, cfg: &AudioConfig) {
    let Some(s) = PlaybackStream::new(id, h, buffer, cfg).map(Arc::new) else {
        // SAFETY: `fd` is an open socket owned by this function.
        unsafe { libc::close(fd) };
        return;
    };

    let play_stream = Arc::clone(&s);
    if thread::Builder::new()
        .name(format!("mn-audio-play-{id}"))
        .spawn(move || play(play_stream))
        .is_err()
    {
        // SAFETY: `fd` is an open socket owned by this function.
        unsafe { libc::close(fd) };
        return;
    }

    eprintln!(
        "mn-audio: stream {}: {} Hz, {} channels, {}, the position every {} ms",
        s.id,
        h.rate,
        h.channels,
        if s.f32_fmt { "float" } else { "s16" },
        s.report_ms
    );

    let started = Instant::now();
    let mut told = 0u64;
    let mut msg_bytes = [0u8; std::mem::size_of::<MnAudioMsg>()];
    loop {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid `pollfd` pointing to open socket `fd`.
        let n = unsafe { libc::poll(&mut pfd, 1, s.report_ms) };
        s.turns.fetch_add(1, Ordering::Relaxed);
        if n < 0 && last_errno() != libc::EINTR {
            break;
        }
        if n > 0 {
            if read_all(fd, &mut msg_bytes).is_err() {
                break;
            }
            let m = MnAudioMsg::from_le_bytes(msg_bytes);
            s.messages.fetch_add(1, Ordering::Relaxed);
            match m.msg_type {
                MN_AUDIO_DATA => {
                    if queue(fd, &s, m.bytes, &mut told).is_err() {
                        break;
                    }
                }
                MN_AUDIO_START | MN_AUDIO_PAUSE => {
                    s.playing
                        .store(m.msg_type == MN_AUDIO_START, Ordering::SeqCst);
                }
                MN_AUDIO_STOP => {
                    s.playing.store(false, Ordering::SeqCst);
                    let w = s.w.load(Ordering::SeqCst);
                    s.drop_to.store(w, Ordering::Release);
                }
                _ => break,
            }
        }
        if report(fd, &s, &mut told).is_err() {
            break;
        }
    }

    let dropped = s.dropped.load(Ordering::SeqCst) / u64::from(s.frame);
    let total_r = s.r.load(Ordering::SeqCst) / u64::from(s.frame);
    let played = total_r.saturating_sub(dropped);
    let secs = started.elapsed().as_secs_f64();
    let turns = s.turns.load(Ordering::Relaxed);
    let messages = s.messages.load(Ordering::Relaxed);
    let reports = s.reports.load(Ordering::Relaxed);
    eprintln!(
        "mn-audio: stream {}: {} frames played, {} dropped; over {:.0} s, {:.0} turns, {:.0} messages and {:.0} reports a second",
        s.id,
        played,
        dropped,
        secs,
        if secs > 0.0 { turns as f64 / secs } else { 0.0 },
        if secs > 0.0 { messages as f64 / secs } else { 0.0 },
        if secs > 0.0 { reports as f64 / secs } else { 0.0 },
    );

    if let Some(ref cb) = cfg.on_playback_close {
        cb(PlaybackStats {
            played_frames: played,
            dropped_frames: dropped,
            turns,
            messages,
            reports,
            secs,
        });
    }

    s.closing.store(true, Ordering::SeqCst);
    // SAFETY: `fd` is owned by this function and closed once on exit.
    unsafe { libc::close(fd) };
}
