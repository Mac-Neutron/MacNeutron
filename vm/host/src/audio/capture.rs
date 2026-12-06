// 200 ms TCC-isolated HALOutput AudioUnit + AudioConverter microphone capture pipeline (MNAC)
// (ported from vm/host/audio.c).

use std::f64::consts::PI;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::ca;
use super::tcc;
use super::{
    last_errno, read_all, AudioConfig, MnAudioHello, MnAudioMsg, MN_AUDIO_DATA,
    MN_AUDIO_ERR_DENIED, MN_AUDIO_ERR_IO, MN_AUDIO_ERR_NODEV, MN_AUDIO_ERR_TIMEOUT, MN_AUDIO_F32,
    MN_AUDIO_OK, MN_AUDIO_PAUSE, MN_AUDIO_START, MN_AUDIO_STATUS, MN_AUDIO_STOP,
};

const CAP_START_TIMEOUT_MS: u64 = 200;
const CAP_CONV_NO_DATA: ca::OSStatus = 0x6d6f_7265; // 'more'
const CAP_TX_CHUNK: usize = 16_384;
const CAP_TX_CAP: usize =
    std::mem::size_of::<MnAudioMsg>() + CAP_TX_CHUNK + std::mem::size_of::<MnAudioMsg>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputMode {
    Real,
    None,
    Denied,
    Hang,
    Sine,
}

impl InputMode {
    pub(crate) fn from_env() -> Self {
        match std::env::var("MN_AUDIO_INPUT").ok().as_deref() {
            Some("none") => Self::None,
            Some("denied") => Self::Denied,
            Some("hang") => Self::Hang,
            Some("sine") => Self::Sine,
            _ => Self::Real,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapWorkerMode {
    Real,
    Hang,
    Sine,
}

struct CapRing {
    buf_ptr: *mut u8,
    size: u64, // power-of-two >= 1s of guest audio, capped at 4 MiB
    frame: u32,
    w: AtomicU64,
    r: AtomicU64,
    active: AtomicBool,
}

// SAFETY: `buf_ptr` is a heap buffer exclusively partitioned as a wait-free SPSC ring between one
// producer (`push`) and the `serve_capture` consumer (`cap_drain_ring`), synchronized via
// Acquire/Release atomics on `w`, `r`, and `active`, and freed only in `Drop`.
unsafe impl Send for CapRing {}
// SAFETY: Same SPSC invariants as `Send`.
unsafe impl Sync for CapRing {}

impl Drop for CapRing {
    fn drop(&mut self) {
        if !self.buf_ptr.is_null() {
            // SAFETY: `buf_ptr` was allocated from a `Vec<u8>` of capacity `self.size as usize`.
            unsafe {
                drop(Vec::from_raw_parts(self.buf_ptr, 0, self.size as usize));
            }
        }
    }
}

impl CapRing {
    fn new(size: u64, frame: u32) -> Option<Arc<Self>> {
        let alloc_len = usize::try_from(size).ok()?;
        let mut buf = Vec::new();
        if buf.try_reserve_exact(alloc_len).is_err() {
            return None;
        }
        buf.resize(alloc_len, 0);
        let mut boxed = buf.into_boxed_slice();
        let buf_ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        Some(Arc::new(Self {
            buf_ptr,
            size,
            frame,
            w: AtomicU64::new(0),
            r: AtomicU64::new(0),
            active: AtomicBool::new(false),
        }))
    }

    /// Wait-free non-overwriting SPSC producer push: drops overflow incoming frames instead of
    /// touching reader bytes.
    fn push(&self, wake_wr: i32, src: &[u8]) {
        if src.is_empty() || !self.active.load(Ordering::Acquire) {
            return;
        }
        let w = self.w.load(Ordering::Relaxed);
        let r = self.r.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        if used >= self.size {
            return;
        }
        let room = self.size - used;
        let mut to_write = (src.len() as u64).min(room);
        to_write -= to_write % u64::from(self.frame);
        if to_write == 0 {
            return;
        }
        let at = w & (self.size - 1);
        let first = to_write.min(self.size - at);
        let first_usize = first as usize;
        let to_write_usize = to_write as usize;
        // SAFETY: `at + first <= size`, `to_write - first <= size`, and SPSC consumer only reads
        // `< w`, so `[at..at+first]` and `[0..to_write-first]` are exclusively writable here.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), self.buf_ptr.add(at as usize), first_usize);
            if to_write > first {
                ptr::copy_nonoverlapping(
                    src.as_ptr().add(first_usize),
                    self.buf_ptr,
                    to_write_usize - first_usize,
                );
            }
        }
        self.w.store(w + to_write, Ordering::Release);
        let wake = 1u8;
        // SAFETY: `wake_wr` is a valid nonblocking pipe fd owned by `CapStream` for the lifetime
        // of the stream (`Arc<CapStream>` is held by the caller).
        unsafe {
            let _ = libc::write(wake_wr, (&wake as *const u8).cast(), 1);
        }
    }
}

struct CapStream {
    id: u32,
    rate: u32,
    channels: u32,
    frame: u32,
    f32_fmt: bool,
    ring_size: u64,
    wake_rd: i32,
    wake_wr: i32,
    gen: AtomicU64,
    closing: AtomicBool,
    input_override: Option<InputMode>,
}

impl Drop for CapStream {
    fn drop(&mut self) {
        // SAFETY: `wake_rd` and `wake_wr` are owned pipe fds closed once on final `Arc` drop.
        unsafe {
            if self.wake_rd >= 0 {
                libc::close(self.wake_rd);
            }
            if self.wake_wr >= 0 {
                libc::close(self.wake_wr);
            }
        }
    }
}

struct CapConn {
    active_ring: Option<Arc<CapRing>>,
    sent_bytes: u64,
    tx_buf: [u8; CAP_TX_CAP],
    tx_off: usize,
    tx_len: usize,
}

impl CapConn {
    fn new() -> Self {
        Self {
            active_ring: None,
            sent_bytes: 0,
            tx_buf: [0u8; CAP_TX_CAP],
            tx_off: 0,
            tx_len: 0,
        }
    }
}

struct CapStartJob {
    s: Arc<CapStream>,
    ring: Option<Arc<CapRing>>,
    gen: u64,
    mode: CapWorkerMode,
    auth: i32,
    state: AtomicU32,  // 0=pending, 1=cancelled(timeout), 2=committed
    status: AtomicU32, // MN_AUDIO_OK or MN_AUDIO_ERR_*
    done_lock: Mutex<bool>,
    done_cv: Condvar,
}

impl CapStartJob {
    fn commit(&self, status: u32) -> bool {
        if self
            .state
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false; // caller already timed out and cancelled
        }
        self.status.store(status, Ordering::Release);
        if status == MN_AUDIO_OK {
            if let Some(ref ring) = self.ring {
                ring.active.store(true, Ordering::Release);
            }
        }
        let mut done = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        self.done_cv.notify_all();
        true
    }

    fn is_aborted(&self) -> bool {
        self.state.load(Ordering::Acquire) == 1
            || self.s.closing.load(Ordering::Acquire)
            || self.s.gen.load(Ordering::Acquire) != self.gen
    }
}

struct CapSession {
    s: Arc<CapStream>,
    ring: Arc<CapRing>,
    gen: u64,
    unit: ca::AudioUnit,
    conv: ca::AudioConverterRef,
    dev_asbd: ca::AudioStreamBasicDescription,
    guest_asbd: ca::AudioStreamBasicDescription,
    hw_scratch: Vec<u8>,
    conv_scratch: Vec<u8>,
    conv_src: *const u8,
    conv_src_frames: u32,
    started: bool,
}

impl Drop for CapSession {
    fn drop(&mut self) {
        if !self.unit.is_null() {
            // SAFETY: `unit` was created by `AudioComponentInstanceNew` and is stopped (if
            // started), uninitialized, and disposed before `CapSession` memory is released.
            unsafe {
                if self.started {
                    ca::AudioOutputUnitStop(self.unit);
                }
                ca::AudioUnitUninitialize(self.unit);
                ca::AudioComponentInstanceDispose(self.unit);
            }
        }
        if !self.conv.is_null() {
            // SAFETY: `conv` was created by `AudioConverterNew` and is no longer referenced once
            // `unit` has been disposed.
            unsafe {
                ca::AudioConverterDispose(self.conv);
            }
        }
    }
}

unsafe extern "C" fn cap_conv_data_proc(
    _in_audio_converter: ca::AudioConverterRef,
    io_number_data_packets: *mut u32,
    io_data: *mut ca::AudioBufferList,
    out_data_packet_description: *mut *mut c_void,
    in_user_data: *mut c_void,
) -> ca::OSStatus {
    if !out_data_packet_description.is_null() {
        // SAFETY: Caller passed a valid out-pointer for optional packet descriptions.
        unsafe { *out_data_packet_description = ptr::null_mut() };
    }
    if io_number_data_packets.is_null() || io_data.is_null() || in_user_data.is_null() {
        return CAP_CONV_NO_DATA;
    }
    // SAFETY: `in_user_data` points to the live `CapSession` during `AudioConverterFillComplexBuffer`.
    let sess = unsafe { &mut *(in_user_data as *mut CapSession) };
    if sess.conv_src_frames == 0 {
        // SAFETY: `io_number_data_packets` and `io_data` are valid AudioToolbox pointers.
        unsafe {
            *io_number_data_packets = 0;
            (*io_data).m_buffers[0].m_data_byte_size = 0;
            (*io_data).m_buffers[0].m_data = ptr::null_mut();
        }
        return CAP_CONV_NO_DATA;
    }
    // SAFETY: `io_number_data_packets` and `io_data` are valid AudioToolbox pointers.
    unsafe {
        let take_frames = (*io_number_data_packets).min(sess.conv_src_frames);
        (*io_data).m_buffers[0].m_number_channels = sess.dev_asbd.m_channels_per_frame;
        (*io_data).m_buffers[0].m_data = sess.conv_src.cast_mut().cast();
        (*io_data).m_buffers[0].m_data_byte_size = take_frames * sess.dev_asbd.m_bytes_per_frame;
        *io_number_data_packets = take_frames;
        sess.conv_src = sess
            .conv_src
            .add((take_frames * sess.dev_asbd.m_bytes_per_frame) as usize);
        sess.conv_src_frames -= take_frames;
    }
    ca::NO_ERR
}

unsafe extern "C" fn cap_input_cb(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const ca::AudioTimeStamp,
    in_bus_number: u32,
    mut in_number_frames: u32,
    _io_data: *mut ca::AudioBufferList,
) -> ca::OSStatus {
    if in_ref_con.is_null() {
        return ca::NO_ERR;
    }
    // SAFETY: `in_ref_con` is a heap-pinned `CapSession` kept alive by `cap_worker` until
    // `AudioUnitUninitialize` and `AudioComponentInstanceDispose` complete.
    let sess = unsafe { &mut *(in_ref_con as *mut CapSession) };
    if !sess.ring.active.load(Ordering::Acquire)
        || sess.s.closing.load(Ordering::Relaxed)
        || sess.s.gen.load(Ordering::Relaxed) != sess.gen
    {
        return ca::NO_ERR;
    }
    if in_number_frames == 0 || sess.dev_asbd.m_bytes_per_frame == 0 {
        return ca::NO_ERR;
    }
    let max_in = (sess.hw_scratch.len() as u32) / sess.dev_asbd.m_bytes_per_frame;
    if in_number_frames > max_in {
        in_number_frames = max_in;
    }
    if in_number_frames == 0 {
        return ca::NO_ERR;
    }

    let mut in_abl = ca::AudioBufferList {
        m_number_buffers: 1,
        m_buffers: [ca::AudioBuffer {
            m_number_channels: sess.dev_asbd.m_channels_per_frame,
            m_data_byte_size: in_number_frames * sess.dev_asbd.m_bytes_per_frame,
            m_data: sess.hw_scratch.as_mut_ptr().cast(),
        }],
    };
    // SAFETY: `sess.unit` is started and `in_abl` points into `sess.hw_scratch` of sufficient size.
    let err = unsafe {
        ca::AudioUnitRender(
            sess.unit,
            io_action_flags,
            in_time_stamp,
            in_bus_number,
            in_number_frames,
            &mut in_abl,
        )
    };
    if err != ca::NO_ERR {
        return err;
    }

    sess.conv_src = sess.hw_scratch.as_ptr();
    sess.conv_src_frames = in_number_frames;
    let sess_ptr: *mut c_void = (sess as *mut CapSession).cast();
    loop {
        let mut out_frames = (sess.conv_scratch.len() as u32) / sess.s.frame;
        let mut out_abl = ca::AudioBufferList {
            m_number_buffers: 1,
            m_buffers: [ca::AudioBuffer {
                m_number_channels: sess.s.channels,
                m_data_byte_size: out_frames * sess.s.frame,
                m_data: sess.conv_scratch.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: `sess.conv` is initialized, `out_abl` points into `sess.conv_scratch`, and
        // `sess_ptr` remains valid for the duration of `AudioConverterFillComplexBuffer`.
        let cerr = unsafe {
            ca::AudioConverterFillComplexBuffer(
                sess.conv,
                Some(cap_conv_data_proc),
                sess_ptr,
                &mut out_frames,
                &mut out_abl,
                ptr::null_mut(),
            )
        };
        if out_frames > 0 {
            let bytes = (out_frames as usize) * (sess.s.frame as usize);
            sess.ring.push(sess.s.wake_wr, &sess.conv_scratch[..bytes]);
        }
        if cerr == CAP_CONV_NO_DATA || cerr != ca::NO_ERR || out_frames == 0 {
            break;
        }
    }
    ca::NO_ERR
}

fn run_sine_loop(s: &CapStream, ring: &CapRing, gen: u64) {
    let mut buf = [0u8; 512 * 8];
    let mut phase = 0.0f64;
    let phase_inc = 2.0 * PI * 440.0 / f64::from(s.rate);
    let t0 = Instant::now();
    let mut generated = 0u64;
    while !s.closing.load(Ordering::Acquire)
        && s.gen.load(Ordering::Acquire) == gen
        && ring.active.load(Ordering::Acquire)
    {
        thread::sleep(Duration::from_micros(5000));
        if s.closing.load(Ordering::Acquire)
            || s.gen.load(Ordering::Acquire) != gen
            || !ring.active.load(Ordering::Acquire)
        {
            break;
        }
        let due = (t0.elapsed().as_secs_f64() * f64::from(s.rate)) as u64;
        while generated < due {
            let n = (due - generated).min(512) as usize;
            for i in 0..n {
                let val = 0.25 * phase.sin();
                phase += phase_inc;
                if phase >= 2.0 * PI {
                    phase -= 2.0 * PI;
                }
                let frame_off = i * (s.frame as usize);
                if s.f32_fmt {
                    let fv = (val as f32).to_ne_bytes();
                    for c in 0..(s.channels as usize) {
                        let off = frame_off + c * 4;
                        buf[off..off + 4].copy_from_slice(&fv);
                    }
                } else {
                    let sv = ((val * 32767.0).round_ties_even() as i16).to_ne_bytes();
                    for c in 0..(s.channels as usize) {
                        let off = frame_off + c * 2;
                        buf[off..off + 2].copy_from_slice(&sv);
                    }
                }
            }
            ring.push(s.wake_wr, &buf[..n * (s.frame as usize)]);
            generated += n as u64;
        }
    }
}

fn cap_worker(job: Arc<CapStartJob>) {
    let s = &job.s;
    let gen = job.gen;

    match job.mode {
        CapWorkerMode::Hang => {
            thread::sleep(Duration::from_secs(5));
            job.commit(MN_AUDIO_ERR_TIMEOUT);
            return;
        }
        CapWorkerMode::Sine => {
            if !job.is_aborted() && job.commit(MN_AUDIO_OK) {
                if let Some(ref ring) = job.ring {
                    run_sine_loop(s, ring, gen);
                }
            }
            return;
        }
        CapWorkerMode::Real => {}
    }

    let Some(ref ring) = job.ring else {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    };

    // Real CoreAudio HALOutput + AudioConverter capture path.
    let mut dev_id: u32 = ca::K_AUDIO_OBJECT_UNKNOWN;
    let mut prop_sz = std::mem::size_of::<u32>() as u32;
    let dev_addr = ca::AudioObjectPropertyAddress {
        m_selector: ca::K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
        m_scope: ca::K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        m_element: ca::K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    // SAFETY: `dev_addr` and `dev_id` match CoreAudio's `AudioDeviceID` property query.
    let dev_rc = unsafe {
        ca::AudioObjectGetPropertyData(
            ca::K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &dev_addr,
            0,
            ptr::null(),
            &mut prop_sz,
            (&mut dev_id as *mut u32).cast(),
        )
    };
    if dev_rc != ca::NO_ERR || dev_id == ca::K_AUDIO_OBJECT_UNKNOWN {
        job.commit(MN_AUDIO_ERR_NODEV);
        return;
    }

    let cfg_addr = ca::AudioObjectPropertyAddress {
        m_selector: ca::K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
        m_scope: ca::K_AUDIO_DEVICE_PROPERTY_SCOPE_INPUT,
        m_element: ca::K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut cfg_sz: u32 = 0;
    // SAFETY: `cfg_addr` and `cfg_sz` are valid CoreAudio property size query arguments.
    let sz_rc = unsafe {
        ca::AudioObjectGetPropertyDataSize(dev_id, &cfg_addr, 0, ptr::null(), &mut cfg_sz)
    };
    if sz_rc != ca::NO_ERR || (cfg_sz as usize) < std::mem::size_of::<ca::AudioBufferList>() {
        job.commit(MN_AUDIO_ERR_NODEV);
        return;
    }

    let words = (cfg_sz as usize).div_ceil(8);
    let mut abl_words = vec![0u64; words];
    let abl_ptr = abl_words.as_mut_ptr().cast::<ca::AudioBufferList>();
    let mut input_ch = 0u32;
    // SAFETY: `abl_words` has >= `cfg_sz` bytes and 8-byte alignment for `AudioBufferList`.
    if unsafe {
        ca::AudioObjectGetPropertyData(
            dev_id,
            &cfg_addr,
            0,
            ptr::null(),
            &mut cfg_sz,
            abl_ptr.cast(),
        )
    } == ca::NO_ERR
    {
        let header_off = std::mem::offset_of!(ca::AudioBufferList, m_buffers);
        let max_bufs =
            (cfg_sz as usize).saturating_sub(header_off) / std::mem::size_of::<ca::AudioBuffer>();
        // SAFETY: `abl_ptr` holds a valid `AudioBufferList` populated by CoreAudio within `cfg_sz`.
        unsafe {
            let n_bufs = ((*abl_ptr).m_number_buffers as usize).min(max_bufs);
            let bufs_ptr = abl_ptr
                .cast::<u8>()
                .add(header_off)
                .cast::<ca::AudioBuffer>();
            for i in 0..n_bufs {
                input_ch += (*bufs_ptr.add(i)).m_number_channels;
            }
        }
    }
    if input_ch == 0 {
        job.commit(MN_AUDIO_ERR_NODEV);
        return;
    }

    let dev_desc = tcc::describe_input_device(dev_id);
    eprintln!(
        "mn-audio: capture stream {}: device='{}' tcc={}",
        s.id,
        dev_desc,
        if job.auth == tcc::MN_MIC_AUTHORIZED {
            "authorized"
        } else {
            "not_determined"
        }
    );

    if job.is_aborted() {
        return;
    }

    const HAL_DESC: ca::AudioComponentDescription = ca::AudioComponentDescription {
        component_type: ca::K_AUDIO_UNIT_TYPE_OUTPUT,
        component_sub_type: ca::K_AUDIO_UNIT_SUB_TYPE_HAL_OUTPUT,
        component_manufacturer: ca::K_AUDIO_UNIT_MANUFACTURER_APPLE,
        component_flags: 0,
        component_flags_mask: 0,
    };

    let mut sess = Box::new(CapSession {
        s: Arc::clone(s),
        ring: Arc::clone(ring),
        gen,
        unit: ptr::null_mut(),
        conv: ptr::null_mut(),
        dev_asbd: ca::AudioStreamBasicDescription::default(),
        guest_asbd: ca::AudioStreamBasicDescription::default(),
        hw_scratch: Vec::new(),
        conv_scratch: Vec::new(),
        conv_src: ptr::null(),
        conv_src_frames: 0,
        started: false,
    });

    // SAFETY: `HAL_DESC` is a valid `AudioComponentDescription`.
    let comp = unsafe { ca::AudioComponentFindNext(ptr::null_mut(), &HAL_DESC) };
    let one: u32 = 1;
    let zero: u32 = 0;
    // SAFETY: `comp` is checked non-null, and `EnableIO` / `CurrentDevice` match HALOutput sizes.
    let setup_ok = !comp.is_null()
        && unsafe {
            ca::AudioComponentInstanceNew(comp, &mut sess.unit) == ca::NO_ERR
                && ca::AudioUnitSetProperty(
                    sess.unit,
                    ca::K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO,
                    ca::K_AUDIO_UNIT_SCOPE_INPUT,
                    1,
                    (&one as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                ) == ca::NO_ERR
                && ca::AudioUnitSetProperty(
                    sess.unit,
                    ca::K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO,
                    ca::K_AUDIO_UNIT_SCOPE_OUTPUT,
                    0,
                    (&zero as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                ) == ca::NO_ERR
                && ca::AudioUnitSetProperty(
                    sess.unit,
                    ca::K_AUDIO_OUTPUT_UNIT_PROPERTY_CURRENT_DEVICE,
                    ca::K_AUDIO_UNIT_SCOPE_GLOBAL,
                    0,
                    (&dev_id as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                ) == ca::NO_ERR
        };
    if !setup_ok {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    }

    let mut hw_asbd = ca::AudioStreamBasicDescription::default();
    let mut asbd_sz = std::mem::size_of::<ca::AudioStreamBasicDescription>() as u32;
    // SAFETY: `sess.unit` is valid and `hw_asbd` receives `StreamFormat` on input bus 1.
    if unsafe {
        ca::AudioUnitGetProperty(
            sess.unit,
            ca::K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            ca::K_AUDIO_UNIT_SCOPE_INPUT,
            1,
            (&mut hw_asbd as *mut ca::AudioStreamBasicDescription).cast(),
            &mut asbd_sz,
        )
    } != ca::NO_ERR
    {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    }

    let hw_ch = if hw_asbd.m_channels_per_frame != 0 {
        hw_asbd.m_channels_per_frame
    } else {
        input_ch
    };
    sess.dev_asbd = ca::AudioStreamBasicDescription {
        m_sample_rate: if hw_asbd.m_sample_rate > 0.0 {
            hw_asbd.m_sample_rate
        } else {
            48_000.0
        },
        m_format_id: ca::K_AUDIO_FORMAT_LINEAR_PCM,
        m_format_flags: ca::K_AUDIO_FORMAT_FLAG_IS_FLOAT | ca::K_AUDIO_FORMAT_FLAG_IS_PACKED,
        m_bytes_per_packet: hw_ch * 4,
        m_frames_per_packet: 1,
        m_bytes_per_frame: hw_ch * 4,
        m_channels_per_frame: hw_ch,
        m_bits_per_channel: 32,
        m_reserved: 0,
    };
    sess.guest_asbd = ca::AudioStreamBasicDescription {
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

    // SAFETY: `sess.unit`, `dev_asbd`, and `guest_asbd` are initialized and valid.
    let fmt_ok = unsafe {
        ca::AudioUnitSetProperty(
            sess.unit,
            ca::K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            ca::K_AUDIO_UNIT_SCOPE_OUTPUT,
            1,
            (&sess.dev_asbd as *const ca::AudioStreamBasicDescription).cast(),
            std::mem::size_of::<ca::AudioStreamBasicDescription>() as u32,
        ) == ca::NO_ERR
            && ca::AudioConverterNew(&sess.dev_asbd, &sess.guest_asbd, &mut sess.conv) == ca::NO_ERR
    };
    if !fmt_ok {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    }

    if sess.dev_asbd.m_channels_per_frame != sess.guest_asbd.m_channels_per_frame {
        let ch_map: [i32; 2] = [
            0,
            if sess.dev_asbd.m_channels_per_frame > 1 {
                1
            } else {
                0
            },
        ];
        // SAFETY: `sess.conv` is valid and `ch_map` has `s.channels` (1 or 2) `i32` entries.
        unsafe {
            ca::AudioConverterSetProperty(
                sess.conv,
                ca::K_AUDIO_CONVERTER_CHANNEL_MAP,
                s.channels * (std::mem::size_of::<i32>() as u32),
                ch_map.as_ptr().cast(),
            );
        }
    }

    let mut max_frames: u32 = 4096;
    let mut mf_sz = std::mem::size_of::<u32>() as u32;
    // SAFETY: `sess.unit` is valid and `max_frames` receives `MaximumFramesPerSlice`.
    if unsafe {
        ca::AudioUnitGetProperty(
            sess.unit,
            ca::K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE,
            ca::K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            (&mut max_frames as *mut u32).cast(),
            &mut mf_sz,
        )
    } != ca::NO_ERR
        || max_frames < 4096
    {
        max_frames = 4096;
    }
    if max_frames > 16_384 {
        max_frames = 16_384;
    }

    let max_out_frames = ((f64::from(max_frames) * f64::from(s.rate) / sess.dev_asbd.m_sample_rate)
        .ceil() as u32)
        + 64;
    let hw_bytes = (max_frames as usize) * (sess.dev_asbd.m_bytes_per_frame as usize);
    let conv_bytes = (max_out_frames as usize) * (s.frame as usize);
    if sess.hw_scratch.try_reserve_exact(hw_bytes).is_err()
        || sess.conv_scratch.try_reserve_exact(conv_bytes).is_err()
    {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    }
    sess.hw_scratch.resize(hw_bytes, 0);
    sess.conv_scratch.resize(conv_bytes, 0);

    let sess_raw: *mut c_void = (&mut *sess as *mut CapSession).cast();
    let cb = ca::AURenderCallbackStruct {
        input_proc: Some(cap_input_cb),
        input_proc_ref_con: sess_raw,
    };
    // SAFETY: `sess` is heap-allocated (`Box<CapSession>`) and remains pinned until `Drop`
    // uninitializes and disposes `sess.unit`.
    let init_ok = unsafe {
        ca::AudioUnitSetProperty(
            sess.unit,
            ca::K_AUDIO_OUTPUT_UNIT_PROPERTY_SET_INPUT_CALLBACK,
            ca::K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            (&cb as *const ca::AURenderCallbackStruct).cast(),
            std::mem::size_of::<ca::AURenderCallbackStruct>() as u32,
        ) == ca::NO_ERR
            && ca::AudioUnitInitialize(sess.unit) == ca::NO_ERR
    };
    if !init_ok {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    }

    if job.is_aborted() {
        return;
    }

    // SAFETY: `sess.unit` is initialized and ready to start.
    if unsafe { ca::AudioOutputUnitStart(sess.unit) } != ca::NO_ERR {
        job.commit(MN_AUDIO_ERR_IO);
        return;
    }
    sess.started = true;

    // Check cancellation atomically before publishing active=1; if 200 ms elapsed, stop & tear
    // down without streaming a single frame.
    if s.closing.load(Ordering::Acquire)
        || s.gen.load(Ordering::Acquire) != gen
        || !job.commit(MN_AUDIO_OK)
    {
        return;
    }

    while !s.closing.load(Ordering::Acquire) && s.gen.load(Ordering::Acquire) == gen {
        thread::sleep(Duration::from_micros(10_000));
    }
}

fn cap_flush_tx(fd: i32, conn: &mut CapConn) -> Result<(), ()> {
    while conn.tx_off < conn.tx_len {
        let ptr = conn.tx_buf[conn.tx_off..conn.tx_len].as_ptr();
        let len = conn.tx_len - conn.tx_off;
        // SAFETY: `fd` is an open socket and `ptr..ptr+len` is within `conn.tx_buf`.
        let sent = unsafe { libc::send(fd, ptr.cast(), len, libc::MSG_DONTWAIT) };
        if sent < 0 {
            let e = last_errno();
            if e == libc::EINTR {
                continue;
            }
            if e == libc::EAGAIN || e == libc::EWOULDBLOCK {
                return Ok(());
            }
            return Err(());
        }
        if sent == 0 {
            return Err(());
        }
        conn.tx_off += sent as usize;
    }
    conn.tx_off = 0;
    conn.tx_len = 0;
    Ok(())
}

fn cap_stop_active(s: &CapStream, conn: &mut CapConn) {
    if let Some(ring) = conn.active_ring.take() {
        ring.active.store(false, Ordering::Release);
    }
    s.gen.fetch_add(1, Ordering::AcqRel);
}

fn cap_compact_tx(conn: &mut CapConn) {
    if conn.tx_off > 0 {
        conn.tx_buf.copy_within(conn.tx_off..conn.tx_len, 0);
        conn.tx_len -= conn.tx_off;
        conn.tx_off = 0;
    }
}

fn cap_send_status(fd: i32, conn: &mut CapConn, code: u32) -> Result<(), ()> {
    cap_flush_tx(fd, conn)?;
    let msg = MnAudioMsg {
        msg_type: MN_AUDIO_STATUS,
        bytes: code,
    }
    .to_le_bytes();
    if conn.tx_off > 0 && conn.tx_len + msg.len() > conn.tx_buf.len() {
        cap_compact_tx(conn);
    }
    if conn.tx_len + msg.len() > conn.tx_buf.len() {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` references valid socket `fd`.
        if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
            return Err(());
        }
        cap_flush_tx(fd, conn)?;
        cap_compact_tx(conn);
        if conn.tx_len + msg.len() > conn.tx_buf.len() {
            return Err(());
        }
    }
    conn.tx_buf[conn.tx_len..conn.tx_len + msg.len()].copy_from_slice(&msg);
    conn.tx_len += msg.len();
    cap_flush_tx(fd, conn)
}

fn cap_drain_ring(fd: i32, conn: &mut CapConn) -> Result<(), ()> {
    cap_flush_tx(fd, conn)?;
    if conn.tx_off < conn.tx_len {
        return Ok(());
    }
    let Some(ring) = conn.active_ring.as_ref().map(Arc::clone) else {
        return Ok(());
    };
    let max_chunk = (CAP_TX_CHUNK as u64) - ((CAP_TX_CHUNK as u64) % u64::from(ring.frame));
    let hdr_len = std::mem::size_of::<MnAudioMsg>();
    while conn
        .active_ring
        .as_ref()
        .is_some_and(|r| Arc::ptr_eq(r, &ring))
        && ring.active.load(Ordering::Relaxed)
    {
        let w = ring.w.load(Ordering::Acquire);
        let r = ring.r.load(Ordering::Relaxed);
        let avail = w.saturating_sub(r);
        if avail < u64::from(ring.frame) {
            break;
        }
        let mut chunk = avail.min(max_chunk);
        chunk -= chunk % u64::from(ring.frame);
        let hdr = MnAudioMsg {
            msg_type: MN_AUDIO_DATA,
            bytes: chunk as u32,
        }
        .to_le_bytes();
        conn.tx_buf[..hdr_len].copy_from_slice(&hdr);

        let at = r & (ring.size - 1);
        let first = chunk.min(ring.size - at);
        let first_usize = first as usize;
        let chunk_usize = chunk as usize;
        // SAFETY: `ring.buf_ptr` holds `ring.size` bytes, `at + first <= ring.size`, and SPSC
        // producer never writes into `[r..w]`.
        unsafe {
            ptr::copy_nonoverlapping(
                ring.buf_ptr.add(at as usize),
                conn.tx_buf[hdr_len..].as_mut_ptr(),
                first_usize,
            );
            if chunk > first {
                ptr::copy_nonoverlapping(
                    ring.buf_ptr,
                    conn.tx_buf[hdr_len + first_usize..].as_mut_ptr(),
                    chunk_usize - first_usize,
                );
            }
        }
        ring.r.store(r + chunk, Ordering::Release);
        conn.tx_off = 0;
        conn.tx_len = hdr_len + chunk_usize;
        conn.sent_bytes += chunk;
        cap_flush_tx(fd, conn)?;
        if conn.tx_off < conn.tx_len {
            break;
        }
    }
    Ok(())
}

fn cap_handle_start(fd: i32, s: &Arc<CapStream>, conn: &mut CapConn) -> Result<(), ()> {
    cap_stop_active(s, conn);
    let gen = s.gen.load(Ordering::Acquire);

    let input_mode = s.input_override.unwrap_or_else(InputMode::from_env);
    let (mode, auth) = match input_mode {
        InputMode::None => {
            eprintln!("mn-audio: capture stream {}: start mode=none", s.id);
            return cap_send_status(fd, conn, MN_AUDIO_ERR_NODEV);
        }
        InputMode::Denied => {
            eprintln!("mn-audio: capture stream {}: start mode=denied", s.id);
            return cap_send_status(fd, conn, MN_AUDIO_ERR_DENIED);
        }
        InputMode::Hang => {
            eprintln!("mn-audio: capture stream {}: start mode=hang", s.id);
            (CapWorkerMode::Hang, tcc::MN_MIC_AUTHORIZED)
        }
        InputMode::Sine => {
            eprintln!("mn-audio: capture stream {}: start mode=sine", s.id);
            (CapWorkerMode::Sine, tcc::MN_MIC_AUTHORIZED)
        }
        InputMode::Real => {
            let auth = tcc::mic_auth_status();
            if auth == tcc::MN_MIC_DENIED {
                eprintln!("mn-audio: capture stream {}: tcc=denied", s.id);
                return cap_send_status(fd, conn, MN_AUDIO_ERR_DENIED);
            }
            (CapWorkerMode::Real, auth)
        }
    };

    let ring = if mode == CapWorkerMode::Hang {
        None
    } else {
        match CapRing::new(s.ring_size, s.frame) {
            Some(r) => Some(r),
            None => return cap_send_status(fd, conn, MN_AUDIO_ERR_IO),
        }
    };

    let job = Arc::new(CapStartJob {
        s: Arc::clone(s),
        ring: ring.clone(),
        gen,
        mode,
        auth,
        state: AtomicU32::new(0),
        status: AtomicU32::new(MN_AUDIO_ERR_TIMEOUT),
        done_lock: Mutex::new(false),
        done_cv: Condvar::new(),
    });

    let worker_job = Arc::clone(&job);
    if thread::Builder::new()
        .name(format!("mn-audio-cap-{}", s.id))
        .spawn(move || cap_worker(worker_job))
        .is_err()
    {
        return cap_send_status(fd, conn, MN_AUDIO_ERR_IO);
    }

    let deadline = Duration::from_millis(CAP_START_TIMEOUT_MS);
    let guard = job.done_lock.lock().unwrap_or_else(|e| e.into_inner());
    let (mut guard, _wait_res) = job
        .done_cv
        .wait_timeout_while(guard, deadline, |done| !*done)
        .unwrap_or_else(|e| e.into_inner());

    let st = if *guard {
        job.status.load(Ordering::Acquire)
    } else if job
        .state
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        s.gen.fetch_add(1, Ordering::AcqRel);
        MN_AUDIO_ERR_TIMEOUT
    } else {
        while !*guard {
            guard = job.done_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        job.status.load(Ordering::Acquire)
    };

    if st == MN_AUDIO_OK {
        conn.active_ring = ring;
    }

    cap_send_status(fd, conn, st)?;
    if st == MN_AUDIO_OK {
        return cap_drain_ring(fd, conn);
    }
    Ok(())
}

pub(crate) fn serve_capture(
    fd: i32,
    h: &MnAudioHello,
    mut buffer_frames: u32,
    id: u32,
    cfg: &AudioConfig,
) {
    let mut wake = [-1i32; 2];
    // SAFETY: `wake` is a 2-element stack array for `pipe`.
    if unsafe { libc::pipe(wake.as_mut_ptr()) } != 0 {
        // SAFETY: `fd` is an open socket owned by this function.
        unsafe { libc::close(fd) };
        return;
    }
    for &pfd in &wake {
        // SAFETY: `pfd` is a valid pipe descriptor just created by `pipe()`.
        unsafe {
            let fl = libc::fcntl(pfd, libc::F_GETFL, 0);
            if fl >= 0 {
                libc::fcntl(pfd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
            libc::fcntl(pfd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }

    let f32_fmt = h.format == MN_AUDIO_F32;
    let frame = h.channels * if f32_fmt { 4 } else { 2 };
    if buffer_frames > 192_000 * 2 {
        buffer_frames = 192_000 * 2;
    }
    let min_bytes = (u64::from(h.rate) * u64::from(frame))
        .max(u64::from(buffer_frames) * u64::from(frame))
        .min(4 * 1024 * 1024);
    let mut ring_size = 64u64 * 1024;
    while ring_size < min_bytes {
        ring_size <<= 1;
    }

    let s = Arc::new(CapStream {
        id,
        rate: h.rate,
        channels: h.channels,
        frame,
        f32_fmt,
        ring_size,
        wake_rd: wake[0],
        wake_wr: wake[1],
        gen: AtomicU64::new(0),
        closing: AtomicBool::new(false),
        input_override: cfg.input,
    });
    let mut conn = CapConn::new();

    eprintln!(
        "mn-audio: capture stream {}: {} Hz, {} channels, {}",
        s.id,
        h.rate,
        h.channels,
        if s.f32_fmt { "float" } else { "s16" }
    );

    let mut msg_bytes = [0u8; std::mem::size_of::<MnAudioMsg>()];
    let mut drain_buf = [0u8; 64];
    loop {
        let mut fd_events = libc::POLLIN;
        if conn.tx_off < conn.tx_len {
            fd_events |= libc::POLLOUT;
        }
        let mut pfds = [
            libc::pollfd {
                fd,
                events: fd_events,
                revents: 0,
            },
            libc::pollfd {
                fd: s.wake_rd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` contains two valid open descriptors (`fd` and `s.wake_rd`).
        let n = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            if last_errno() == libc::EINTR {
                continue;
            }
            break;
        }
        if (pfds[1].revents & libc::POLLIN) != 0 {
            // SAFETY: `s.wake_rd` is open and nonblocking.
            while unsafe { libc::read(s.wake_rd, drain_buf.as_mut_ptr().cast(), drain_buf.len()) }
                > 0
            {}
        }
        if (pfds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
            if read_all(fd, &mut msg_bytes).is_err() {
                break;
            }
            let m = MnAudioMsg::from_le_bytes(msg_bytes);
            match m.msg_type {
                MN_AUDIO_START => {
                    if cap_handle_start(fd, &s, &mut conn).is_err() {
                        break;
                    }
                }
                MN_AUDIO_PAUSE | MN_AUDIO_STOP => {
                    cap_stop_active(&s, &mut conn);
                }
                _ => break,
            }
        }
        if ((pfds[0].revents & libc::POLLOUT) != 0 || (pfds[1].revents & libc::POLLIN) != 0)
            && cap_drain_ring(fd, &mut conn).is_err()
        {
            break;
        }
    }

    cap_stop_active(&s, &mut conn);
    s.closing.store(true, Ordering::Release);
    eprintln!(
        "mn-audio: capture stream {}: {} frames captured",
        s.id,
        conn.sent_bytes / u64::from(s.frame)
    );
    // SAFETY: `fd` is owned by this function and closed once on exit.
    unsafe { libc::close(fd) };
}
