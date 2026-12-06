use core::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_ushort, c_void, CStr};

pub const MN_AUDIO_PORT: u32 = 5102;
pub const MN_AUDIO_MAGIC: u32 = 0x3141_4e4d;
pub const MN_AUDIO_MAGIC2: u32 = 0x3241_4e4d;
pub const MN_AUDIO_MAGIC_CAP: u32 = 0x4341_4e4d;

pub const MN_AUDIO_S16: u32 = 0;
pub const MN_AUDIO_F32: u32 = 1;

pub const MN_AUDIO_DATA: u32 = 1;
pub const MN_AUDIO_START: u32 = 2;
pub const MN_AUDIO_STOP: u32 = 3;
pub const MN_AUDIO_PAUSE: u32 = 4;
pub const MN_AUDIO_STATUS: u32 = 5;

pub const MN_AUDIO_OK: u32 = 0;
pub const MN_AUDIO_ERR_DENIED: u32 = 1;
pub const MN_AUDIO_ERR_NODEV: u32 = 2;
pub const MN_AUDIO_ERR_TIMEOUT: u32 = 3;
pub const MN_AUDIO_ERR_IO: u32 = 4;

pub const AF_VSOCK: u16 = 40;
pub const VMADDR_CID_HOST: u32 = 2;

pub const SND_PCM_IOPLUG_VERSION: c_uint = (1 << 16) | 2;
pub const SND_PCM_IOPLUG_FLAG_BOUNDARY_WA: c_uint = 1 << 2;

pub const SND_PCM_STREAM_PLAYBACK: c_int = 0;
pub const SND_PCM_STREAM_CAPTURE: c_int = 1;

pub const SND_PCM_ACCESS_RW_INTERLEAVED: c_uint = 3;
pub const SND_PCM_FORMAT_S16_LE: c_int = 2;
pub const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;

pub const SND_PCM_IOPLUG_HW_ACCESS: c_int = 0;
pub const SND_PCM_IOPLUG_HW_FORMAT: c_int = 1;
pub const SND_PCM_IOPLUG_HW_CHANNELS: c_int = 2;
pub const SND_PCM_IOPLUG_HW_RATE: c_int = 3;
pub const SND_PCM_IOPLUG_HW_PERIOD_BYTES: c_int = 4;
pub const SND_PCM_IOPLUG_HW_BUFFER_BYTES: c_int = 5;
pub const SND_PCM_IOPLUG_HW_PERIODS: c_int = 6;

const RX_HDR: i32 = 0;
const RX_BODY: i32 = 1;

#[repr(C)]
pub struct SndPcm {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndPcmHwParams {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndPcmSwParams {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndOutput {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndPcmChmapQuery {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndPcmChmap {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndConfig {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SndConfigIteratorOpaque {
    _private: [u8; 0],
}

pub type SndConfigIterator = *mut SndConfigIteratorOpaque;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SndPcmChannelArea {
    pub addr: *mut c_void,
    pub first: c_uint,
    pub step: c_uint,
}

#[repr(C)]
pub struct SndPcmIoplug {
    pub version: c_uint,
    pub name: *const c_char,
    pub flags: c_uint,
    pub poll_fd: c_int,
    pub poll_events: c_uint,
    pub mmap_rw: c_uint,
    pub callback: *const SndPcmIoplugCallback,
    pub private_data: *mut c_void,
    pub pcm: *mut SndPcm,
    pub stream: c_int,
    pub state: c_int,
    pub appl_ptr: c_ulong,
    pub hw_ptr: c_ulong,
    pub nonblock: c_int,
    pub access: c_int,
    pub format: c_int,
    pub channels: c_uint,
    pub rate: c_uint,
    pub period_size: c_ulong,
    pub buffer_size: c_ulong,
}

#[repr(C)]
pub struct SndPcmIoplugCallback {
    pub start: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub stop: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub pointer: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_long>,
    pub transfer: Option<
        unsafe extern "C" fn(
            *mut SndPcmIoplug,
            *const SndPcmChannelArea,
            c_ulong,
            c_ulong,
        ) -> c_long,
    >,
    pub close: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub hw_params: Option<unsafe extern "C" fn(*mut SndPcmIoplug, *mut SndPcmHwParams) -> c_int>,
    pub hw_free: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub sw_params: Option<unsafe extern "C" fn(*mut SndPcmIoplug, *mut SndPcmSwParams) -> c_int>,
    pub prepare: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub drain: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub pause: Option<unsafe extern "C" fn(*mut SndPcmIoplug, c_int) -> c_int>,
    pub resume: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub poll_descriptors_count: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> c_int>,
    pub poll_descriptors:
        Option<unsafe extern "C" fn(*mut SndPcmIoplug, *mut libc::pollfd, c_uint) -> c_int>,
    pub poll_revents: Option<
        unsafe extern "C" fn(*mut SndPcmIoplug, *mut libc::pollfd, c_uint, *mut c_ushort) -> c_int,
    >,
    pub dump: Option<unsafe extern "C" fn(*mut SndPcmIoplug, *mut SndOutput)>,
    pub delay: Option<unsafe extern "C" fn(*mut SndPcmIoplug, *mut c_long) -> c_int>,
    pub query_chmaps: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> *mut *mut SndPcmChmapQuery>,
    pub get_chmap: Option<unsafe extern "C" fn(*mut SndPcmIoplug) -> *mut SndPcmChmap>,
    pub set_chmap: Option<unsafe extern "C" fn(*mut SndPcmIoplug, *const SndPcmChmap) -> c_int>,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct SockaddrVm {
    pub svm_family: u16,
    pub svm_reserved1: u16,
    pub svm_port: u32,
    pub svm_cid: u32,
    pub svm_zero: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MnAudioHello {
    pub magic: u32,
    pub rate: u32,
    pub channels: u32,
    pub format: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MnAudioHelloV2 {
    pub hello: MnAudioHello,
    pub buffer: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MnAudioMsg {
    pub r#type: u32,
    pub bytes: u32,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<SockaddrVm>() == 16);
    assert!(size_of::<MnAudioHello>() == 16);
    assert!(size_of::<MnAudioHelloV2>() == 20);
    assert!(size_of::<MnAudioMsg>() == 8);

    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<SndPcmIoplug>() == 120);
        assert!(offset_of!(SndPcmIoplug, version) == 0);
        assert!(offset_of!(SndPcmIoplug, name) == 8);
        assert!(offset_of!(SndPcmIoplug, flags) == 16);
        assert!(offset_of!(SndPcmIoplug, poll_fd) == 20);
        assert!(offset_of!(SndPcmIoplug, poll_events) == 24);
        assert!(offset_of!(SndPcmIoplug, mmap_rw) == 28);
        assert!(offset_of!(SndPcmIoplug, callback) == 32);
        assert!(offset_of!(SndPcmIoplug, private_data) == 40);
        assert!(offset_of!(SndPcmIoplug, pcm) == 48);
        assert!(offset_of!(SndPcmIoplug, stream) == 56);
        assert!(offset_of!(SndPcmIoplug, state) == 60);
        assert!(offset_of!(SndPcmIoplug, appl_ptr) == 64);
        assert!(offset_of!(SndPcmIoplug, hw_ptr) == 72);
        assert!(offset_of!(SndPcmIoplug, nonblock) == 80);
        assert!(offset_of!(SndPcmIoplug, access) == 84);
        assert!(offset_of!(SndPcmIoplug, format) == 88);
        assert!(offset_of!(SndPcmIoplug, channels) == 92);
        assert!(offset_of!(SndPcmIoplug, rate) == 96);
        assert!(offset_of!(SndPcmIoplug, period_size) == 104);
        assert!(offset_of!(SndPcmIoplug, buffer_size) == 112);

        assert!(size_of::<SndPcmIoplugCallback>() == 160);
        assert!(size_of::<SndPcmChannelArea>() == 16);
    }

    #[cfg(target_pointer_width = "32")]
    {
        assert!(size_of::<SndPcmIoplug>() == 80);
        assert!(offset_of!(SndPcmIoplug, version) == 0);
        assert!(offset_of!(SndPcmIoplug, name) == 4);
        assert!(offset_of!(SndPcmIoplug, flags) == 8);
        assert!(offset_of!(SndPcmIoplug, poll_fd) == 12);
        assert!(offset_of!(SndPcmIoplug, poll_events) == 16);
        assert!(offset_of!(SndPcmIoplug, mmap_rw) == 20);
        assert!(offset_of!(SndPcmIoplug, callback) == 24);
        assert!(offset_of!(SndPcmIoplug, private_data) == 28);
        assert!(offset_of!(SndPcmIoplug, pcm) == 32);
        assert!(offset_of!(SndPcmIoplug, stream) == 36);
        assert!(offset_of!(SndPcmIoplug, state) == 40);
        assert!(offset_of!(SndPcmIoplug, appl_ptr) == 44);
        assert!(offset_of!(SndPcmIoplug, hw_ptr) == 48);
        assert!(offset_of!(SndPcmIoplug, nonblock) == 52);
        assert!(offset_of!(SndPcmIoplug, access) == 56);
        assert!(offset_of!(SndPcmIoplug, format) == 60);
        assert!(offset_of!(SndPcmIoplug, channels) == 64);
        assert!(offset_of!(SndPcmIoplug, rate) == 68);
        assert!(offset_of!(SndPcmIoplug, period_size) == 72);
        assert!(offset_of!(SndPcmIoplug, buffer_size) == 76);

        assert!(size_of::<SndPcmIoplugCallback>() == 80);
        assert!(size_of::<SndPcmChannelArea>() == 12);
    }
};

#[cfg(all(target_os = "linux", not(test)))]
mod alsa_ffi {
    use super::*;

    unsafe extern "C" {
        pub static snd_lib_error: Option<
            unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char, ...),
        >;

        pub fn snd_pcm_ioplug_create(
            io: *mut SndPcmIoplug,
            name: *const c_char,
            stream: c_int,
            mode: c_int,
        ) -> c_int;
        pub fn snd_pcm_ioplug_delete(io: *mut SndPcmIoplug) -> c_int;
        pub fn snd_pcm_ioplug_set_param_list(
            io: *mut SndPcmIoplug,
            r#type: c_int,
            num_list: c_uint,
            list: *const c_uint,
        ) -> c_int;
        pub fn snd_pcm_ioplug_set_param_minmax(
            io: *mut SndPcmIoplug,
            r#type: c_int,
            min: c_uint,
            max: c_uint,
        ) -> c_int;
        pub fn snd_pcm_format_physical_width(format: c_int) -> c_int;
        pub fn snd_pcm_avail_update(pcm: *mut SndPcm) -> c_long;
        pub fn snd_config_iterator_first(node: *const SndConfig) -> SndConfigIterator;
        pub fn snd_config_iterator_next(iterator: SndConfigIterator) -> SndConfigIterator;
        pub fn snd_config_iterator_end(node: *const SndConfig) -> SndConfigIterator;
        pub fn snd_config_iterator_entry(iterator: SndConfigIterator) -> *mut SndConfig;
        pub fn snd_config_get_id(config: *const SndConfig, value: *mut *const c_char) -> c_int;
    }

    pub unsafe fn get_snd_lib_error(
    ) -> Option<unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char, ...)>
    {
        unsafe { snd_lib_error }
    }
}

#[cfg(not(all(target_os = "linux", not(test))))]
#[allow(dead_code)]
mod alsa_ffi {
    use super::*;

    #[allow(non_upper_case_globals)]
    pub static snd_lib_error: Option<
        unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char, ...),
    > = None;

    pub unsafe fn snd_pcm_ioplug_create(
        _io: *mut SndPcmIoplug,
        _name: *const c_char,
        _stream: c_int,
        _mode: c_int,
    ) -> c_int {
        -libc::ENOSYS
    }
    pub unsafe fn snd_pcm_ioplug_delete(_io: *mut SndPcmIoplug) -> c_int {
        0
    }
    pub unsafe fn snd_pcm_ioplug_set_param_list(
        _io: *mut SndPcmIoplug,
        _type: c_int,
        _num_list: c_uint,
        _list: *const c_uint,
    ) -> c_int {
        0
    }
    pub unsafe fn snd_pcm_ioplug_set_param_minmax(
        _io: *mut SndPcmIoplug,
        _type: c_int,
        _min: c_uint,
        _max: c_uint,
    ) -> c_int {
        0
    }
    pub unsafe fn snd_pcm_format_physical_width(format: c_int) -> c_int {
        if format == SND_PCM_FORMAT_FLOAT_LE {
            32
        } else {
            16
        }
    }
    pub unsafe fn snd_pcm_avail_update(_pcm: *mut SndPcm) -> c_long {
        0
    }
    pub unsafe fn snd_config_iterator_first(_node: *const SndConfig) -> SndConfigIterator {
        core::ptr::null_mut()
    }
    pub unsafe fn snd_config_iterator_next(_iterator: SndConfigIterator) -> SndConfigIterator {
        core::ptr::null_mut()
    }
    pub unsafe fn snd_config_iterator_end(_node: *const SndConfig) -> SndConfigIterator {
        core::ptr::null_mut()
    }
    pub unsafe fn snd_config_iterator_entry(_iterator: SndConfigIterator) -> *mut SndConfig {
        core::ptr::null_mut()
    }
    pub unsafe fn snd_config_get_id(
        _config: *const SndConfig,
        _value: *mut *const c_char,
    ) -> c_int {
        -1
    }
    pub unsafe fn get_snd_lib_error(
    ) -> Option<unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char, ...)>
    {
        snd_lib_error
    }
}

pub struct HeardBuf {
    pub buf: [u8; 64],
    pub len: usize,
}

impl HeardBuf {
    pub const fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    pub fn push_and_coalesce(&mut self, incoming: &[u8], played: &mut u64) {
        let space = self.buf.len() - self.len;
        let take = incoming.len().min(space);
        self.buf[self.len..self.len + take].copy_from_slice(&incoming[..take]);
        self.len += take;
        let whole = (self.len / 8) * 8;
        if whole > 0 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&self.buf[whole - 8..whole]);
            let v = u64::from_le_bytes(bytes);
            if v > *played {
                *played = v;
            }
            self.buf.copy_within(whole..self.len, 0);
            self.len -= whole;
        }
    }
}

impl Default for HeardBuf {
    fn default() -> Self {
        Self::new()
    }
}

pub struct CapRing {
    pub buf: Vec<u8>,
    pub size: u64,
    pub w: u64,
    pub r: u64,
    pub captured: u64,
}

impl CapRing {
    pub const fn new() -> Self {
        Self {
            buf: Vec::new(),
            size: 0,
            w: 0,
            r: 0,
            captured: 0,
        }
    }

    pub fn ensure_size(&mut self, need: u64) -> bool {
        if self.size >= need && !self.buf.is_empty() {
            return true;
        }
        let Ok(need_usize) = usize::try_from(need) else {
            return false;
        };
        let mut next_buf = Vec::new();
        if next_buf.try_reserve_exact(need_usize).is_err() {
            return false;
        }
        next_buf.resize(need_usize, 0);
        self.buf = next_buf;
        self.size = need;
        true
    }

    pub fn discard_avail(&mut self, frame: u32) {
        let frame_u64 = u64::from(frame.max(1));
        let avail_bytes = self.w - self.r;
        self.r += (avail_bytes / frame_u64) * frame_u64;
    }

    pub fn avail_frames(&self, frame: u32) -> u64 {
        (self.w - self.r) / u64::from(frame.max(1))
    }

    pub fn next_write_slice(&mut self, max_rem: usize) -> &mut [u8] {
        let size_usize = self.size as usize;
        let at = (self.w & (self.size - 1)) as usize;
        let chunk = max_rem.min(size_usize - at).min(size_usize / 2);
        &mut self.buf[at..at + chunk]
    }

    pub fn commit_write(&mut self, n: usize, frame: u32) {
        let frame_u64 = u64::from(frame.max(1));
        let used = self.w - self.r;
        let free_bytes = self.size - used;
        let n_u64 = n as u64;
        if n_u64 > free_bytes {
            let need = n_u64 - free_bytes;
            let drop_frames = need.div_ceil(frame_u64);
            let mut drop_bytes = drop_frames * frame_u64;
            if drop_bytes > used {
                drop_bytes = (used / frame_u64) * frame_u64;
            }
            self.r += drop_bytes;
        }
        let old_frames = self.w / frame_u64;
        self.w += n_u64;
        let new_frames = self.w / frame_u64;
        self.captured += new_frames - old_frames;
    }

    pub fn read_frames(&mut self, todo: u64, frame: u32, dst: &mut [u8]) -> u64 {
        let frame_u64 = u64::from(frame.max(1));
        let bytes = todo * frame_u64;
        let bytes_usize = bytes as usize;
        let size_usize = self.size as usize;
        let at = (self.r & (self.size - 1)) as usize;
        let first = bytes_usize.min(size_usize - at);
        dst[..first].copy_from_slice(&self.buf[at..at + first]);
        if bytes_usize > first {
            dst[first..bytes_usize].copy_from_slice(&self.buf[..bytes_usize - first]);
        }
        self.r += bytes;
        todo
    }
}

impl Default for CapRing {
    fn default() -> Self {
        Self::new()
    }
}

pub fn calc_cap_ring_size(rate: u32, frame: u32) -> u64 {
    let mut need: u64 = 256 * 1024;
    let one_sec = u64::from(rate) * u64::from(frame);
    while need < one_sec {
        need <<= 1;
    }
    need
}

pub fn calc_period_ns(period_size: u64, rate: u32) -> i64 {
    if rate == 0 {
        return 0;
    }
    let num = 1_000_000_000_i128 * i128::from(period_size);
    (num / i128::from(rate)) as i64
}

pub struct MnState {
    pub io: SndPcmIoplug,
    pub fd: c_int,
    pub tried: bool,
    pub timer: c_int,
    pub is_capture: bool,
    pub frame: u32,
    pub sent: u64,
    pub played: u64,
    pub base: u64,
    pub running: bool,
    pub clock_start: f64,
    pub clock_played: u64,
    pub heard: HeardBuf,
    pub cap: CapRing,
    pub cap_err: bool,
    pub rx_state: i32,
    pub rx_msg: [u8; 8],
    pub rx_hdr_off: usize,
    pub rx_body_rem: u32,
}

impl MnState {
    fn new(is_capture: bool, timer: c_int) -> Self {
        Self {
            io: SndPcmIoplug {
                version: SND_PCM_IOPLUG_VERSION,
                name: c"MacNeutron audio".as_ptr(),
                flags: SND_PCM_IOPLUG_FLAG_BOUNDARY_WA,
                poll_fd: timer,
                poll_events: libc::POLLIN as c_uint,
                mmap_rw: 0,
                callback: &CALLBACKS,
                private_data: core::ptr::null_mut(),
                pcm: core::ptr::null_mut(),
                stream: 0,
                state: 0,
                appl_ptr: 0,
                hw_ptr: 0,
                nonblock: 0,
                access: 0,
                format: 0,
                channels: 0,
                rate: 0,
                period_size: 0,
                buffer_size: 0,
            },
            fd: -1,
            tried: false,
            timer,
            is_capture,
            frame: 0,
            sent: 0,
            played: 0,
            base: 0,
            running: false,
            clock_start: 0.0,
            clock_played: 0,
            heard: HeardBuf::new(),
            cap: CapRing::new(),
            cap_err: false,
            rx_state: RX_HDR,
            rx_msg: [0; 8],
            rx_hdr_off: 0,
            rx_body_rem: 0,
        }
    }
}

fn now() -> f64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `t` is a valid mutable `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut t) };
    (t.tv_sec as f64) + (t.tv_nsec as f64) / 1e9
}

fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn as_bytes<T>(val: &T) -> &[u8] {
    // SAFETY: `T` is a plain `#[repr(C)]` struct with no padding or uninitialized bytes.
    unsafe {
        core::slice::from_raw_parts((val as *const T).cast::<u8>(), core::mem::size_of::<T>())
    }
}

fn restart_clock(m: &mut MnState) {
    m.clock_start = now();
    m.clock_played = m.played;
}

fn lose_host(m: &mut MnState) {
    if m.fd >= 0 {
        // SAFETY: `m.fd` is an open socket descriptor.
        unsafe { libc::close(m.fd) };
        m.fd = -1;
    }
    m.played = m.sent;
    restart_clock(m);
}

#[cfg(target_os = "linux")]
const SEND_FLAGS: c_int = libc::MSG_NOSIGNAL;
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: c_int = 0;

fn send_all(m: &mut MnState, buf: &[u8]) -> c_int {
    let mut off = 0;
    while off < buf.len() && m.fd >= 0 {
        // SAFETY: `m.fd` is open and `buf[off..]` is valid readable memory.
        let k = unsafe {
            libc::send(
                m.fd,
                buf[off..].as_ptr().cast(),
                buf.len() - off,
                SEND_FLAGS,
            )
        };
        if k < 0 && last_errno() == libc::EINTR {
            continue;
        }
        if k <= 0 {
            lose_host(m);
        } else {
            off += k as usize;
        }
    }
    if m.fd >= 0 {
        0
    } else {
        -1
    }
}

fn tell(m: &mut MnState, msg_type: u32) {
    let msg = MnAudioMsg {
        r#type: msg_type,
        bytes: 0,
    };
    if m.fd >= 0 {
        let _ = send_all(m, as_bytes(&msg));
    }
}

fn hear(m: &mut MnState, mut timeout_ms: c_int) {
    if m.fd < 0 {
        if m.running {
            let due = m.clock_played + ((now() - m.clock_start) * f64::from(m.io.rate)) as u64;
            m.played = due.min(m.sent);
        }
        return;
    }
    let mut p = libc::pollfd {
        fd: m.fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `p` points to 1 valid `pollfd` entry.
    while unsafe { libc::poll(&raw mut p, 1, timeout_ms) } > 0 {
        let mut tmp = [0u8; 64];
        let max_read = tmp.len() - m.heard.len;
        if max_read == 0 {
            break;
        }
        // SAFETY: `m.fd` is open and `tmp[..max_read]` is valid writable memory.
        let n = unsafe { libc::recv(m.fd, tmp.as_mut_ptr().cast(), max_read, libc::MSG_DONTWAIT) };
        let err = last_errno();
        if n == 0 || (n < 0 && err != libc::EAGAIN && err != libc::EINTR) {
            lose_host(m);
            return;
        }
        if n > 0 {
            m.heard.push_and_coalesce(&tmp[..n as usize], &mut m.played);
        }
        timeout_ms = 0;
    }
}

#[cfg(target_os = "linux")]
fn connect_vsock() -> c_int {
    // SAFETY: standard Linux `socket(2)` syscall for AF_VSOCK.
    let s = unsafe {
        libc::socket(
            c_int::from(AF_VSOCK),
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if s < 0 {
        return -1;
    }
    let addr = SockaddrVm {
        svm_family: AF_VSOCK,
        svm_reserved1: 0,
        svm_port: MN_AUDIO_PORT,
        svm_cid: VMADDR_CID_HOST,
        svm_zero: [0; 4],
    };
    // SAFETY: `s` is an open socket and `addr` is a valid 16-byte `sockaddr_vm`.
    let mut r = unsafe {
        libc::connect(
            s,
            (&raw const addr).cast::<libc::sockaddr>(),
            core::mem::size_of::<SockaddrVm>() as libc::socklen_t,
        )
    };
    if r != 0 && last_errno() == libc::EINPROGRESS {
        let mut p = libc::pollfd {
            fd: s,
            events: libc::POLLOUT,
            revents: 0,
        };
        let mut err: c_int = 0;
        let mut len = core::mem::size_of::<c_int>() as libc::socklen_t;
        // SAFETY: `p` and `s` are valid; `err` and `len` are valid stack outputs.
        let ok = unsafe { libc::poll(&raw mut p, 1, 500) } == 1
            && unsafe {
                libc::getsockopt(
                    s,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&raw mut err).cast(),
                    &raw mut len,
                )
            } == 0
            && err == 0;
        r = if ok { 0 } else { -1 };
    }
    if r != 0 {
        // SAFETY: `s` is an open descriptor.
        unsafe { libc::close(s) };
        return -1;
    }
    // SAFETY: `s` is open.
    let flags = unsafe { libc::fcntl(s, libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: `s` is open.
        unsafe { libc::fcntl(s, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
    }
    s
}

#[cfg(not(target_os = "linux"))]
fn connect_vsock() -> c_int {
    -1
}

fn connect_host(m: &mut MnState) -> c_int {
    let s = connect_vsock();
    if s < 0 {
        return -1;
    }
    m.fd = s;
    m.sent = 0;
    m.played = 0;
    m.heard.len = 0;
    let h = MnAudioHelloV2 {
        hello: MnAudioHello {
            magic: MN_AUDIO_MAGIC2,
            rate: m.io.rate,
            channels: m.io.channels,
            format: if m.io.format == SND_PCM_FORMAT_FLOAT_LE {
                MN_AUDIO_F32
            } else {
                MN_AUDIO_S16
            },
        },
        #[allow(clippy::unnecessary_cast)]
        buffer: m.io.buffer_size as u32,
    };
    send_all(m, as_bytes(&h))
}

#[cfg(target_os = "linux")]
fn set_timerfd(timer: c_int, interval_ns: i64, value_ns: i64) {
    if timer < 0 {
        return;
    }
    let spec = libc::itimerspec {
        it_interval: libc::timespec {
            tv_sec: (interval_ns / 1_000_000_000) as libc::time_t,
            tv_nsec: (interval_ns % 1_000_000_000) as c_long,
        },
        it_value: libc::timespec {
            tv_sec: (value_ns / 1_000_000_000) as libc::time_t,
            tv_nsec: (value_ns % 1_000_000_000) as c_long,
        },
    };
    // SAFETY: `timer` is a valid timerfd and `spec` is a valid `itimerspec`.
    unsafe { libc::timerfd_settime(timer, 0, &raw const spec, core::ptr::null_mut()) };
}

#[cfg(not(target_os = "linux"))]
fn set_timerfd(_timer: c_int, _interval_ns: i64, _value_ns: i64) {}

fn cap_lose_host(m: &mut MnState) {
    if m.fd >= 0 {
        // SAFETY: `m.fd` is an open socket descriptor.
        unsafe { libc::close(m.fd) };
        m.fd = -1;
    }
    m.cap_err = true;
    m.running = false;
    set_timerfd(m.timer, 0, 1);
}

fn cap_send_all(m: &mut MnState, buf: &[u8]) -> c_int {
    let mut off = 0;
    while off < buf.len() && m.fd >= 0 {
        // SAFETY: `m.fd` is open and `buf[off..]` is valid readable memory.
        let k = unsafe {
            libc::send(
                m.fd,
                buf[off..].as_ptr().cast(),
                buf.len() - off,
                SEND_FLAGS,
            )
        };
        if k < 0 && last_errno() == libc::EINTR {
            continue;
        }
        if k <= 0 {
            cap_lose_host(m);
            return -1;
        }
        off += k as usize;
    }
    if m.fd >= 0 {
        0
    } else {
        -1
    }
}

fn connect_cap_host(m: &mut MnState) -> c_int {
    let s = connect_vsock();
    if s < 0 {
        return -1;
    }
    m.fd = s;
    m.cap.w = 0;
    m.cap.r = 0;
    m.cap.captured = 0;
    m.base = 0;
    m.cap_err = false;
    m.rx_state = RX_HDR;
    m.rx_hdr_off = 0;
    m.rx_body_rem = 0;
    let h = MnAudioHelloV2 {
        hello: MnAudioHello {
            magic: MN_AUDIO_MAGIC_CAP,
            rate: m.io.rate,
            channels: m.io.channels,
            format: if m.io.format == SND_PCM_FORMAT_FLOAT_LE {
                MN_AUDIO_F32
            } else {
                MN_AUDIO_S16
            },
        },
        #[allow(clippy::unnecessary_cast)]
        buffer: m.io.buffer_size as u32,
    };
    cap_send_all(m, as_bytes(&h))
}

fn cap_rx_step(m: &mut MnState, discard_data: bool, got_status: Option<&mut (bool, u32)>) -> i32 {
    if m.rx_state == RX_HDR {
        let rem = m.rx_msg.len() - m.rx_hdr_off;
        // SAFETY: `m.fd` is open and `m.rx_msg[m.rx_hdr_off..]` is valid writable memory.
        let n = unsafe {
            libc::recv(
                m.fd,
                m.rx_msg[m.rx_hdr_off..].as_mut_ptr().cast(),
                rem,
                libc::MSG_DONTWAIT,
            )
        };
        if n < 0 {
            let err = last_errno();
            if err == libc::EINTR {
                return 1;
            }
            if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                return 0;
            }
            cap_lose_host(m);
            return -1;
        }
        if n == 0 {
            cap_lose_host(m);
            return -1;
        }
        m.rx_hdr_off += n as usize;
        if m.rx_hdr_off < m.rx_msg.len() {
            return 1;
        }
        m.rx_hdr_off = 0;
        let msg_type = u32::from_le_bytes(m.rx_msg[0..4].try_into().unwrap());
        let msg_bytes = u32::from_le_bytes(m.rx_msg[4..8].try_into().unwrap());
        if msg_type == MN_AUDIO_STATUS {
            if let Some(out) = got_status {
                *out = (true, msg_bytes);
                return 0;
            }
            if msg_bytes != MN_AUDIO_OK {
                m.cap_err = true;
                m.running = false;
                return -1;
            }
            return 1;
        }
        if msg_type == MN_AUDIO_DATA {
            if msg_bytes > 0 {
                m.rx_state = RX_BODY;
                m.rx_body_rem = msg_bytes;
            }
            return 1;
        }
        cap_lose_host(m);
        return -1;
    }

    if discard_data || m.cap.buf.is_empty() || m.cap.size == 0 {
        let mut scratch = [0u8; 4096];
        let chunk = (m.rx_body_rem as usize).min(scratch.len());
        // SAFETY: `m.fd` is open and `scratch[..chunk]` is valid writable memory.
        let n = unsafe { libc::recv(m.fd, scratch.as_mut_ptr().cast(), chunk, libc::MSG_DONTWAIT) };
        if n < 0 {
            let err = last_errno();
            if err == libc::EINTR {
                return 1;
            }
            if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                return 0;
            }
            cap_lose_host(m);
            return -1;
        }
        if n == 0 {
            cap_lose_host(m);
            return -1;
        }
        m.rx_body_rem -= n as u32;
        if m.rx_body_rem == 0 {
            m.rx_state = RX_HDR;
        }
        return 1;
    }

    let n = {
        let slice = m.cap.next_write_slice(m.rx_body_rem as usize);
        // SAFETY: `m.fd` is open and `slice` points to valid writable ring buffer storage.
        unsafe {
            libc::recv(
                m.fd,
                slice.as_mut_ptr().cast(),
                slice.len(),
                libc::MSG_DONTWAIT,
            )
        }
    };
    if n < 0 {
        let err = last_errno();
        if err == libc::EINTR {
            return 1;
        }
        if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
            return 0;
        }
        cap_lose_host(m);
        return -1;
    }
    if n == 0 {
        cap_lose_host(m);
        return -1;
    }
    let frame = if m.frame != 0 { m.frame } else { 4 };
    m.cap.commit_write(n as usize, frame);
    m.rx_body_rem -= n as u32;
    if m.rx_body_rem == 0 {
        m.rx_state = RX_HDR;
    }
    1
}

fn hear_capture(m: &mut MnState, blocking: c_int) {
    if m.fd < 0 {
        if m.running {
            m.cap_err = true;
            m.running = false;
        }
        return;
    }
    if blocking > 0 {
        let mut p = libc::pollfd {
            fd: m.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `p` points to 1 valid `pollfd` entry.
        if unsafe { libc::poll(&raw mut p, 1, blocking) } <= 0 {
            return;
        }
    }
    while m.fd >= 0 && !m.cap_err {
        if cap_rx_step(m, false, None) <= 0 {
            break;
        }
    }
}

fn drop_stream(m: &mut MnState) {
    hear(m, 0);
    tell(m, MN_AUDIO_STOP);
    let end = now() + 1.0;
    while m.fd >= 0 && m.played < m.sent && now() < end {
        hear(m, 50);
    }
    m.played = m.sent;
    m.running = false;
}

unsafe extern "C" fn mn_hw_params(io: *mut SndPcmIoplug, _params: *mut SndPcmHwParams) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    // SAFETY: `m.io.format` is a valid ALSA PCM format enum.
    let width = unsafe { alsa_ffi::snd_pcm_format_physical_width(m.io.format) };
    m.frame = m.io.channels * (width as u32) / 8;
    if m.fd >= 0 {
        // SAFETY: `m.fd` is an open socket descriptor.
        unsafe { libc::close(m.fd) };
        m.fd = -1;
    }
    m.tried = false;
    m.sent = 0;
    m.played = 0;
    m.cap.captured = 0;
    m.base = 0;
    m.cap.w = 0;
    m.cap.r = 0;
    m.cap_err = false;
    m.rx_state = RX_HDR;
    m.rx_hdr_off = 0;
    m.rx_body_rem = 0;
    0
}

unsafe extern "C" fn mn_prepare(io: *mut SndPcmIoplug) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    if m.is_capture {
        let frame = if m.frame != 0 { m.frame } else { 4 };
        let need = calc_cap_ring_size(m.io.rate, frame);
        if !m.cap.ensure_size(need) {
            return -libc::ENOMEM;
        }
        if m.fd >= 0 && m.cap_err {
            // SAFETY: `m.fd` is open.
            unsafe { libc::close(m.fd) };
            m.fd = -1;
            m.tried = false;
        }
        if m.fd < 0 && !m.tried {
            m.tried = true;
            connect_cap_host(m);
        } else if m.fd >= 0 {
            if m.running {
                let stop_msg = MnAudioMsg {
                    r#type: MN_AUDIO_STOP,
                    bytes: 0,
                };
                cap_send_all(m, as_bytes(&stop_msg));
            }
            hear_capture(m, 0);
            if m.fd < 0 {
                connect_cap_host(m);
            } else {
                m.cap.discard_avail(frame);
                m.base = m.cap.captured;
                m.cap_err = false;
            }
            m.running = false;
        }
        set_timerfd(m.timer, 0, 0);
        return 0;
    }

    if m.fd < 0 && !m.tried {
        m.tried = true;
        connect_host(m);
    }
    drop_stream(m);
    m.base = m.played;
    #[allow(clippy::useless_conversion)]
    let ns = calc_period_ns(u64::from(m.io.period_size), m.io.rate);
    set_timerfd(m.timer, ns, ns);
    0
}

unsafe extern "C" fn mn_start(io: *mut SndPcmIoplug) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    if m.is_capture {
        if m.fd < 0 {
            m.running = false;
            m.cap_err = true;
            return -libc::EIO;
        }
        let msg = MnAudioMsg {
            r#type: MN_AUDIO_START,
            bytes: 0,
        };
        if cap_send_all(m, as_bytes(&msg)) < 0 {
            return -libc::EIO;
        }
        let deadline = now() + 0.300;
        let mut status = (false, MN_AUDIO_ERR_IO);
        while !status.0 {
            let r = cap_rx_step(m, true, Some(&mut status));
            if r < 0 || status.0 {
                break;
            }
            if r > 0 {
                continue;
            }
            let rem_ms = ((deadline - now()) * 1000.0 + 0.999) as c_int;
            if rem_ms <= 0 {
                break;
            }
            let mut p = libc::pollfd {
                fd: m.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `p` points to 1 valid `pollfd` entry.
            let pr = unsafe { libc::poll(&raw mut p, 1, rem_ms) };
            if pr < 0 {
                if last_errno() == libc::EINTR {
                    continue;
                }
                break;
            }
            if pr == 0 {
                break;
            }
        }
        if !status.0 {
            cap_lose_host(m);
            return -libc::EIO;
        }
        if status.1 != MN_AUDIO_OK {
            m.running = false;
            m.cap_err = true;
            return -libc::EIO;
        }
        m.cap.w = 0;
        m.cap.r = 0;
        m.base = m.cap.captured;
        m.running = true;
        m.cap_err = false;
        return 0;
    }

    tell(m, MN_AUDIO_START);
    m.running = true;
    restart_clock(m);
    0
}

unsafe extern "C" fn mn_stop(io: *mut SndPcmIoplug) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    if m.is_capture {
        let frame = if m.frame != 0 { m.frame } else { 4 };
        if m.fd >= 0 {
            let msg = MnAudioMsg {
                r#type: MN_AUDIO_STOP,
                bytes: 0,
            };
            cap_send_all(m, as_bytes(&msg));
            hear_capture(m, 0);
        }
        m.cap.discard_avail(frame);
        m.base = m.cap.captured;
        m.running = false;
        return 0;
    }
    drop_stream(m);
    0
}

unsafe extern "C" fn mn_pause(io: *mut SndPcmIoplug, enable: c_int) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    if m.is_capture {
        if enable == 0 {
            // SAFETY: `io` is valid.
            return unsafe { mn_start(io) };
        }
        hear_capture(m, 0);
        if m.fd >= 0 {
            let msg = MnAudioMsg {
                r#type: MN_AUDIO_PAUSE,
                bytes: 1,
            };
            cap_send_all(m, as_bytes(&msg));
        }
        m.running = false;
        return if m.cap_err { -libc::EIO } else { 0 };
    }
    hear(m, 0);
    tell(
        m,
        if enable != 0 {
            MN_AUDIO_PAUSE
        } else {
            MN_AUDIO_START
        },
    );
    m.running = enable == 0;
    restart_clock(m);
    0
}

unsafe extern "C" fn mn_pointer(io: *mut SndPcmIoplug) -> c_long {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    if m.is_capture {
        hear_capture(m, 0);
        if m.cap_err {
            return -libc::EIO as c_long;
        }
        return (m.cap.captured - m.base) as c_long;
    }
    hear(m, 0);
    (m.played - m.base) as c_long
}

unsafe extern "C" fn mn_transfer(
    io: *mut SndPcmIoplug,
    areas: *const SndPcmChannelArea,
    offset: c_ulong,
    size: c_ulong,
) -> c_long {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    // SAFETY: ALSA guarantees `areas` points to at least 1 valid `SndPcmChannelArea` for interleaved access.
    let area = unsafe { &*areas };
    let byte_off = (usize::try_from(area.first).unwrap_or(0)
        + usize::try_from(area.step).unwrap_or(0) * (offset as usize))
        / 8;

    if m.is_capture {
        hear_capture(m, 0);
        let frame = if m.frame != 0 { m.frame } else { 4 };
        let avail_frames = m.cap.avail_frames(frame);
        if m.cap_err && avail_frames == 0 {
            return -libc::EIO as c_long;
        }
        #[allow(clippy::useless_conversion)]
        let todo = u64::from(size).min(avail_frames);
        if todo == 0 {
            return 0;
        }
        let bytes = (todo * u64::from(frame)) as usize;
        // SAFETY: `area.addr.add(byte_off)` points to at least `bytes` writable bytes in ALSA's buffer.
        let dst =
            unsafe { core::slice::from_raw_parts_mut(area.addr.cast::<u8>().add(byte_off), bytes) };
        let done = m.cap.read_frames(todo, frame, dst);
        return done as c_long;
    }

    let bytes = (size as usize) * (m.frame as usize);
    // SAFETY: `area.addr.add(byte_off)` points to at least `bytes` readable bytes in ALSA's buffer.
    let buf = unsafe { core::slice::from_raw_parts(area.addr.cast::<u8>().add(byte_off), bytes) };
    let msg = MnAudioMsg {
        r#type: MN_AUDIO_DATA,
        bytes: bytes as u32,
    };
    if m.fd >= 0 && send_all(m, as_bytes(&msg)) == 0 {
        send_all(m, buf);
    }
    if m.fd < 0 && m.running {
        hear(m, 0);
        if m.played == m.sent {
            restart_clock(m);
        }
    }
    #[allow(clippy::useless_conversion)]
    {
        m.sent += u64::from(size);
    }
    size as c_long
}

unsafe extern "C" fn mn_poll_count(_io: *mut SndPcmIoplug) -> c_int {
    1
}

unsafe extern "C" fn mn_poll_descriptors(
    io: *mut SndPcmIoplug,
    pfd: *mut libc::pollfd,
    space: c_uint,
) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &*((*io).private_data.cast::<MnState>()) };
    if space == 0 {
        return 0;
    }
    // SAFETY: `space >= 1` guarantees `pfd` points to at least 1 writable `pollfd`.
    unsafe {
        *pfd = libc::pollfd {
            fd: if m.fd >= 0 { m.fd } else { m.timer },
            events: libc::POLLIN,
            revents: 0,
        };
    }
    1
}

unsafe extern "C" fn mn_poll_revents(
    io: *mut SndPcmIoplug,
    _pfd: *mut libc::pollfd,
    _nfds: c_uint,
    revents: *mut c_ushort,
) -> c_int {
    // SAFETY: ALSA ioplug passes valid `io` with `private_data` pointing to `MnState`.
    let m = unsafe { &mut *((*io).private_data.cast::<MnState>()) };
    if m.is_capture {
        hear_capture(m, 0);
        if m.cap_err {
            // SAFETY: `revents` is a valid non-null output pointer.
            unsafe { *revents = libc::POLLERR as c_ushort };
            return 0;
        }
        let frame = if m.frame != 0 { m.frame } else { 4 };
        let avail_frames = m.cap.avail_frames(frame);
        #[allow(clippy::useless_conversion)]
        let flag = if avail_frames >= u64::from(m.io.period_size) {
            libc::POLLIN as c_ushort
        } else {
            0
        };
        // SAFETY: `revents` is a valid non-null output pointer.
        unsafe { *revents = flag };
        return 0;
    }

    let mut ticks: u64 = 0;
    if m.timer >= 0 {
        // SAFETY: `m.timer` is an open timerfd and `ticks` is 8 bytes of writable storage.
        let _ = unsafe {
            libc::read(
                m.timer,
                (&raw mut ticks).cast(),
                core::mem::size_of::<u64>(),
            )
        };
    }
    hear(m, 0);
    // SAFETY: `m.io.pcm` is a valid ALSA PCM handle.
    let avail = unsafe { alsa_ffi::snd_pcm_avail_update(m.io.pcm) };
    let flag = if avail < 0 || (avail as c_ulong) >= m.io.period_size {
        libc::POLLOUT as c_ushort
    } else {
        0
    };
    // SAFETY: `revents` is a valid non-null output pointer.
    unsafe { *revents = flag };
    0
}

unsafe extern "C" fn mn_close(io: *mut SndPcmIoplug) -> c_int {
    // SAFETY: `io.private_data` was created with `Box::into_raw` in `_snd_pcm_mn_open`.
    let m = unsafe { Box::from_raw((*io).private_data.cast::<MnState>()) };
    if m.fd >= 0 {
        // SAFETY: `m.fd` is an open descriptor.
        unsafe { libc::close(m.fd) };
    }
    if m.timer >= 0 {
        // SAFETY: `m.timer` is an open descriptor.
        unsafe { libc::close(m.timer) };
    }
    drop(m);
    0
}

static CALLBACKS: SndPcmIoplugCallback = SndPcmIoplugCallback {
    start: Some(mn_start),
    stop: Some(mn_stop),
    pointer: Some(mn_pointer),
    transfer: Some(mn_transfer),
    close: Some(mn_close),
    hw_params: Some(mn_hw_params),
    hw_free: None,
    sw_params: None,
    prepare: Some(mn_prepare),
    drain: None,
    pause: Some(mn_pause),
    resume: None,
    poll_descriptors_count: Some(mn_poll_count),
    poll_descriptors: Some(mn_poll_descriptors),
    poll_revents: Some(mn_poll_revents),
    dump: None,
    delay: None,
    query_chmaps: None,
    get_chmap: None,
    set_chmap: None,
};

unsafe fn constrain(io: *mut SndPcmIoplug) -> c_int {
    // SAFETY: `io` has valid `private_data` pointing to `MnState`.
    let m = unsafe { &*((*io).private_data.cast::<MnState>()) };
    let access: [c_uint; 1] = [SND_PCM_ACCESS_RW_INTERLEAVED];
    let formats: [c_uint; 2] = [
        SND_PCM_FORMAT_S16_LE as c_uint,
        SND_PCM_FORMAT_FLOAT_LE as c_uint,
    ];
    let min_ch: c_uint = if m.is_capture { 1 } else { 2 };

    let checks = [
        // SAFETY: `io` and `access` are valid.
        unsafe {
            alsa_ffi::snd_pcm_ioplug_set_param_list(
                io,
                SND_PCM_IOPLUG_HW_ACCESS,
                1,
                access.as_ptr(),
            )
        },
        // SAFETY: `io` and `formats` are valid.
        unsafe {
            alsa_ffi::snd_pcm_ioplug_set_param_list(
                io,
                SND_PCM_IOPLUG_HW_FORMAT,
                2,
                formats.as_ptr(),
            )
        },
        // SAFETY: `io` is valid.
        unsafe {
            alsa_ffi::snd_pcm_ioplug_set_param_minmax(io, SND_PCM_IOPLUG_HW_CHANNELS, min_ch, 2)
        },
        // SAFETY: `io` is valid.
        unsafe {
            alsa_ffi::snd_pcm_ioplug_set_param_minmax(io, SND_PCM_IOPLUG_HW_RATE, 8000, 192000)
        },
        // SAFETY: `io` is valid.
        unsafe {
            alsa_ffi::snd_pcm_ioplug_set_param_minmax(
                io,
                SND_PCM_IOPLUG_HW_PERIOD_BYTES,
                64,
                64 * 1024,
            )
        },
        // SAFETY: `io` is valid.
        unsafe { alsa_ffi::snd_pcm_ioplug_set_param_minmax(io, SND_PCM_IOPLUG_HW_PERIODS, 2, 64) },
        // SAFETY: `io` is valid.
        unsafe {
            alsa_ffi::snd_pcm_ioplug_set_param_minmax(
                io,
                SND_PCM_IOPLUG_HW_BUFFER_BYTES,
                256,
                256 * 1024,
            )
        },
    ];
    for err in checks {
        if err < 0 {
            return err;
        }
    }
    0
}

#[cfg(target_os = "linux")]
fn create_timerfd() -> Result<c_int, c_int> {
    // SAFETY: standard Linux `timerfd_create` syscall.
    let fd = unsafe {
        libc::timerfd_create(
            libc::CLOCK_MONOTONIC,
            libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
        )
    };
    if fd < 0 {
        Err(-last_errno())
    } else {
        Ok(fd)
    }
}

#[cfg(not(target_os = "linux"))]
fn create_timerfd() -> Result<c_int, c_int> {
    Err(-libc::ENOSYS)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _snd_pcm_mn_open(
    pcmp: *mut *mut SndPcm,
    name: *const c_char,
    _root: *mut SndConfig,
    conf: *mut SndConfig,
    stream: c_int,
    mode: c_int,
) -> c_int {
    if !conf.is_null() {
        // SAFETY: `conf` is a valid ALSA config node.
        let mut i = unsafe { alsa_ffi::snd_config_iterator_first(conf) };
        // SAFETY: `conf` is a valid ALSA config node.
        let end = unsafe { alsa_ffi::snd_config_iterator_end(conf) };
        while i != end {
            // SAFETY: `i != end` guarantees `i` is a valid config iterator.
            let next = unsafe { alsa_ffi::snd_config_iterator_next(i) };
            let mut id_ptr: *const c_char = core::ptr::null();
            // SAFETY: `i` is a valid iterator and `id_ptr` is valid stack output.
            let got = unsafe {
                alsa_ffi::snd_config_get_id(alsa_ffi::snd_config_iterator_entry(i), &raw mut id_ptr)
            };
            if got >= 0 && !id_ptr.is_null() {
                // SAFETY: `id_ptr` is non-null NUL-terminated string from `snd_config_get_id`.
                let id_bytes = unsafe { CStr::from_ptr(id_ptr) }.to_bytes();
                if id_bytes != b"comment" && id_bytes != b"type" && id_bytes != b"hint" {
                    // SAFETY: reading `snd_lib_error` function pointer from libasound.
                    if let Some(err_fn) = unsafe { alsa_ffi::get_snd_lib_error() } {
                        // SAFETY: calling `snd_lib_error` matching ALSA `SNDERR` ABI.
                        unsafe {
                            err_fn(
                                c"alsa-mn.rs".as_ptr(),
                                line!() as c_int,
                                c"_snd_pcm_mn_open".as_ptr(),
                                0,
                                c"Unknown field %s".as_ptr(),
                                id_ptr,
                            );
                        }
                    } else {
                        eprintln!(
                            "ALSA lib mn: Unknown field {}",
                            String::from_utf8_lossy(id_bytes)
                        );
                    }
                    return -libc::EINVAL;
                }
            }
            i = next;
        }
    }

    if stream != SND_PCM_STREAM_PLAYBACK && stream != SND_PCM_STREAM_CAPTURE {
        return -libc::ENOENT;
    }

    let timer = match create_timerfd() {
        Ok(fd) => fd,
        Err(neg_err) => return neg_err,
    };

    let state = Box::new(MnState::new(stream == SND_PCM_STREAM_CAPTURE, timer));
    let state_ptr = Box::into_raw(state);
    // SAFETY: `state_ptr` was just created via `Box::into_raw` and is uniquely owned here.
    unsafe {
        (*state_ptr).io.private_data = state_ptr.cast();
    }

    // SAFETY: `&raw mut (*state_ptr).io` is initialized and valid for `snd_pcm_ioplug_create`.
    let err =
        unsafe { alsa_ffi::snd_pcm_ioplug_create(&raw mut (*state_ptr).io, name, stream, mode) };
    if err < 0 {
        // SAFETY: `snd_pcm_ioplug_create` failed so ALSA does not own `state_ptr`.
        let boxed = unsafe { Box::from_raw(state_ptr) };
        if boxed.timer >= 0 {
            // SAFETY: `boxed.timer` is open.
            unsafe { libc::close(boxed.timer) };
        }
        drop(boxed);
        return err;
    }

    // SAFETY: `snd_pcm_ioplug_create` succeeded; `io` is registered with ALSA.
    let err = unsafe { constrain(&raw mut (*state_ptr).io) };
    if err < 0 {
        // SAFETY: `snd_pcm_ioplug_delete` invokes `mn_close` which reclaims `state_ptr`.
        unsafe { alsa_ffi::snd_pcm_ioplug_delete(&raw mut (*state_ptr).io) };
        return err;
    }

    // SAFETY: `pcmp` is a valid non-null output pointer from ALSA plugin loader.
    unsafe { *pcmp = (*state_ptr).io.pcm };
    0
}

#[allow(non_upper_case_globals)]
#[used]
#[unsafe(no_mangle)]
pub static __snd_pcm_mn_open_dlsym_pcm_001: c_char = 0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_layouts_match_alsa_abi() {
        use core::mem::size_of;
        assert_eq!(size_of::<SockaddrVm>(), 16);
        assert_eq!(size_of::<MnAudioHello>(), 16);
        assert_eq!(size_of::<MnAudioHelloV2>(), 20);
        assert_eq!(size_of::<MnAudioMsg>(), 8);

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<SndPcmIoplug>(), 120);
            assert_eq!(size_of::<SndPcmIoplugCallback>(), 160);
            assert_eq!(size_of::<SndPcmChannelArea>(), 16);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(size_of::<SndPcmIoplug>(), 80);
            assert_eq!(size_of::<SndPcmIoplugCallback>(), 80);
            assert_eq!(size_of::<SndPcmChannelArea>(), 12);
        }
    }

    #[test]
    fn heard_coalescing_keeps_latest_8_byte_count() {
        let mut h = HeardBuf::new();
        let mut played = 0u64;

        // Partial 5-byte read does not advance played
        let v1 = 1024u64.to_le_bytes();
        h.push_and_coalesce(&v1[..5], &mut played);
        assert_eq!(played, 0);
        assert_eq!(h.len, 5);

        // Remaining 3 bytes complete v1
        h.push_and_coalesce(&v1[5..], &mut played);
        assert_eq!(played, 1024);
        assert_eq!(h.len, 0);

        // Multiple 8-byte values + trailing partial: takes the last whole value, retains remainder
        let mut batch = Vec::new();
        batch.extend_from_slice(&2048u64.to_le_bytes());
        batch.extend_from_slice(&4096u64.to_le_bytes());
        batch.extend_from_slice(&8192u64.to_le_bytes()[..3]);
        h.push_and_coalesce(&batch, &mut played);
        assert_eq!(played, 4096);
        assert_eq!(h.len, 3);

        // Non-monotonic smaller count does not regress played
        h.push_and_coalesce(&8192u64.to_le_bytes()[3..], &mut played);
        assert_eq!(played, 8192);
        assert_eq!(h.len, 0);

        h.push_and_coalesce(&512u64.to_le_bytes(), &mut played);
        assert_eq!(played, 8192);
        assert_eq!(h.len, 0);

        // Coalescing [16384, 512] in a single batch reads only the last value (512 < 8192)
        let mut coalesced = Vec::new();
        coalesced.extend_from_slice(&16384u64.to_le_bytes());
        coalesced.extend_from_slice(&512u64.to_le_bytes());
        h.push_and_coalesce(&coalesced, &mut played);
        assert_eq!(played, 8192);
        assert_eq!(h.len, 0);
    }

    #[test]
    fn cap_ring_size_power_of_two() {
        assert_eq!(calc_cap_ring_size(48000, 4), 256 * 1024);
        assert_eq!(calc_cap_ring_size(48000, 8), 512 * 1024);
        assert_eq!(calc_cap_ring_size(192000, 8), 2048 * 1024);
    }

    #[test]
    fn cap_ring_wrap_and_drop() {
        let mut ring = CapRing::new();
        assert!(ring.ensure_size(16));
        let frame = 4u32;

        // Write 12 bytes (3 frames), read 4 bytes (1 frame), leaving r=4, w=12
        let w1 = ring.next_write_slice(12);
        assert_eq!(w1.len(), 8); // capped at cap_size / 2 = 8
        w1.copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        ring.commit_write(8, frame);
        let w2 = ring.next_write_slice(4);
        w2.copy_from_slice(&[9, 10, 11, 12]);
        ring.commit_write(4, frame);
        assert_eq!(ring.captured, 3);
        assert_eq!(ring.avail_frames(frame), 3);

        let mut out = [0u8; 4];
        assert_eq!(ring.read_frames(1, frame, &mut out), 1);
        assert_eq!(out, [1, 2, 3, 4]);
        assert_eq!(ring.avail_frames(frame), 2);

        // Write 8 bytes across wrap boundary (at=12: first 4 bytes -> 12..16, next 4 bytes -> 0..4)
        let w3 = ring.next_write_slice(8);
        assert_eq!(w3.len(), 4);
        w3.copy_from_slice(&[13, 14, 15, 16]);
        ring.commit_write(4, frame);
        let w4 = ring.next_write_slice(4);
        assert_eq!(w4.len(), 4);
        w4.copy_from_slice(&[17, 18, 19, 20]);
        ring.commit_write(4, frame);
        assert_eq!(ring.captured, 5);
        assert_eq!(ring.avail_frames(frame), 4);

        // Overflow write of 6 bytes drops 2 frames (8 bytes) so r advances from 4 to 12
        let w5 = ring.next_write_slice(6);
        w5.copy_from_slice(&[21, 22, 23, 24, 25, 26]);
        ring.commit_write(6, frame);
        assert_eq!(ring.r, 12);
        assert_eq!(ring.w, 26);
        assert_eq!(ring.captured, 6);
        assert_eq!(ring.avail_frames(frame), 3);

        // Read wrapped 3 frames (12 bytes from offset 12..16 + 0..8)
        let mut wrapped = [0u8; 12];
        assert_eq!(ring.read_frames(3, frame, &mut wrapped), 3);
        assert_eq!(wrapped, [13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24]);
    }

    #[test]
    fn period_ns_does_not_overflow_32bit() {
        assert_eq!(calc_period_ns(4096, 48000), 85_333_333);
        assert_eq!(calc_period_ns(16384, 8000), 2_048_000_000);
        assert_eq!(calc_period_ns(1024, 0), 0);
    }
}
