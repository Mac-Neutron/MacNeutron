// Host audio UNIX socket server, framing, CoreAudio FFI bindings, and unit/integration tests
// (ported from vm/host/audio.c, vm/host/audio.h, and vm/host/audio-test.c).

pub mod capture;
pub mod fade;
pub mod playback;
pub mod tcc;

use std::ffi::{c_char, c_int, CStr};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;

use capture::InputMode;
use playback::{OutputMode, PlaybackStats};

pub use fade::{
    apply_fade, mn_audio_apply_fade, mn_audio_mute_in_background_enabled,
    mn_audio_set_focus_active, mn_audio_set_mute_in_background, mute_in_background_enabled,
    set_focus_active, set_mute_in_background,
};
pub use tcc::{
    describe_input_device, mic_auth_status, mn_audio_describe_input_device,
    mn_audio_mic_auth_status, MN_MIC_AUTHORIZED, MN_MIC_DENIED, MN_MIC_NOT_DETERMINED,
};

// ---- Protocol constants and wire framing (vm/guest/mn-audio.h) ----

pub const MN_AUDIO_PORT: u32 = 5102;
pub const MN_AUDIO_MAGIC: u32 = 0x3141_4e4d; // "MNA1"
pub const MN_AUDIO_MAGIC2: u32 = 0x3241_4e4d; // "MNA2"
pub const MN_AUDIO_MAGIC_CAP: u32 = 0x4341_4e4d; // "MNAC"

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

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MnAudioHello {
    pub magic: u32,
    pub rate: u32,
    pub channels: u32,
    pub format: u32,
}

impl MnAudioHello {
    fn from_le_bytes(b: [u8; 16]) -> Self {
        Self {
            magic: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            rate: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            channels: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            format: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        }
    }

    #[cfg(test)]
    fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.rate.to_le_bytes());
        out[8..12].copy_from_slice(&self.channels.to_le_bytes());
        out[12..16].copy_from_slice(&self.format.to_le_bytes());
        out
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MnAudioMsg {
    pub msg_type: u32,
    pub bytes: u32,
}

impl MnAudioMsg {
    pub(crate) fn from_le_bytes(b: [u8; 8]) -> Self {
        Self {
            msg_type: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            bytes: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        }
    }

    pub(crate) fn to_le_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&self.msg_type.to_le_bytes());
        out[4..8].copy_from_slice(&self.bytes.to_le_bytes());
        out
    }
}

// ---- CoreAudio / AudioToolbox shared FFI ----

pub(super) mod ca {
    use std::ffi::c_void;

    pub type OSStatus = i32;
    pub const NO_ERR: OSStatus = 0;

    pub type AudioComponent = *mut c_void;
    pub type AudioUnit = *mut c_void;
    pub type AudioConverterRef = *mut c_void;

    pub const K_AUDIO_OBJECT_UNKNOWN: u32 = 0;
    pub const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
    pub const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = 0x676c_6f62; // 'glob'
    pub const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
    pub const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: u32 = 0x6449_6e20; // 'dIn '
    pub const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: u32 = 0x736c_6179; // 'slay'
    pub const K_AUDIO_DEVICE_PROPERTY_SCOPE_INPUT: u32 = 0x696e_7074; // 'inpt'

    pub const K_AUDIO_UNIT_TYPE_OUTPUT: u32 = 0x6175_6f75; // 'auou'
    pub const K_AUDIO_UNIT_SUB_TYPE_DEFAULT_OUTPUT: u32 = 0x6465_6620; // 'def '
    pub const K_AUDIO_UNIT_SUB_TYPE_HAL_OUTPUT: u32 = 0x6168_616c; // 'ahal'
    pub const K_AUDIO_UNIT_MANUFACTURER_APPLE: u32 = 0x6170_706c; // 'appl'

    pub const K_AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6c70_636d; // 'lpcm'
    pub const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 0x0000_0001;
    pub const K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 0x0000_0004;
    pub const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 0x0000_0008;

    pub const K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT: u32 = 8;
    pub const K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE: u32 = 14;
    pub const K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK: u32 = 23;
    pub const K_AUDIO_UNIT_SCOPE_GLOBAL: u32 = 0;
    pub const K_AUDIO_UNIT_SCOPE_INPUT: u32 = 1;
    pub const K_AUDIO_UNIT_SCOPE_OUTPUT: u32 = 2;

    pub const K_AUDIO_OUTPUT_UNIT_PROPERTY_CURRENT_DEVICE: u32 = 2000;
    pub const K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO: u32 = 2003;
    pub const K_AUDIO_OUTPUT_UNIT_PROPERTY_SET_INPUT_CALLBACK: u32 = 2005;

    pub const K_AUDIO_CONVERTER_CHANNEL_MAP: u32 = 0x6368_6d70; // 'chmp'

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AudioObjectPropertyAddress {
        pub m_selector: u32,
        pub m_scope: u32,
        pub m_element: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AudioComponentDescription {
        pub component_type: u32,
        pub component_sub_type: u32,
        pub component_manufacturer: u32,
        pub component_flags: u32,
        pub component_flags_mask: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct AudioStreamBasicDescription {
        pub m_sample_rate: f64,
        pub m_format_id: u32,
        pub m_format_flags: u32,
        pub m_bytes_per_packet: u32,
        pub m_frames_per_packet: u32,
        pub m_bytes_per_frame: u32,
        pub m_channels_per_frame: u32,
        pub m_bits_per_channel: u32,
        pub m_reserved: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AudioBuffer {
        pub m_number_channels: u32,
        pub m_data_byte_size: u32,
        pub m_data: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AudioBufferList {
        pub m_number_buffers: u32,
        pub m_buffers: [AudioBuffer; 1],
    }

    #[repr(C)]
    pub struct AudioTimeStamp {
        _opaque: [u8; 64],
    }

    pub type AURenderCallback = unsafe extern "C" fn(
        in_ref_con: *mut c_void,
        io_action_flags: *mut u32,
        in_time_stamp: *const AudioTimeStamp,
        in_bus_number: u32,
        in_number_frames: u32,
        io_data: *mut AudioBufferList,
    ) -> OSStatus;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AURenderCallbackStruct {
        pub input_proc: Option<AURenderCallback>,
        pub input_proc_ref_con: *mut c_void,
    }

    pub type AudioConverterComplexInputDataProc = unsafe extern "C" fn(
        in_audio_converter: AudioConverterRef,
        io_number_data_packets: *mut u32,
        io_data: *mut AudioBufferList,
        out_data_packet_description: *mut *mut c_void,
        in_user_data: *mut c_void,
    ) -> OSStatus;

    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        pub fn AudioComponentFindNext(
            in_component: AudioComponent,
            in_desc: *const AudioComponentDescription,
        ) -> AudioComponent;
        pub fn AudioComponentInstanceNew(
            in_component: AudioComponent,
            out_instance: *mut AudioUnit,
        ) -> OSStatus;
        pub fn AudioComponentInstanceDispose(in_instance: AudioUnit) -> OSStatus;
        pub fn AudioUnitSetProperty(
            in_unit: AudioUnit,
            in_id: u32,
            in_scope: u32,
            in_element: u32,
            in_data: *const c_void,
            in_data_size: u32,
        ) -> OSStatus;
        pub fn AudioUnitGetProperty(
            in_unit: AudioUnit,
            in_id: u32,
            in_scope: u32,
            in_element: u32,
            out_data: *mut c_void,
            io_data_size: *mut u32,
        ) -> OSStatus;
        pub fn AudioUnitInitialize(in_unit: AudioUnit) -> OSStatus;
        pub fn AudioUnitUninitialize(in_unit: AudioUnit) -> OSStatus;
        pub fn AudioOutputUnitStart(in_ci: AudioUnit) -> OSStatus;
        pub fn AudioOutputUnitStop(in_ci: AudioUnit) -> OSStatus;
        pub fn AudioUnitRender(
            in_unit: AudioUnit,
            io_action_flags: *mut u32,
            in_time_stamp: *const AudioTimeStamp,
            in_output_bus_number: u32,
            in_number_frames: u32,
            io_data: *mut AudioBufferList,
        ) -> OSStatus;
        pub fn AudioConverterNew(
            in_source_format: *const AudioStreamBasicDescription,
            in_destination_format: *const AudioStreamBasicDescription,
            out_audio_converter: *mut AudioConverterRef,
        ) -> OSStatus;
        pub fn AudioConverterDispose(in_audio_converter: AudioConverterRef) -> OSStatus;
        pub fn AudioConverterSetProperty(
            in_audio_converter: AudioConverterRef,
            in_property_id: u32,
            in_property_data_size: u32,
            in_property_data: *const c_void,
        ) -> OSStatus;
        pub fn AudioConverterFillComplexBuffer(
            in_audio_converter: AudioConverterRef,
            in_input_data_proc: Option<AudioConverterComplexInputDataProc>,
            in_input_data_proc_user_data: *mut c_void,
            io_output_data_packet_size: *mut u32,
            out_output_data: *mut AudioBufferList,
            out_packet_description: *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        pub fn AudioObjectGetPropertyDataSize(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> OSStatus;
        pub fn AudioObjectGetPropertyData(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> OSStatus;
    }
}

// ---- Shared helpers and server state ----

static G_STREAMS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone)]
pub(crate) struct AudioConfig {
    pub output: OutputMode,
    pub input: Option<InputMode>,
    pub on_playback_close: Option<Arc<dyn Fn(PlaybackStats) + Send + Sync>>,
}

impl AudioConfig {
    fn from_env() -> Self {
        Self {
            output: OutputMode::from_env(),
            input: None,
            on_playback_close: None,
        }
    }
}

pub(crate) fn last_errno() -> i32 {
    // SAFETY: `__error()` is macOS's thread-local errno pointer.
    unsafe { *libc::__error() }
}

fn set_errno(err: i32) {
    // SAFETY: `__error()` is macOS's thread-local errno pointer.
    unsafe {
        *libc::__error() = err;
    }
}

pub(crate) fn read_all(fd: i32, mut buf: &mut [u8]) -> Result<(), ()> {
    while !buf.is_empty() {
        // SAFETY: `fd` is an open descriptor and `buf` is a writable slice.
        let got = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if got < 0 && last_errno() == libc::EINTR {
            continue;
        }
        if got <= 0 {
            return Err(());
        }
        buf = &mut buf[(got as usize)..];
    }
    Ok(())
}

fn serve_client(fd: i32, cfg: AudioConfig) {
    let mut hello_bytes = [0u8; std::mem::size_of::<MnAudioHello>()];
    if read_all(fd, &mut hello_bytes).is_err() {
        eprintln!("mn-audio: refused a stream");
        // SAFETY: `fd` is owned by this connection thread and closed on refusal.
        unsafe { libc::close(fd) };
        return;
    }
    let h = MnAudioHello::from_le_bytes(hello_bytes);

    if h.magic == MN_AUDIO_MAGIC_CAP {
        let mut buf_bytes = [0u8; 4];
        if read_all(fd, &mut buf_bytes).is_err()
            || h.rate < 8000
            || h.rate > 192_000
            || (h.channels != 1 && h.channels != 2)
            || h.format > MN_AUDIO_F32
        {
            eprintln!("mn-audio: refused a stream");
            // SAFETY: `fd` is owned by this connection thread and closed on refusal.
            unsafe { libc::close(fd) };
            return;
        }
        let buffer = u32::from_le_bytes(buf_bytes);
        let id = G_STREAMS.fetch_add(1, Ordering::SeqCst) + 1;
        capture::serve_capture(fd, &h, buffer, id, &cfg);
        return;
    }

    let mut buffer = 0u32;
    let valid_magic = h.magic == MN_AUDIO_MAGIC || h.magic == MN_AUDIO_MAGIC2;
    let buf_ok = if h.magic == MN_AUDIO_MAGIC2 {
        let mut buf_bytes = [0u8; 4];
        if read_all(fd, &mut buf_bytes).is_ok() {
            buffer = u32::from_le_bytes(buf_bytes);
            true
        } else {
            false
        }
    } else {
        true
    };

    if !valid_magic
        || !buf_ok
        || h.channels != 2
        || h.rate < 8000
        || h.rate > 384_000
        || h.format > MN_AUDIO_F32
    {
        eprintln!("mn-audio: refused a stream");
        // SAFETY: `fd` is owned by this connection thread and closed on refusal.
        unsafe { libc::close(fd) };
        return;
    }

    let id = G_STREAMS.fetch_add(1, Ordering::SeqCst) + 1;
    playback::serve_playback(fd, &h, buffer, id, &cfg);
}

fn accept_loop(listen_fd: i32, cfg: AudioConfig) {
    loop {
        // SAFETY: `listen_fd` is a valid listening UNIX socket.
        let fd = unsafe { libc::accept(listen_fd, ptr::null_mut(), ptr::null_mut()) };
        if fd < 0 {
            let e = last_errno();
            if e == libc::EINTR || e == libc::ECONNABORTED {
                continue;
            }
            // SAFETY: `listen_fd` is owned by `accept_loop` and closed on exit.
            unsafe { libc::close(listen_fd) };
            return;
        }
        let one: c_int = 1;
        // SAFETY: `fd` is a valid accepted socket; `SO_NOSIGPIPE` prevents SIGPIPE on EPIPE.
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&one as *const c_int).cast(),
                std::mem::size_of::<c_int>() as libc::socklen_t,
            );
        }
        let client_cfg = cfg.clone();
        if thread::Builder::new()
            .name("mn-audio-client".to_string())
            .spawn(move || serve_client(fd, client_cfg))
            .is_err()
        {
            // SAFETY: Thread spawn failed, close `fd` immediately.
            unsafe { libc::close(fd) };
        }
    }
}

pub(crate) fn listen_with_config(path: &CStr, cfg: AudioConfig) -> i32 {
    fade::ensure_mute_env();
    let path_bytes = path.to_bytes();
    // SAFETY: `sockaddr_un` is a POD C struct that is valid when zero-initialized.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if path_bytes.len() >= addr.sun_path.len() {
        set_errno(libc::ENAMETOOLONG);
        return -1;
    }
    for (dst, &src) in addr.sun_path.iter_mut().zip(path_bytes.iter()) {
        *dst = src as c_char;
    }

    // SAFETY: Creating an AF_UNIX stream socket.
    let listen_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if listen_fd < 0 {
        return -1;
    }
    // SAFETY: `path` is a valid NUL-terminated C string.
    unsafe { libc::unlink(path.as_ptr()) };

    let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    // SAFETY: `listen_fd` is a valid socket and `addr` is properly initialized for `AF_UNIX`.
    let bind_ok = unsafe {
        libc::bind(
            listen_fd,
            (&addr as *const libc::sockaddr_un).cast(),
            addr_len,
        ) == 0
            && libc::listen(listen_fd, 16) == 0
    };
    if !bind_ok {
        let e = last_errno();
        // SAFETY: `listen_fd` was opened above and failed bind/listen.
        unsafe { libc::close(listen_fd) };
        set_errno(e);
        return -1;
    }

    let output_mode = cfg.output;
    if thread::Builder::new()
        .name("mn-audio-accept".to_string())
        .spawn(move || accept_loop(listen_fd, cfg))
        .is_err()
    {
        let e = last_errno();
        // SAFETY: `listen_fd` was opened above and thread spawn failed.
        unsafe { libc::close(listen_fd) };
        set_errno(e);
        return -1;
    }

    if output_mode != OutputMode::None {
        playback::spawn_ask_coreaudio();
    }
    0
}

/// Serves the guest's audio streams on a UNIX socket at `path` (what the vsock device maps
/// [`MN_AUDIO_PORT`] to), each through its own CoreAudio output (playback) or TCC-isolated
/// CoreAudio input (capture). Returns `0`, or `-1` with `errno` set.
pub fn listen(path: &CStr) -> i32 {
    listen_with_config(path, AudioConfig::from_env())
}

/// C ABI wrapper for [`listen`].
///
/// # Safety
/// `path` must be a valid, NUL-terminated C string pointer.
#[no_mangle]
pub unsafe extern "C" fn mn_audio_listen(path: *const c_char) -> c_int {
    if path.is_null() {
        set_errno(libc::EINVAL);
        return -1;
    }
    // SAFETY: Caller guarantees `path` is a valid NUL-terminated C string.
    let cstr = unsafe { CStr::from_ptr(path) };
    listen(cstr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
    static FOCUS_LOCK: Mutex<()> = Mutex::new(());

    struct TempSockDir {
        dir: PathBuf,
        sock: PathBuf,
        sock_c: CString,
    }

    impl TempSockDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = PathBuf::from(format!("/tmp/mn-audio-{tag}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("audio.sock");
            let sock_c = CString::new(sock.to_str().unwrap()).unwrap();
            Self { dir, sock, sock_c }
        }
    }

    impl Drop for TempSockDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.sock);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    struct ClientFd(i32);

    impl Drop for ClientFd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe { libc::close(self.0) };
            }
        }
    }

    fn connect_unix(sock: &CStr) -> ClientFd {
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = sock.to_bytes();
        assert!(bytes.len() < addr.sun_path.len());
        for (dst, &src) in addr.sun_path.iter_mut().zip(bytes.iter()) {
            *dst = src as c_char;
        }
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        assert!(fd >= 0, "socket failed");
        let one: c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&one as *const c_int).cast(),
                std::mem::size_of::<c_int>() as libc::socklen_t,
            );
        }
        let rc = unsafe {
            libc::connect(
                fd,
                (&addr as *const libc::sockaddr_un).cast(),
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            )
        };
        assert_eq!(rc, 0, "connect failed: errno={}", last_errno());
        ClientFd(fd)
    }

    fn write_all_fd(fd: i32, mut buf: &[u8]) {
        while !buf.is_empty() {
            let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
            assert!(n > 0, "write_all_fd failed: {n}");
            buf = &buf[(n as usize)..];
        }
    }

    fn read_exact_fd(fd: i32, mut buf: &mut [u8]) -> bool {
        while !buf.is_empty() {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return false;
            }
            buf = &mut buf[(n as usize)..];
        }
        true
    }

    fn open_stream(sock: &CStr, channels: u32) -> ClientFd {
        let c = connect_unix(sock);
        let h = MnAudioHello {
            magic: MN_AUDIO_MAGIC,
            rate: 48_000,
            channels,
            format: MN_AUDIO_S16,
        };
        write_all_fd(c.0, &h.to_le_bytes());
        c
    }

    fn open_stream_mna2(
        sock: &CStr,
        rate: u32,
        channels: u32,
        format: u32,
        buffer: u32,
    ) -> ClientFd {
        let c = connect_unix(sock);
        let h = MnAudioHello {
            magic: MN_AUDIO_MAGIC2,
            rate,
            channels,
            format,
        };
        write_all_fd(c.0, &h.to_le_bytes());
        write_all_fd(c.0, &buffer.to_le_bytes());
        c
    }

    fn open_cap_stream(
        sock: &CStr,
        rate: u32,
        channels: u32,
        format: u32,
        buffer_frames: u32,
    ) -> ClientFd {
        let c = connect_unix(sock);
        let h = MnAudioHello {
            magic: MN_AUDIO_MAGIC_CAP,
            rate,
            channels,
            format,
        };
        write_all_fd(c.0, &h.to_le_bytes());
        write_all_fd(c.0, &buffer_frames.to_le_bytes());
        c
    }

    fn send_msg_frames(fd: i32, msg_type: u32, frames: u32) {
        let m = MnAudioMsg {
            msg_type,
            bytes: frames * 4,
        };
        write_all_fd(fd, &m.to_le_bytes());
        if frames > 0 {
            let silence = vec![0u8; (frames * 4) as usize];
            write_all_fd(fd, &silence);
        }
    }

    fn send_cap_cmd(fd: i32, msg_type: u32) {
        let m = MnAudioMsg { msg_type, bytes: 0 };
        write_all_fd(fd, &m.to_le_bytes());
    }

    fn wait_cap_status(fd: i32, timeout_ms: i32) -> MnAudioMsg {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        assert!(rc > 0, "cap status poll timeout");
        let mut buf = [0u8; 8];
        assert!(read_exact_fd(fd, &mut buf), "cap status read");
        MnAudioMsg::from_le_bytes(buf)
    }

    fn played(fd: i32, last: &mut u64, want: u64, deadline: Instant) -> i64 {
        let tv = libc::timeval {
            tv_sec: 0,
            tv_usec: 50_000,
        };
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&tv as *const libc::timeval).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
        while *last < want && Instant::now() < deadline {
            let mut v = [0u8; 8];
            let n = unsafe { libc::read(fd, v.as_mut_ptr().cast(), v.len()) };
            if n == 0 {
                return -1;
            }
            if n == 8 {
                *last = u64::from_le_bytes(v);
            }
        }
        *last as i64
    }

    fn bytes_as_i16_slice(b: &[u8]) -> &[i16] {
        // Safe helper only for aligned Vec<i16> backing buffers in tests.
        unsafe { std::slice::from_raw_parts(b.as_ptr().cast::<i16>(), b.len() / 2) }
    }

    fn i16_vec_as_bytes_mut(v: &mut [i16]) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast::<u8>(), v.len() * 2) }
    }

    fn f32_vec_as_bytes_mut(v: &mut [f32]) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast::<u8>(), v.len() * 4) }
    }

    #[test]
    fn fade_dsp() {
        const N: usize = 7200;
        let mut s16 = vec![10_000i16; N * 2];
        let mut f32_buf = vec![1.0f32; N * 2];

        // 1. S16 48 kHz 1.0 -> 0.0 ramp in exact 7200 frames
        let p = apply_fade(
            i16_vec_as_bytes_mut(&mut s16),
            N as u64,
            2,
            false,
            48_000,
            1.0,
            true,
        );
        assert_eq!(p, 0.0);
        for i in 1..N {
            assert!(s16[i * 2] <= s16[(i - 1) * 2], "s16 down not monotonic");
            assert_eq!(s16[i * 2], s16[i * 2 + 1], "s16 down channel mismatch");
        }
        let mid = s16[(N / 2 - 1) * 2];
        assert!((4990..=5010).contains(&mid), "s16 midpoint={mid}");
        assert_eq!(s16[(N - 1) * 2], 0);

        // Verify 7199 frames does NOT finish yet, and 1 more frame reaches exact 0.0
        s16.fill(10_000);
        let p = apply_fade(
            i16_vec_as_bytes_mut(&mut s16[..(N - 1) * 2]),
            (N - 1) as u64,
            2,
            false,
            48_000,
            1.0,
            true,
        );
        assert!(p > 0.0, "s16 finished too early");
        let p = apply_fade(
            i16_vec_as_bytes_mut(&mut s16[(N - 1) * 2..]),
            1,
            2,
            false,
            48_000,
            p,
            true,
        );
        assert_eq!(p, 0.0, "7200th frame did not finish");

        // 2. Steady-state muted S16 -> exact 0
        let mut s16_steady = vec![12_345i16; 1024 * 2];
        let p = apply_fade(
            i16_vec_as_bytes_mut(&mut s16_steady),
            1024,
            2,
            false,
            48_000,
            0.0,
            true,
        );
        assert_eq!(p, 0.0);
        assert!(s16_steady.iter().all(|&x| x == 0));

        // 3. S16 48 kHz 0.0 -> 1.0 ramp in exact 7200 frames
        s16.fill(10_000);
        let p = apply_fade(
            i16_vec_as_bytes_mut(&mut s16),
            N as u64,
            2,
            false,
            48_000,
            0.0,
            false,
        );
        assert_eq!(p, 1.0);
        for i in 1..N {
            assert!(s16[i * 2] >= s16[(i - 1) * 2], "s16 up not monotonic");
        }
        assert!(s16[0] <= 10 && s16[(N - 1) * 2] == 10_000);

        // 4. F32 48 kHz chunked ramp 1.0 -> 0.0
        f32_buf.fill(1.0);
        let mut p = 1.0f32;
        for off in (0..N).step_by(480) {
            p = apply_fade(
                f32_vec_as_bytes_mut(&mut f32_buf[off * 2..(off + 480) * 2]),
                480,
                2,
                true,
                48_000,
                p,
                true,
            );
        }
        assert_eq!(p, 0.0);
        for i in 1..N {
            assert!(
                f32_buf[i * 2] <= f32_buf[(i - 1) * 2] + 1e-6,
                "f32 down not monotonic"
            );
        }
        assert_eq!(f32_buf[(N - 1) * 2], 0.0);

        // Steady-state unmuted F32 keeps gain 1.0
        let mut f32_steady = vec![0.75f32; 512 * 2];
        let p = apply_fade(
            f32_vec_as_bytes_mut(&mut f32_steady),
            512,
            2,
            true,
            48_000,
            1.0,
            false,
        );
        assert_eq!(p, 1.0);
        assert_eq!(f32_steady[0], 0.75);
        assert_eq!(f32_steady[512 * 2 - 1], 0.75);

        // 5. Mid-fade reversal at 75 ms (3600 frames) with zero discontinuity
        f32_buf.fill(1.0);
        let p = apply_fade(
            f32_vec_as_bytes_mut(&mut f32_buf[..3600 * 2]),
            3600,
            2,
            true,
            48_000,
            1.0,
            true,
        );
        assert!((p - 0.5).abs() <= 1e-4, "mid-reversal phase={p}");
        let last_down = f32_buf[(3600 - 1) * 2];
        assert!((last_down - 0.5).abs() <= 1e-3, "last_down={last_down}");
        let p = apply_fade(
            f32_vec_as_bytes_mut(&mut f32_buf[3600 * 2..]),
            3600,
            2,
            true,
            48_000,
            p,
            false,
        );
        let first_up = f32_buf[3600 * 2];
        assert!(
            first_up >= last_down && (first_up - last_down).abs() <= 0.002,
            "mid-reversal discontinuity: {last_down} -> {first_up}"
        );
        assert_eq!(p, 1.0);

        // Boundary cases and C ABI wrapper
        assert_eq!(apply_fade(&mut [], 10, 2, false, 48_000, -0.5, true), 0.0);
        assert_eq!(apply_fade(&mut [], 0, 2, false, 48_000, 1.5, true), 1.0);
        let p_c = unsafe { mn_audio_apply_fade(ptr::null_mut(), 10, 2, 0, 0, 0.5, 1) };
        assert_eq!(p_c, 0.5);
    }

    #[test]
    fn mute_in_background_env_and_toggle() {
        assert!(!fade::parse_mute_background_env(Some("0")));
        assert!(fade::parse_mute_background_env(Some("1")));
        assert!(fade::parse_mute_background_env(None));

        // If running as the child process for MN_AUDIO_MUTE_BACKGROUND=0 verification:
        if std::env::var("MN_AUDIO_MUTE_BG_CHILD").as_deref() == Ok("1") {
            assert!(!mute_in_background_enabled());
            let mut s16 = vec![10_000i16; 512 * 2];
            let p = apply_fade(
                i16_vec_as_bytes_mut(&mut s16),
                512,
                2,
                false,
                48_000,
                1.0,
                mute_in_background_enabled(),
            );
            assert_eq!(p, 1.0);
            assert_eq!(s16[0], 10_000);
            assert_eq!(s16[512 * 2 - 1], 10_000);

            let tmp = TempSockDir::new("mute-bg");
            assert_eq!(listen(&tmp.sock_c), 0);
            set_focus_active(false);
            assert!(!mute_in_background_enabled());

            let fd = open_stream(&tmp.sock_c, 2);
            let mut last = 0u64;
            send_msg_frames(fd.0, MN_AUDIO_DATA, 9600);
            send_msg_frames(fd.0, MN_AUDIO_START, 0);
            let got = played(
                fd.0,
                &mut last,
                9600,
                Instant::now() + Duration::from_secs(2),
            );
            assert_eq!(got, 9600);

            set_mute_in_background(true);
            assert!(mute_in_background_enabled());
            set_mute_in_background(false);
            assert!(!mute_in_background_enabled());
            return;
        }

        // Spawn a fresh test process with MN_AUDIO_MUTE_BACKGROUND=0 before Once initializes.
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(exe)
            .env("MN_AUDIO_MUTE_BACKGROUND", "0")
            .env("MN_AUDIO_OUTPUT", "none")
            .env("MN_AUDIO_MUTE_BG_CHILD", "1")
            .arg("--exact")
            .arg("audio::tests::mute_in_background_env_and_toggle")
            .arg("--nocapture")
            .status()
            .unwrap();
        assert!(status.success(), "MN_AUDIO_MUTE_BACKGROUND=0 child failed");

        let _g = FOCUS_LOCK.lock().unwrap();
        set_mute_in_background(true);
        assert!(mute_in_background_enabled());
        set_mute_in_background(false);
        assert!(!mute_in_background_enabled());
        set_mute_in_background(true);
        assert!(mute_in_background_enabled());
    }

    fn run_playback_suite(
        sock: &CStr,
        check_small_buf_rate: bool,
        stats_out: Option<&Mutex<Vec<PlaybackStats>>>,
    ) {
        // 1. Paced: half a second sent at once, played in real time
        let fd = open_stream(sock, 2);
        let mut last = 0u64;
        send_msg_frames(fd.0, MN_AUDIO_DATA, 24_000);
        let t0 = Instant::now();
        send_msg_frames(fd.0, MN_AUDIO_START, 0);
        let got = played(fd.0, &mut last, 24_000, t0 + Duration::from_secs(3));
        let took = t0.elapsed().as_secs_f64();
        assert_eq!(got, 24_000, "paced: not all played ({got})");
        assert!(
            (0.45..=1.2).contains(&took),
            "paced: not in real time ({took:.3}s)"
        );

        // 2. STOP: 1 s queued, 0.1 s played, then STOP -> rest dropped and counted at once
        send_msg_frames(fd.0, MN_AUDIO_DATA, 48_000);
        send_msg_frames(fd.0, MN_AUDIO_START, 0);
        thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        send_msg_frames(fd.0, MN_AUDIO_STOP, 0);
        let got = played(fd.0, &mut last, 72_000, t0 + Duration::from_secs(1));
        let took = t0.elapsed().as_secs_f64();
        assert_eq!(got, 72_000, "stop: got={got}");
        assert!(took <= 0.3, "stop took too long ({took:.3}s)");

        // 3. PAUSE keeps what's queued until START
        send_msg_frames(fd.0, MN_AUDIO_DATA, 4800);
        send_msg_frames(fd.0, MN_AUDIO_PAUSE, 0);
        let got = played(
            fd.0,
            &mut last,
            72_001,
            Instant::now() + Duration::from_millis(300),
        );
        assert_eq!(got, 72_000, "pause leaked frames ({got})");
        send_msg_frames(fd.0, MN_AUDIO_START, 0);
        let got = played(
            fd.0,
            &mut last,
            76_800,
            Instant::now() + Duration::from_secs(1),
        );
        assert_eq!(got, 76_800, "resume failed ({got})");
        drop(fd);
        if let Some(stats_list) = stats_out {
            let dl = Instant::now() + Duration::from_secs(1);
            loop {
                if !stats_list.lock().unwrap().is_empty() {
                    break;
                }
                assert!(Instant::now() < dl, "stream1: stats callback timed out");
                thread::sleep(Duration::from_millis(10));
            }
        }

        // 4. Calm / full ring backpressure: 2.5 s of 10 ms chunks
        if let Some(stats_list) = stats_out {
            let before = stats_list.lock().unwrap().len();
            let fd = open_stream(sock, 2);
            let mut last = 0u64;
            send_msg_frames(fd.0, MN_AUDIO_START, 0);
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_millis(2500) {
                send_msg_frames(fd.0, MN_AUDIO_DATA, 480);
                let mut v = [0u8; 8];
                while unsafe {
                    libc::recv(fd.0, v.as_mut_ptr().cast(), v.len(), libc::MSG_DONTWAIT)
                } == 8
                {
                    last = u64::from_le_bytes(v);
                }
            }
            let moved = last;
            drop(fd);
            let dl = Instant::now() + Duration::from_secs(1);
            let st = loop {
                let list = stats_list.lock().unwrap();
                if list.len() > before {
                    break list[list.len() - 1];
                }
                drop(list);
                assert!(Instant::now() < dl, "calm: stats callback timed out");
                thread::sleep(Duration::from_millis(20));
            };
            let turns_rate = st.turns as f64 / st.secs;
            let msg_rate = st.messages as f64 / st.secs;
            assert!(
                turns_rate - msg_rate <= 150.0,
                "calm: wakes too often ({turns_rate:.0} turns/s vs {msg_rate:.0} msg/s)"
            );
            assert!(moved >= 48_000, "calm: position stopped moving ({moved})");
            assert!(
                st.played_frames >= 48_000,
                "calm: played_frames={}",
                st.played_frames
            );
            assert_eq!(st.dropped_frames, 0, "calm: unexpected dropped_frames");
            assert!(st.reports > 0, "calm: zero reports sent");
        }

        // 5. Small MNA2 buffer (960 frames = 20 ms)
        let fd = open_stream_mna2(sock, 48_000, 2, MN_AUDIO_S16, 960);
        let mut last = 0u64;
        send_msg_frames(fd.0, MN_AUDIO_DATA, 48_000);
        send_msg_frames(fd.0, MN_AUDIO_START, 0);
        let got = played(
            fd.0,
            &mut last,
            4800,
            Instant::now() + Duration::from_secs(1),
        );
        assert!(got >= 4800, "small buffer: never played ({got})");
        let mut reports = 0usize;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(500) {
            let want = last + 1;
            let p = played(
                fd.0,
                &mut last,
                want,
                Instant::now() + Duration::from_millis(100),
            );
            assert!(p >= 0, "small buffer: stream ended");
            reports += 1;
        }
        drop(fd);
        if check_small_buf_rate {
            assert!(
                reports * 2 >= 150,
                "small buffer: too few reports ({})",
                reports * 2
            );
        }

        // 6. Six channels refused cleanly
        let fd = open_stream(sock, 6);
        let mut last = 0u64;
        assert_eq!(
            played(fd.0, &mut last, 1, Instant::now() + Duration::from_secs(1)),
            -1,
            "six channels not refused"
        );
        drop(fd);

        // 7. Focus mute live clock keeps advancing
        {
            let _g = FOCUS_LOCK.lock().unwrap();
            set_mute_in_background(true);
            set_focus_active(false);
            let fd = open_stream(sock, 2);
            let mut last = 0u64;
            send_msg_frames(fd.0, MN_AUDIO_DATA, 24_000);
            let t0 = Instant::now();
            send_msg_frames(fd.0, MN_AUDIO_START, 0);
            let got = played(fd.0, &mut last, 24_000, t0 + Duration::from_secs(3));
            let took = t0.elapsed().as_secs_f64();
            set_focus_active(true);
            assert_eq!(got, 24_000, "focus mute live got={got}");
            assert!(
                (0.45..=1.2).contains(&took),
                "focus mute live took={took:.3}s"
            );
        }
    }

    #[test]
    fn playback_none_roundtrip() {
        let tmp = TempSockDir::new("none");
        let stats_list = Arc::new(Mutex::new(Vec::<PlaybackStats>::new()));
        let stats_cb = Arc::clone(&stats_list);
        let cfg = AudioConfig {
            output: OutputMode::None,
            input: Some(InputMode::Sine),
            on_playback_close: Some(Arc::new(move |st| {
                stats_cb.lock().unwrap().push(st);
            })),
        };
        assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);
        run_playback_suite(&tmp.sock_c, true, Some(&stats_list));
    }

    #[test]
    fn playback_slow_nonblocking() {
        let tmp = TempSockDir::new("slow");
        let cfg = AudioConfig {
            output: OutputMode::Slow,
            input: Some(InputMode::None),
            on_playback_close: None,
        };
        assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);

        let fd = open_stream(&tmp.sock_c, 2);
        let t0 = Instant::now();
        for _ in 0..16 {
            send_msg_frames(fd.0, MN_AUDIO_DATA, 4096); // 256 KiB
        }
        let took = t0.elapsed().as_secs_f64();
        assert!(took <= 1.0, "slow output stopped reading: {took:.3}s");
        let mut last = 0u64;
        send_msg_frames(fd.0, MN_AUDIO_START, 0);
        let got = played(
            fd.0,
            &mut last,
            65_536,
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(got, 65_536, "slow output never played: {got}");
    }

    #[test]
    fn capture_protocol_roundtrip() {
        assert_eq!(describe_input_device(0), "unknown");
        let mut cbuf = [0 as c_char; 128];
        unsafe { mn_audio_describe_input_device(0, cbuf.as_mut_ptr(), cbuf.len()) };
        let cdesc = unsafe { CStr::from_ptr(cbuf.as_ptr()) }.to_str().unwrap();
        assert_eq!(cdesc, "unknown");

        // 0. Invalid capture hello (6 channels) refused cleanly
        {
            let tmp = TempSockDir::new("cap-invalid");
            let cfg = AudioConfig {
                output: OutputMode::None,
                input: Some(InputMode::None),
                on_playback_close: None,
            };
            assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);
            let fd = open_cap_stream(&tmp.sock_c, 48_000, 6, MN_AUDIO_S16, 1920);
            let mut pfd = libc::pollfd {
                fd: fd.0,
                events: libc::POLLIN | libc::POLLHUP,
                revents: 0,
            };
            assert!(unsafe { libc::poll(&mut pfd, 1, 1000) } > 0);
            let mut b = [0u8; 1];
            assert_eq!(unsafe { libc::read(fd.0, b.as_mut_ptr().cast(), 1) }, 0);
        }

        // 1. InputMode::None -> MN_AUDIO_ERR_NODEV < 50 ms
        {
            let tmp = TempSockDir::new("cap-none");
            let cfg = AudioConfig {
                output: OutputMode::None,
                input: Some(InputMode::None),
                on_playback_close: None,
            };
            assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);
            let fd = open_cap_stream(&tmp.sock_c, 48_000, 2, MN_AUDIO_S16, 1920);
            let t0 = Instant::now();
            send_cap_cmd(fd.0, MN_AUDIO_START);
            let st = wait_cap_status(fd.0, 500);
            let took = t0.elapsed().as_secs_f64();
            assert_eq!(st.msg_type, MN_AUDIO_STATUS);
            assert_eq!(st.bytes, MN_AUDIO_ERR_NODEV);
            assert!(took <= 0.05, "cap none took {took:.4}s");
        }

        // 2. InputMode::Denied -> MN_AUDIO_ERR_DENIED < 50 ms
        {
            let tmp = TempSockDir::new("cap-denied");
            let cfg = AudioConfig {
                output: OutputMode::None,
                input: Some(InputMode::Denied),
                on_playback_close: None,
            };
            assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);
            let fd = open_cap_stream(&tmp.sock_c, 48_000, 2, MN_AUDIO_S16, 1920);
            let t0 = Instant::now();
            send_cap_cmd(fd.0, MN_AUDIO_START);
            let st = wait_cap_status(fd.0, 500);
            let took = t0.elapsed().as_secs_f64();
            assert_eq!(st.msg_type, MN_AUDIO_STATUS);
            assert_eq!(st.bytes, MN_AUDIO_ERR_DENIED);
            assert!(took <= 0.05, "cap denied took {took:.4}s");
        }

        // 3. InputMode::Hang -> MN_AUDIO_ERR_TIMEOUT in 180..350 ms + concurrent playback unaffected
        {
            let tmp = TempSockDir::new("cap-hang");
            let cfg = AudioConfig {
                output: OutputMode::None,
                input: Some(InputMode::Hang),
                on_playback_close: None,
            };
            assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);

            let pfd = open_stream(&tmp.sock_c, 2);
            let mut plast = 0u64;
            send_msg_frames(pfd.0, MN_AUDIO_DATA, 48_000);
            let pt0 = Instant::now();
            send_msg_frames(pfd.0, MN_AUDIO_START, 0);

            let cfd = open_cap_stream(&tmp.sock_c, 48_000, 2, MN_AUDIO_S16, 1920);
            let t0 = Instant::now();
            send_cap_cmd(cfd.0, MN_AUDIO_START);
            let st = wait_cap_status(cfd.0, 1000);
            let took = t0.elapsed().as_secs_f64();
            drop(cfd);
            assert_eq!(st.msg_type, MN_AUDIO_STATUS);
            assert_eq!(st.bytes, MN_AUDIO_ERR_TIMEOUT);
            assert!((0.18..=0.35).contains(&took), "cap hang took {took:.3}s");

            let pgot = played(pfd.0, &mut plast, 48_000, pt0 + Duration::from_millis(2500));
            let ptook = pt0.elapsed().as_secs_f64();
            assert_eq!(pgot, 48_000);
            assert!(
                (0.85..=1.6).contains(&ptook),
                "concurrent playback took {ptook:.3}s"
            );
        }

        // 4-6. InputMode::Sine tests
        let tmp = TempSockDir::new("cap-sine");
        let cfg = AudioConfig {
            output: OutputMode::None,
            input: Some(InputMode::Sine),
            on_playback_close: None,
        };
        assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);

        // 4. 1-ch 16 kHz S16 with START / PAUSE / START / STOP
        {
            let fd = open_cap_stream(&tmp.sock_c, 16_000, 1, MN_AUDIO_S16, 1600);
            send_cap_cmd(fd.0, MN_AUDIO_START);
            let st = wait_cap_status(fd.0, 500);
            assert_eq!((st.msg_type, st.bytes), (MN_AUDIO_STATUS, MN_AUDIO_OK));

            let mut total_bytes = 0usize;
            let mut nonzero = false;
            let t0 = Instant::now();
            while total_bytes < 4000 * 2 && t0.elapsed() < Duration::from_millis(1500) {
                let mut pfd = libc::pollfd {
                    fd: fd.0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
                    continue;
                }
                let mut hdr = [0u8; 8];
                assert!(read_exact_fd(fd.0, &mut hdr));
                let m = MnAudioMsg::from_le_bytes(hdr);
                assert_eq!(m.msg_type, MN_AUDIO_DATA);
                assert!(m.bytes > 0 && m.bytes <= 65_536);
                let mut buf = vec![0u8; m.bytes as usize];
                assert!(read_exact_fd(fd.0, &mut buf));
                if bytes_as_i16_slice(&buf).iter().any(|&s| s != 0) {
                    nonzero = true;
                }
                total_bytes += buf.len();
            }
            assert!(total_bytes >= 4000 * 2 && nonzero, "cap sine mono frames");

            // PAUSE stops streaming, then START resumes
            send_cap_cmd(fd.0, MN_AUDIO_PAUSE);
            thread::sleep(Duration::from_millis(40));
            loop {
                let mut pfd = libc::pollfd {
                    fd: fd.0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 30) } <= 0 {
                    break;
                }
                let mut hdr = [0u8; 8];
                assert!(read_exact_fd(fd.0, &mut hdr));
                let m = MnAudioMsg::from_le_bytes(hdr);
                assert_eq!(m.msg_type, MN_AUDIO_DATA);
                assert!(m.bytes <= 65_536);
                let mut discard = vec![0u8; m.bytes as usize];
                if !discard.is_empty() {
                    assert!(read_exact_fd(fd.0, &mut discard));
                }
            }
            let mut pfd = libc::pollfd {
                fd: fd.0,
                events: libc::POLLIN,
                revents: 0,
            };
            assert!(
                unsafe { libc::poll(&mut pfd, 1, 80) } <= 0,
                "streamed while paused"
            );

            send_cap_cmd(fd.0, MN_AUDIO_START);
            let st = wait_cap_status(fd.0, 500);
            assert_eq!((st.msg_type, st.bytes), (MN_AUDIO_STATUS, MN_AUDIO_OK));
            let mut resumed_bytes = 0usize;
            let t0 = Instant::now();
            while resumed_bytes < 1600 * 2 && t0.elapsed() < Duration::from_secs(1) {
                let mut pfd = libc::pollfd {
                    fd: fd.0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
                    continue;
                }
                let mut hdr = [0u8; 8];
                assert!(read_exact_fd(fd.0, &mut hdr));
                let m = MnAudioMsg::from_le_bytes(hdr);
                assert_eq!(m.msg_type, MN_AUDIO_DATA);
                assert!(m.bytes <= 65_536);
                let mut buf = vec![0u8; m.bytes as usize];
                if !buf.is_empty() {
                    assert!(read_exact_fd(fd.0, &mut buf));
                }
                resumed_bytes += buf.len();
            }
            assert!(resumed_bytes >= 1600 * 2, "cap sine mono resume frames");
            send_cap_cmd(fd.0, MN_AUDIO_STOP);
        }

        // 5. 2-ch 48 kHz F32
        {
            let fd = open_cap_stream(&tmp.sock_c, 48_000, 2, MN_AUDIO_F32, 1920);
            send_cap_cmd(fd.0, MN_AUDIO_START);
            let st = wait_cap_status(fd.0, 500);
            assert_eq!((st.msg_type, st.bytes), (MN_AUDIO_STATUS, MN_AUDIO_OK));
            let mut total_bytes = 0usize;
            let mut nonzero = false;
            let t0 = Instant::now();
            while total_bytes < 4800 * 8 && t0.elapsed() < Duration::from_millis(1500) {
                let mut pfd = libc::pollfd {
                    fd: fd.0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
                    continue;
                }
                let mut hdr = [0u8; 8];
                assert!(read_exact_fd(fd.0, &mut hdr));
                let m = MnAudioMsg::from_le_bytes(hdr);
                assert_eq!(m.msg_type, MN_AUDIO_DATA);
                assert!(m.bytes > 0 && m.bytes <= 65_536);
                let mut buf = vec![0u8; m.bytes as usize];
                assert!(read_exact_fd(fd.0, &mut buf));
                for chunk in buf.as_chunks::<8>().0 {
                    let l = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let r = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                    assert!(l.is_finite() && l.abs() <= 1.0 && l == r);
                    if l != 0.0 {
                        nonzero = true;
                    }
                }
                total_bytes += buf.len();
            }
            assert!(total_bytes >= 4800 * 8 && nonzero);
            send_cap_cmd(fd.0, MN_AUDIO_STOP);
        }

        // 6. Huge buffer_frames clamped + stalled guest STOP/START nonblocking TX
        {
            let fd = open_cap_stream(&tmp.sock_c, 48_000, 2, MN_AUDIO_F32, u32::MAX);
            let rcvbuf: c_int = 4096;
            unsafe {
                libc::setsockopt(
                    fd.0,
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUF,
                    (&rcvbuf as *const c_int).cast(),
                    std::mem::size_of::<c_int>() as libc::socklen_t,
                );
            }
            send_cap_cmd(fd.0, MN_AUDIO_START);
            let st = wait_cap_status(fd.0, 500);
            assert_eq!((st.msg_type, st.bytes), (MN_AUDIO_STATUS, MN_AUDIO_OK));
            thread::sleep(Duration::from_millis(120));
            send_cap_cmd(fd.0, MN_AUDIO_STOP);
            send_cap_cmd(fd.0, MN_AUDIO_START);

            let mut got_ok = false;
            let dl = Instant::now() + Duration::from_secs(1);
            while !got_ok && Instant::now() < dl {
                let mut pfd = libc::pollfd {
                    fd: fd.0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
                    continue;
                }
                let mut hdr = [0u8; 8];
                assert!(read_exact_fd(fd.0, &mut hdr));
                let m = MnAudioMsg::from_le_bytes(hdr);
                if m.msg_type == MN_AUDIO_STATUS {
                    assert_eq!(m.bytes, MN_AUDIO_OK);
                    got_ok = true;
                } else if m.msg_type == MN_AUDIO_DATA {
                    assert!(m.bytes <= 65_536);
                    let mut discard = vec![0u8; m.bytes as usize];
                    if !discard.is_empty() {
                        assert!(read_exact_fd(fd.0, &mut discard));
                    }
                } else {
                    panic!("unexpected capture message type {}", m.msg_type);
                }
            }
            assert!(got_ok, "capture backpressure restart timed out");
            send_cap_cmd(fd.0, MN_AUDIO_STOP);
        }
    }

    #[test]
    fn live_coreaudio_output_roundtrip() {
        let tmp = TempSockDir::new("live");
        let stats_list = Arc::new(Mutex::new(Vec::<PlaybackStats>::new()));
        let stats_cb = Arc::clone(&stats_list);
        let cfg = AudioConfig {
            output: OutputMode::Live,
            input: None,
            on_playback_close: Some(Arc::new(move |st| {
                stats_cb.lock().unwrap().push(st);
            })),
        };
        assert_eq!(listen_with_config(&tmp.sock_c, cfg), 0);
        thread::sleep(Duration::from_millis(200));

        // Verify ENAMETOOLONG guard on listen()
        let too_long = CString::new("a".repeat(200)).unwrap();
        assert_eq!(listen(&too_long), -1);

        run_playback_suite(&tmp.sock_c, false, Some(&stats_list));

        // Smoke check TCC status query (nonblocking)
        let auth = mic_auth_status();
        assert!(
            matches!(
                auth,
                MN_MIC_AUTHORIZED | MN_MIC_NOT_DETERMINED | MN_MIC_DENIED
            ),
            "unexpected auth status {auth}"
        );

        if !playback::coreaudio_answered() {
            println!("mn-audio: live_coreaudio_output_roundtrip: no output device answered");
        } else {
            println!("audio-test: ok");
        }
    }
}
