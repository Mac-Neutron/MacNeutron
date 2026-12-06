use core::ffi::{c_char, c_int, CStr};

pub const MN_PAD_DEFAULT_PORT: &CStr = c"/dev/virtio-ports/mn.pad";
pub const MN_PAD_LINE_MAX: usize = 16384;
pub const MN_PAD_TX_CAP: usize = 65536;
pub const MN_PAD_FF_SLOTS: usize = 16;
pub const MN_PAD_MAX_KEYS: usize = 256;
pub const MN_PAD_MAX_AXES: usize = 64;
pub const MN_PAD_MAX_EV: usize = 64;
pub const MN_PAD_UHID_DATA: usize = 4096;
pub const MN_PAD_POLL_TX_MS: i32 = 200;

pub const EV_SYN: u16 = 0x00;
pub const SYN_REPORT: u16 = 0;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_FF: u16 = 0x15;
pub const EV_UINPUT: u16 = 0x0101;
pub const FF_RUMBLE: u16 = 0x50;
pub const UI_FF_UPLOAD: u16 = 1;
pub const UI_FF_ERASE: u16 = 2;
pub const KEY_MAX: u16 = 0x2ff;
pub const ABS_MAX: u16 = 0x3f;
pub const UINPUT_MAX_NAME_SIZE: usize = 80;

pub const MN_UHID_CREATE: u32 = 0;
pub const MN_UHID_DESTROY: u32 = 1;
pub const MN_UHID_START: u32 = 2;
pub const MN_UHID_STOP: u32 = 3;
pub const MN_UHID_OPEN: u32 = 4;
pub const MN_UHID_CLOSE: u32 = 5;
pub const MN_UHID_OUTPUT: u32 = 6;
pub const MN_UHID_OUTPUT_EV: u32 = 7;
pub const MN_UHID_INPUT: u32 = 8;
pub const MN_UHID_GET_REPORT: u32 = 9;
pub const MN_UHID_GET_REPORT_REPLY: u32 = 10;
pub const MN_UHID_CREATE2: u32 = 11;
pub const MN_UHID_INPUT2: u32 = 12;
pub const MN_UHID_SET_REPORT: u32 = 13;
pub const MN_UHID_SET_REPORT_REPLY: u32 = 14;

pub const MN_UHID_FEATURE_REPORT: u8 = 0;
pub const MN_UHID_OUTPUT_REPORT: u8 = 1;
pub const MN_UHID_INPUT_REPORT: u8 = 2;

pub const UI_DEV_CREATE: u32 = 0x5501;
pub const UI_DEV_DESTROY: u32 = 0x5502;
pub const UI_SET_EVBIT: u32 = 0x4004_5564;
pub const UI_SET_KEYBIT: u32 = 0x4004_5565;
pub const UI_SET_ABSBIT: u32 = 0x4004_5567;
pub const UI_SET_FFBIT: u32 = 0x4004_556b;
pub const UI_SET_PHYS: u32 = 0x4008_556c;
pub const UI_DEV_SETUP: u32 = 0x405c_5503;
pub const UI_ABS_SETUP: u32 = 0x401c_5504;
pub const UI_BEGIN_FF_UPLOAD: u32 = 0xc068_55c8;
pub const UI_END_FF_UPLOAD: u32 = 0x4068_55c9;
pub const UI_BEGIN_FF_ERASE: u32 = 0xc00c_55ca;
pub const UI_END_FF_ERASE: u32 = 0x400c_55cb;

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidCreateReq {
    pub name: [u8; 128],
    pub phys: [u8; 64],
    pub uniq: [u8; 64],
    pub rd_data: *mut u8,
    pub rd_size: u16,
    pub bus: u16,
    pub vendor: u32,
    pub product: u32,
    pub version: u32,
    pub country: u32,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidCreate2Req {
    pub name: [u8; 128],
    pub phys: [u8; 64],
    pub uniq: [u8; 64],
    pub rd_size: u16,
    pub bus: u16,
    pub vendor: u32,
    pub product: u32,
    pub version: u32,
    pub country: u32,
    pub rd_data: [u8; MN_UHID_DATA_SIZE],
}

const MN_UHID_DATA_SIZE: usize = MN_PAD_UHID_DATA;

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidInputReq {
    pub data: [u8; MN_UHID_DATA_SIZE],
    pub size: u16,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidInput2Req {
    pub size: u16,
    pub data: [u8; MN_UHID_DATA_SIZE],
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidOutputReq {
    pub data: [u8; MN_UHID_DATA_SIZE],
    pub size: u16,
    pub rtype: u8,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidOutputEvReq {
    pub r#type: u16,
    pub code: u16,
    pub value: i32,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidGetReportReq {
    pub id: u32,
    pub rnum: u8,
    pub rtype: u8,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidGetReportReplyReq {
    pub id: u32,
    pub err: u16,
    pub size: u16,
    pub data: [u8; MN_UHID_DATA_SIZE],
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidSetReportReq {
    pub id: u32,
    pub rnum: u8,
    pub rtype: u8,
    pub size: u16,
    pub data: [u8; MN_UHID_DATA_SIZE],
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidSetReportReplyReq {
    pub id: u32,
    pub err: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MnUhidStartReq {
    pub dev_flags: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union MnUhidUnion {
    pub create: MnUhidCreateReq,
    pub input: MnUhidInputReq,
    pub output: MnUhidOutputReq,
    pub output_ev: MnUhidOutputEvReq,
    pub create2: MnUhidCreate2Req,
    pub input2: MnUhidInput2Req,
    pub get_report: MnUhidGetReportReq,
    pub get_report_reply: MnUhidGetReportReplyReq,
    pub set_report: MnUhidSetReportReq,
    pub set_report_reply: MnUhidSetReportReplyReq,
    pub start: MnUhidStartReq,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
pub struct MnUhidEvent {
    pub r#type: u32,
    pub u: MnUhidUnion,
}

const _: () = {
    assert!(core::mem::size_of::<MnUhidEvent>() == 4380);
    assert!(core::mem::offset_of!(MnUhidEvent, r#type) == 0);
    assert!(core::mem::offset_of!(MnUhidEvent, u) == 4);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, name) == 0);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, phys) == 128);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, uniq) == 192);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, rd_size) == 256);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, bus) == 258);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, vendor) == 260);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, product) == 264);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, version) == 268);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, country) == 272);
    assert!(core::mem::offset_of!(MnUhidCreate2Req, rd_data) == 276);
};

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct InputId {
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct UinputSetup {
    pub id: InputId,
    pub name: [u8; UINPUT_MAX_NAME_SIZE],
    pub ff_effects_max: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct InputAbsinfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct UinputAbsSetup {
    pub code: u16,
    pub absinfo: InputAbsinfo,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct FfTrigger {
    pub button: u16,
    pub interval: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct FfReplay {
    pub length: u16,
    pub delay: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct FfRumbleEffect {
    pub strong_magnitude: u16,
    pub weak_magnitude: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union FfEffectUnion {
    pub rumble: FfRumbleEffect,
    pub raw: [u64; 4],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct FfEffect {
    pub r#type: u16,
    pub id: i16,
    pub direction: u16,
    pub trigger: FfTrigger,
    pub replay: FfReplay,
    pub u: FfEffectUnion,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct UinputFfUpload {
    pub request_id: u32,
    pub retval: i32,
    pub effect: FfEffect,
    pub old: FfEffect,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct UinputFfErase {
    pub request_id: u32,
    pub retval: i32,
    pub effect_id: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct InputEventTimeval {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct InputEvent {
    pub time: InputEventTimeval,
    pub r#type: u16,
    pub code: u16,
    pub value: i32,
}

const _: () = {
    assert!(core::mem::size_of::<UinputSetup>() == 92);
    assert!(core::mem::size_of::<UinputAbsSetup>() == 28);
    assert!(core::mem::size_of::<FfEffect>() == 48);
    assert!(core::mem::size_of::<UinputFfUpload>() == 104);
    assert!(core::mem::size_of::<UinputFfErase>() == 12);
    assert!(core::mem::size_of::<InputEvent>() == 24);
};

pub struct TxBuf {
    pub buf: [u8; MN_PAD_TX_CAP],
    pub off: usize,
    pub len: usize,
    pub overflow_logged: bool,
}

impl TxBuf {
    pub fn new() -> Self {
        Self {
            buf: [0; MN_PAD_TX_CAP],
            off: 0,
            len: 0,
            overflow_logged: false,
        }
    }

    pub fn queue(&mut self, data: &[u8]) -> bool {
        if data.len() > self.buf.len() {
            return false;
        }
        if self.off > 0 && self.off + self.len + data.len() > self.buf.len() {
            self.buf.copy_within(self.off..self.off + self.len, 0);
            self.off = 0;
        }
        if self.len + data.len() > self.buf.len() {
            if !self.overflow_logged {
                eprintln!("mn-pad: tx buffer full, dropping message");
                self.overflow_logged = true;
            }
            return false;
        }
        let dst_start = self.off + self.len;
        self.buf[dst_start..dst_start + data.len()].copy_from_slice(data);
        self.len += data.len();
        true
    }

    pub fn queue_str(&mut self, s: &str) -> bool {
        self.queue(s.as_bytes())
    }

    pub fn flush(&mut self, fd: c_int) -> Result<(), c_int> {
        while self.len > 0 {
            // SAFETY: `fd` is an open writable descriptor and slice bounds `off..off+len` are in `buf`.
            let w = unsafe { libc::write(fd, self.buf[self.off..].as_ptr().cast(), self.len) };
            if w > 0 {
                let written = w as usize;
                self.off += written;
                self.len -= written;
            } else {
                let err = last_errno();
                if err == libc::EINTR {
                    continue;
                }
                if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                    break;
                }
                return Err(err);
            }
        }
        if self.len == 0 {
            self.off = 0;
            self.overflow_logged = false;
        } else if self.off > 0 {
            self.buf.copy_within(self.off..self.off + self.len, 0);
            self.off = 0;
        }
        Ok(())
    }
}

impl Default for TxBuf {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Default)]
pub struct RumbleSlot {
    pub uploaded: bool,
    pub playing: bool,
    pub strong: u16,
    pub weak: u16,
    pub length_ms: u16,
    pub delay_ms: u16,
    pub plays_left: u32,
    pub start_ms: u64,
}

pub struct RumbleState {
    pub slots: [RumbleSlot; MN_PAD_FF_SLOTS],
    pub last_strong: u16,
    pub last_weak: u16,
}

impl RumbleState {
    pub fn new() -> Self {
        Self {
            slots: [RumbleSlot::default(); MN_PAD_FF_SLOTS],
            last_strong: 0,
            last_weak: 0,
        }
    }

    fn emit_if_changed(&mut self, strong: u16, weak: u16, tx: &mut TxBuf) {
        if strong == self.last_strong && weak == self.last_weak {
            return;
        }
        self.last_strong = strong;
        self.last_weak = weak;
        let line = format!("rumble {strong} {weak}\n");
        tx.queue_str(&line);
    }

    pub fn tick(&mut self, now_ms: u64, tx: &mut TxBuf) -> u64 {
        let mut sum_strong: u32 = 0;
        let mut sum_weak: u32 = 0;
        let mut next_deadline = u64::MAX;

        for s in &mut self.slots {
            if !s.uploaded || !s.playing || s.plays_left == 0 {
                s.playing = false;
                continue;
            }
            if now_ms < s.start_ms {
                if s.start_ms < next_deadline {
                    next_deadline = s.start_ms;
                }
                continue;
            }
            if s.length_ms == 0 {
                sum_strong += u32::from(s.strong);
                sum_weak += u32::from(s.weak);
                continue;
            }
            let period = u64::from(s.length_ms);
            let elapsed_periods = (now_ms - s.start_ms) / period;
            if elapsed_periods >= u64::from(s.plays_left) {
                s.plays_left = 0;
                s.playing = false;
            } else if elapsed_periods > 0 {
                s.plays_left -= elapsed_periods as u32;
                s.start_ms += elapsed_periods * period;
            }
            if s.playing && now_ms >= s.start_ms {
                sum_strong += u32::from(s.strong);
                sum_weak += u32::from(s.weak);
                let end_ms = s.start_ms.saturating_add(period);
                if end_ms < next_deadline {
                    next_deadline = end_ms;
                }
            }
        }

        let out_strong = sum_strong.min(u32::from(u16::MAX)) as u16;
        let out_weak = sum_weak.min(u32::from(u16::MAX)) as u16;
        self.emit_if_changed(out_strong, out_weak, tx);
        next_deadline
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upload(
        &mut self,
        id: i32,
        r#type: u16,
        strong: u16,
        weak: u16,
        length_ms: u16,
        delay_ms: u16,
        now_ms: u64,
        tx: &mut TxBuf,
    ) -> i32 {
        if id < 0 || (id as usize) >= MN_PAD_FF_SLOTS || r#type != FF_RUMBLE {
            return -libc::EINVAL;
        }
        let s = &mut self.slots[id as usize];
        s.uploaded = true;
        s.strong = strong;
        s.weak = weak;
        s.length_ms = length_ms;
        s.delay_ms = delay_ms;
        if s.playing {
            s.start_ms = now_ms + u64::from(delay_ms);
        }
        self.tick(now_ms, tx);
        0
    }

    pub fn erase(&mut self, id: u32, now_ms: u64, tx: &mut TxBuf) -> i32 {
        if (id as usize) >= MN_PAD_FF_SLOTS {
            return -libc::EINVAL;
        }
        self.slots[id as usize] = RumbleSlot::default();
        self.tick(now_ms, tx);
        0
    }

    pub fn play(&mut self, code: u16, value: i32, now_ms: u64, tx: &mut TxBuf) {
        if (code as usize) >= MN_PAD_FF_SLOTS {
            return;
        }
        let s = &mut self.slots[code as usize];
        if !s.uploaded {
            return;
        }
        if value > 0 {
            s.playing = true;
            s.plays_left = value as u32;
            s.start_ms = now_ms + u64::from(s.delay_ms);
        } else {
            s.playing = false;
            s.plays_left = 0;
        }
        self.tick(now_ms, tx);
    }

    pub fn reset(&mut self, tx: &mut TxBuf) {
        self.slots = [RumbleSlot::default(); MN_PAD_FF_SLOTS];
        self.emit_if_changed(0, 0, tx);
    }
}

impl Default for RumbleState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PadAxisSpec {
    pub code: u16,
    pub min: i32,
    pub max: i32,
    pub fuzz: i32,
    pub flat: i32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PadEvItem {
    pub r#type: u16,
    pub code: u16,
    pub value: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PadCmd {
    Create {
        bus: u16,
        vid: u16,
        pid: u16,
        ver: u16,
        keys: Vec<u16>,
        axes: Vec<PadAxisSpec>,
        name: [u8; UINPUT_MAX_NAME_SIZE],
    },
    HidCreate {
        bus: u16,
        vid: u16,
        pid: u16,
        ver: u16,
        country: u32,
        desc: Vec<u8>,
        name: [u8; 128],
    },
    Remove,
    Ev {
        items: Vec<PadEvItem>,
    },
    HidInput {
        data: Vec<u8>,
    },
    HidGetReply {
        id: u32,
        err: u16,
        data: Vec<u8>,
    },
    HidSetReply {
        id: u32,
        err: u16,
    },
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(10 + (b - b'a')),
        b'A'..=b'F' => Some(10 + (b - b'A')),
        _ => None,
    }
}

pub fn hex_decode(hex: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if hex.len() & 1 != 0 {
        return None;
    }
    let n = hex.len() / 2;
    if n > max_out {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for pair in hex.as_chunks::<2>().0 {
        let hi = hex_val(pair[0])?;
        let lo = hex_val(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

pub fn hex_encode(input: &[u8], out: &mut [u8]) -> Option<usize> {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let needed = 2 * input.len();
    if out.len() < needed + 1 {
        return None;
    }
    for (i, &b) in input.iter().enumerate() {
        out[2 * i] = LUT[((b >> 4) & 0xf) as usize];
        out[2 * i + 1] = LUT[(b & 0xf) as usize];
    }
    out[needed] = 0;
    Some(needed)
}

fn parse_hex_u32(s: &[u8], min_digits: usize, max_digits: usize) -> Option<u32> {
    if s.len() < min_digits || s.len() > max_digits {
        return None;
    }
    let mut v: u32 = 0;
    for &b in s {
        let d = hex_val(b)?;
        v = (v << 4) | u32::from(d);
    }
    Some(v)
}

fn parse_hex_u16(s: &[u8]) -> Option<u16> {
    let v = parse_hex_u32(s, 1, 4)?;
    u16::try_from(v).ok()
}

fn parse_dec_u32(s: &[u8]) -> Option<u32> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    core::str::from_utf8(s).ok()?.parse::<u32>().ok()
}

fn parse_dec_u16(s: &[u8]) -> Option<u16> {
    let v = parse_dec_u32(s)?;
    u16::try_from(v).ok()
}

fn parse_dec_i32(s: &[u8]) -> Option<i32> {
    let digits = s.strip_prefix(b"-").unwrap_or(s);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    core::str::from_utf8(s).ok()?.parse::<i32>().ok()
}

fn next_tok<'a>(cursor: &mut &'a [u8]) -> Option<&'a [u8]> {
    if cursor.is_empty() {
        return None;
    }
    if let Some(pos) = cursor.iter().position(|&b| b == b' ') {
        let tok = &cursor[..pos];
        *cursor = &cursor[pos + 1..];
        if tok.is_empty() {
            None
        } else {
            Some(tok)
        }
    } else {
        let tok = *cursor;
        *cursor = &[];
        Some(tok)
    }
}

fn parse_keys_field(field: &[u8]) -> Option<Vec<u16>> {
    if field == b"-" {
        return Some(Vec::new());
    }
    let mut keys = Vec::new();
    for part in field.split(|&b| b == b',') {
        if part.is_empty() {
            return None;
        }
        let code = parse_dec_u16(part)?;
        if code > KEY_MAX || keys.len() >= MN_PAD_MAX_KEYS {
            return None;
        }
        keys.push(code);
    }
    Some(keys)
}

fn parse_axes_field(field: &[u8]) -> Option<Vec<PadAxisSpec>> {
    if field == b"-" {
        return Some(Vec::new());
    }
    let mut axes = Vec::new();
    for part in field.split(|&b| b == b',') {
        if part.is_empty() {
            return None;
        }
        let mut iter = part.split(|&b| b == b':');
        let p0 = iter.next()?;
        let p1 = iter.next()?;
        let p2 = iter.next()?;
        let p3 = iter.next()?;
        let p4 = iter.next()?;
        if iter.next().is_some() {
            return None;
        }
        let code = parse_dec_u16(p0)?;
        if code > ABS_MAX {
            return None;
        }
        let min = parse_dec_i32(p1)?;
        let max = parse_dec_i32(p2)?;
        let fuzz = parse_dec_i32(p3)?;
        let flat = parse_dec_i32(p4)?;
        if min > max || fuzz < 0 || flat < 0 || axes.len() >= MN_PAD_MAX_AXES {
            return None;
        }
        axes.push(PadAxisSpec {
            code,
            min,
            max,
            fuzz,
            flat,
        });
    }
    Some(axes)
}

fn copy_cstr_truncated<const N: usize>(dst: &mut [u8; N], src: &[u8]) {
    dst.fill(0);
    let copy_len = src.len().min(N.saturating_sub(1));
    dst[..copy_len].copy_from_slice(&src[..copy_len]);
}

pub fn parse_line(line: &[u8]) -> Option<PadCmd> {
    if line.is_empty() {
        return None;
    }
    let mut cur = line;
    let op = next_tok(&mut cur)?;

    match op {
        b"remove" => {
            if !cur.is_empty() {
                return None;
            }
            Some(PadCmd::Remove)
        }
        b"create" => {
            let f_bus = next_tok(&mut cur)?;
            let f_vid = next_tok(&mut cur)?;
            let f_pid = next_tok(&mut cur)?;
            let f_ver = next_tok(&mut cur)?;
            let f_keys = next_tok(&mut cur)?;
            let f_axes = next_tok(&mut cur)?;
            let name_bytes = cur;
            if name_bytes.is_empty() {
                return None;
            }
            let bus = parse_hex_u16(f_bus)?;
            let vid = parse_hex_u16(f_vid)?;
            let pid = parse_hex_u16(f_pid)?;
            let ver = parse_hex_u16(f_ver)?;
            let keys = parse_keys_field(f_keys)?;
            let axes = parse_axes_field(f_axes)?;
            let mut name = [0u8; UINPUT_MAX_NAME_SIZE];
            copy_cstr_truncated(&mut name, name_bytes);
            Some(PadCmd::Create {
                bus,
                vid,
                pid,
                ver,
                keys,
                axes,
                name,
            })
        }
        b"hid-create" => {
            let f_bus = next_tok(&mut cur)?;
            let f_vid = next_tok(&mut cur)?;
            let f_pid = next_tok(&mut cur)?;
            let f_ver = next_tok(&mut cur)?;
            let f_country = next_tok(&mut cur)?;
            let f_desc = next_tok(&mut cur)?;
            let name_bytes = cur;
            if name_bytes.is_empty() {
                return None;
            }
            let bus = parse_hex_u16(f_bus)?;
            let vid = parse_hex_u16(f_vid)?;
            let pid = parse_hex_u16(f_pid)?;
            let ver = parse_hex_u16(f_ver)?;
            let country = parse_hex_u32(f_country, 1, 8)?;
            let desc = hex_decode(f_desc, MN_PAD_UHID_DATA)?;
            if desc.is_empty() {
                return None;
            }
            let mut name = [0u8; 128];
            copy_cstr_truncated(&mut name, name_bytes);
            Some(PadCmd::HidCreate {
                bus,
                vid,
                pid,
                ver,
                country,
                desc,
                name,
            })
        }
        b"ev" => {
            if cur.is_empty() {
                return None;
            }
            let mut items = Vec::new();
            while !cur.is_empty() {
                let tok = next_tok(&mut cur)?;
                let mut parts = tok.split(|&b| b == b':');
                let p_type = parts.next()?;
                let p_code = parts.next()?;
                let p_val = parts.next()?;
                if parts.next().is_some() {
                    return None;
                }
                let r#type = parse_dec_u16(p_type)?;
                if r#type != EV_KEY && r#type != EV_ABS {
                    return None;
                }
                let code = parse_dec_u16(p_code)?;
                let value = parse_dec_i32(p_val)?;
                if items.len() >= MN_PAD_MAX_EV {
                    return None;
                }
                items.push(PadEvItem {
                    r#type,
                    code,
                    value,
                });
            }
            if items.is_empty() {
                return None;
            }
            Some(PadCmd::Ev { items })
        }
        b"hid-input" => {
            let f_hex = next_tok(&mut cur)?;
            if !cur.is_empty() {
                return None;
            }
            let data = hex_decode(f_hex, MN_PAD_UHID_DATA)?;
            if data.is_empty() {
                return None;
            }
            Some(PadCmd::HidInput { data })
        }
        b"hid-get-reply" => {
            let f_id = next_tok(&mut cur)?;
            let f_err = next_tok(&mut cur)?;
            let id = parse_dec_u32(f_id)?;
            let err = parse_dec_u16(f_err)?;
            let data = if !cur.is_empty() {
                let f_hex = next_tok(&mut cur)?;
                if !cur.is_empty() {
                    return None;
                }
                hex_decode(f_hex, MN_PAD_UHID_DATA)?
            } else {
                Vec::new()
            };
            Some(PadCmd::HidGetReply { id, err, data })
        }
        b"hid-set-reply" => {
            let f_id = next_tok(&mut cur)?;
            let f_err = next_tok(&mut cur)?;
            if !cur.is_empty() {
                return None;
            }
            let id = parse_dec_u32(f_id)?;
            let err = parse_dec_u16(f_err)?;
            Some(PadCmd::HidSetReply { id, err })
        }
        _ => None,
    }
}

pub fn port_basename(port_path: &str) -> &str {
    let base = match port_path.rsplit_once('/') {
        Some((_, b)) => b,
        None => port_path,
    };
    if base.is_empty() {
        "mn.pad"
    } else {
        base
    }
}

pub fn monotonic_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid mutable `timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) } < 0 {
        return 0;
    }
    if ts.tv_sec < 0 || ts.tv_nsec < 0 {
        return 0;
    }
    (ts.tv_sec as u64) * 1000 + ((ts.tv_nsec as u64) / 1_000_000)
}

fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

#[cfg(target_os = "linux")]
fn strerror_owned(err: c_int) -> String {
    // SAFETY: `strerror` returns a static or thread-local NUL-terminated string for `err`.
    let ptr = unsafe { libc::strerror(err) };
    if ptr.is_null() {
        return format!("error {err}");
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per POSIX `strerror`.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(target_os = "linux")]
mod linux_daemon {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering};

    static STOP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_sig: c_int) {
        STOP.store(true, Ordering::Relaxed);
    }

    #[derive(Copy, Clone, PartialEq, Eq)]
    enum ActiveDevKind {
        None,
        Uinput,
        Uhid,
    }

    struct PadDaemon {
        port_fd: c_int,
        dev_fd: c_int,
        dev_kind: ActiveDevKind,
        phys: [u8; 64],
        tx: Box<TxBuf>,
        rumble: RumbleState,
    }

    fn write_full(fd: c_int, buf: &[u8]) -> bool {
        let mut off = 0;
        while off < buf.len() {
            // SAFETY: `fd` is open and `buf[off..]` is valid readable memory.
            let w = unsafe { libc::write(fd, buf[off..].as_ptr().cast(), buf.len() - off) };
            if w > 0 {
                off += w as usize;
            } else if w < 0 && last_errno() == libc::EINTR {
                continue;
            } else {
                return false;
            }
        }
        true
    }

    fn event_bytes(ev: &MnUhidEvent) -> &[u8] {
        // SAFETY: `MnUhidEvent` is `#[repr(C, packed)]` and plain-old-data; viewing its 4380 bytes is valid.
        unsafe {
            core::slice::from_raw_parts(
                (ev as *const MnUhidEvent).cast::<u8>(),
                core::mem::size_of::<MnUhidEvent>(),
            )
        }
    }

    fn ioctl_noarg(fd: c_int, req: u32) -> c_int {
        // SAFETY: `fd` is an open uinput descriptor and `req` takes no argument.
        unsafe { libc::ioctl(fd, req as libc::Ioctl) }
    }

    fn ioctl_int(fd: c_int, req: u32, arg: c_int) -> c_int {
        // SAFETY: `fd` is an open uinput descriptor and `req` takes an integer value.
        unsafe { libc::ioctl(fd, req as libc::Ioctl, arg) }
    }

    fn ioctl_ptr<T>(fd: c_int, req: u32, arg: *mut T) -> c_int {
        // SAFETY: `fd` is an open uinput descriptor and `arg` points to valid struct `T`.
        unsafe { libc::ioctl(fd, req as libc::Ioctl, arg) }
    }

    fn destroy_active_dev(d: &mut PadDaemon) {
        if d.dev_fd >= 0 {
            if d.dev_kind == ActiveDevKind::Uinput {
                let _ = ioctl_noarg(d.dev_fd, UI_DEV_DESTROY);
            } else if d.dev_kind == ActiveDevKind::Uhid {
                // SAFETY: `MnUhidEvent` is plain-old-data where all-zero initialization is valid.
                let mut ev: MnUhidEvent = unsafe { core::mem::zeroed() };
                ev.r#type = MN_UHID_DESTROY;
                let _ = write_full(d.dev_fd, event_bytes(&ev));
            }
            // SAFETY: `d.dev_fd` is an open descriptor owned by `d`.
            unsafe { libc::close(d.dev_fd) };
            d.dev_fd = -1;
        }
        d.dev_kind = ActiveDevKind::None;
        d.rumble.reset(&mut d.tx);
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_create(
        d: &mut PadDaemon,
        bus: u16,
        vid: u16,
        pid: u16,
        ver: u16,
        keys: &[u16],
        axes: &[PadAxisSpec],
        name: &[u8; UINPUT_MAX_NAME_SIZE],
    ) {
        destroy_active_dev(d);

        // SAFETY: static C string path `/dev/uinput`.
        let fd = unsafe {
            libc::open(
                c"/dev/uinput".as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            eprintln!(
                "mn-pad: open /dev/uinput failed: {}",
                strerror_owned(last_errno())
            );
            return;
        }

        // SAFETY: `d.phys` is NUL-terminated.
        if unsafe { libc::ioctl(fd, UI_SET_PHYS as libc::Ioctl, d.phys.as_ptr()) } < 0 {
            eprintln!(
                "mn-pad: UI_SET_PHYS failed: {}",
                strerror_owned(last_errno())
            );
            // SAFETY: `fd` is open.
            unsafe { libc::close(fd) };
            return;
        }

        if !keys.is_empty() {
            if ioctl_int(fd, UI_SET_EVBIT, c_int::from(EV_KEY)) < 0 {
                eprintln!(
                    "mn-pad: UI_SET_EVBIT EV_KEY failed: {}",
                    strerror_owned(last_errno())
                );
                // SAFETY: `fd` is open.
                unsafe { libc::close(fd) };
                return;
            }
            for &k in keys {
                if ioctl_int(fd, UI_SET_KEYBIT, c_int::from(k)) < 0 {
                    eprintln!(
                        "mn-pad: UI_SET_KEYBIT {k} failed: {}",
                        strerror_owned(last_errno())
                    );
                    // SAFETY: `fd` is open.
                    unsafe { libc::close(fd) };
                    return;
                }
            }
        }

        if !axes.is_empty() {
            if ioctl_int(fd, UI_SET_EVBIT, c_int::from(EV_ABS)) < 0 {
                eprintln!(
                    "mn-pad: UI_SET_EVBIT EV_ABS failed: {}",
                    strerror_owned(last_errno())
                );
                // SAFETY: `fd` is open.
                unsafe { libc::close(fd) };
                return;
            }
            for ax in axes {
                if ioctl_int(fd, UI_SET_ABSBIT, c_int::from(ax.code)) < 0 {
                    eprintln!(
                        "mn-pad: UI_SET_ABSBIT {} failed: {}",
                        ax.code,
                        strerror_owned(last_errno())
                    );
                    // SAFETY: `fd` is open.
                    unsafe { libc::close(fd) };
                    return;
                }
                let mut abs_setup = UinputAbsSetup {
                    code: ax.code,
                    absinfo: InputAbsinfo {
                        value: 0,
                        minimum: ax.min,
                        maximum: ax.max,
                        fuzz: ax.fuzz,
                        flat: ax.flat,
                        resolution: 0,
                    },
                };
                if ioctl_ptr(fd, UI_ABS_SETUP, &raw mut abs_setup) < 0 {
                    eprintln!(
                        "mn-pad: UI_ABS_SETUP {} failed: {}",
                        ax.code,
                        strerror_owned(last_errno())
                    );
                    // SAFETY: `fd` is open.
                    unsafe { libc::close(fd) };
                    return;
                }
            }
        }

        if ioctl_int(fd, UI_SET_EVBIT, c_int::from(EV_FF)) < 0
            || ioctl_int(fd, UI_SET_FFBIT, c_int::from(FF_RUMBLE)) < 0
        {
            eprintln!(
                "mn-pad: UI_SET_FFBIT FF_RUMBLE failed: {}",
                strerror_owned(last_errno())
            );
            // SAFETY: `fd` is open.
            unsafe { libc::close(fd) };
            return;
        }

        let mut usetup = UinputSetup {
            id: InputId {
                bustype: bus,
                vendor: vid,
                product: pid,
                version: ver,
            },
            name: *name,
            ff_effects_max: MN_PAD_FF_SLOTS as u32,
        };

        if ioctl_ptr(fd, UI_DEV_SETUP, &raw mut usetup) < 0 || ioctl_noarg(fd, UI_DEV_CREATE) < 0 {
            eprintln!(
                "mn-pad: UI_DEV_SETUP/CREATE failed: {}",
                strerror_owned(last_errno())
            );
            // SAFETY: `fd` is open.
            unsafe { libc::close(fd) };
            return;
        }

        d.dev_fd = fd;
        d.dev_kind = ActiveDevKind::Uinput;
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_hid_create(
        d: &mut PadDaemon,
        bus: u16,
        vid: u16,
        pid: u16,
        ver: u16,
        country: u32,
        desc: &[u8],
        name: &[u8; 128],
    ) {
        destroy_active_dev(d);

        // SAFETY: static C string path `/dev/uhid`.
        let fd = unsafe {
            libc::open(
                c"/dev/uhid".as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            eprintln!(
                "mn-pad: open /dev/uhid failed: {}",
                strerror_owned(last_errno())
            );
            return;
        }

        // SAFETY: `MnUhidEvent` is plain-old-data where all-zero initialization is valid.
        let mut ev: MnUhidEvent = unsafe { core::mem::zeroed() };
        ev.r#type = MN_UHID_CREATE2;
        // SAFETY: initializing the `create2` union variant matching `MN_UHID_CREATE2`.
        unsafe {
            ev.u.create2.name = *name;
            ev.u.create2.phys = d.phys;
            ev.u.create2.rd_size = desc.len() as u16;
            ev.u.create2.bus = bus;
            ev.u.create2.vendor = u32::from(vid);
            ev.u.create2.product = u32::from(pid);
            ev.u.create2.version = u32::from(ver);
            ev.u.create2.country = country;
            ev.u.create2.rd_data[..desc.len()].copy_from_slice(desc);
        }

        if !write_full(fd, event_bytes(&ev)) {
            eprintln!(
                "mn-pad: UHID_CREATE2 write failed: {}",
                strerror_owned(last_errno())
            );
            // SAFETY: `fd` is open.
            unsafe { libc::close(fd) };
            return;
        }

        d.dev_fd = fd;
        d.dev_kind = ActiveDevKind::Uhid;
    }

    fn handle_ev(d: &PadDaemon, items: &[PadEvItem]) {
        if d.dev_kind != ActiveDevKind::Uinput || d.dev_fd < 0 {
            return;
        }
        let mut buf = [InputEvent::default(); MN_PAD_MAX_EV + 1];
        for (i, item) in items.iter().enumerate() {
            buf[i].r#type = item.r#type;
            buf[i].code = item.code;
            buf[i].value = item.value;
        }
        buf[items.len()].r#type = EV_SYN;
        buf[items.len()].code = SYN_REPORT;
        buf[items.len()].value = 0;

        let count = items.len() + 1;
        let bytes = count * core::mem::size_of::<InputEvent>();
        loop {
            // SAFETY: `d.dev_fd` is open and `buf[..count]` holds `bytes` initialized bytes.
            let w = unsafe { libc::write(d.dev_fd, buf.as_ptr().cast(), bytes) };
            if w < 0 && last_errno() == libc::EINTR {
                continue;
            }
            if w < 0 || (w as usize) != bytes {
                eprintln!(
                    "mn-pad: uinput write failed: {}",
                    strerror_owned(last_errno())
                );
            }
            break;
        }
    }

    fn handle_hid_input(d: &PadDaemon, data: &[u8]) {
        if d.dev_kind != ActiveDevKind::Uhid || d.dev_fd < 0 {
            return;
        }
        // SAFETY: `MnUhidEvent` is plain-old-data where all-zero initialization is valid.
        let mut ev: MnUhidEvent = unsafe { core::mem::zeroed() };
        ev.r#type = MN_UHID_INPUT2;
        // SAFETY: initializing the `input2` union variant matching `MN_UHID_INPUT2`.
        unsafe {
            ev.u.input2.size = data.len() as u16;
            ev.u.input2.data[..data.len()].copy_from_slice(data);
        }
        if !write_full(d.dev_fd, event_bytes(&ev)) {
            eprintln!(
                "mn-pad: UHID_INPUT2 write failed: {}",
                strerror_owned(last_errno())
            );
        }
    }

    fn handle_hid_get_reply(d: &PadDaemon, id: u32, err: u16, data: &[u8]) {
        if d.dev_kind != ActiveDevKind::Uhid || d.dev_fd < 0 {
            return;
        }
        // SAFETY: `MnUhidEvent` is plain-old-data where all-zero initialization is valid.
        let mut ev: MnUhidEvent = unsafe { core::mem::zeroed() };
        ev.r#type = MN_UHID_GET_REPORT_REPLY;
        // SAFETY: initializing the `get_report_reply` union variant.
        unsafe {
            ev.u.get_report_reply.id = id;
            ev.u.get_report_reply.err = err;
            ev.u.get_report_reply.size = data.len() as u16;
            if !data.is_empty() {
                ev.u.get_report_reply.data[..data.len()].copy_from_slice(data);
            }
        }
        if !write_full(d.dev_fd, event_bytes(&ev)) {
            eprintln!(
                "mn-pad: UHID_GET_REPORT_REPLY write failed: {}",
                strerror_owned(last_errno())
            );
        }
    }

    fn handle_hid_set_reply(d: &PadDaemon, id: u32, err: u16) {
        if d.dev_kind != ActiveDevKind::Uhid || d.dev_fd < 0 {
            return;
        }
        // SAFETY: `MnUhidEvent` is plain-old-data where all-zero initialization is valid.
        let mut ev: MnUhidEvent = unsafe { core::mem::zeroed() };
        ev.r#type = MN_UHID_SET_REPORT_REPLY;
        ev.u.set_report_reply.id = id;
        ev.u.set_report_reply.err = err;
        if !write_full(d.dev_fd, event_bytes(&ev)) {
            eprintln!(
                "mn-pad: UHID_SET_REPORT_REPLY write failed: {}",
                strerror_owned(last_errno())
            );
        }
    }

    fn dispatch_cmd(d: &mut PadDaemon, cmd: &PadCmd) {
        match cmd {
            PadCmd::Create {
                bus,
                vid,
                pid,
                ver,
                keys,
                axes,
                name,
            } => handle_create(d, *bus, *vid, *pid, *ver, keys, axes, name),
            PadCmd::HidCreate {
                bus,
                vid,
                pid,
                ver,
                country,
                desc,
                name,
            } => handle_hid_create(d, *bus, *vid, *pid, *ver, *country, desc, name),
            PadCmd::Remove => destroy_active_dev(d),
            PadCmd::Ev { items } => handle_ev(d, items),
            PadCmd::HidInput { data } => handle_hid_input(d, data),
            PadCmd::HidGetReply { id, err, data } => handle_hid_get_reply(d, *id, *err, data),
            PadCmd::HidSetReply { id, err } => handle_hid_set_reply(d, *id, *err),
        }
    }

    fn uhid_rtype_str(rtype: u8) -> Option<&'static str> {
        match rtype {
            MN_UHID_FEATURE_REPORT => Some("feature"),
            MN_UHID_OUTPUT_REPORT => Some("output"),
            MN_UHID_INPUT_REPORT => Some("input"),
            _ => None,
        }
    }

    fn handle_uinput_readable(d: &mut PadDaemon) {
        let mut evs = [InputEvent::default(); 64];
        loop {
            // SAFETY: `d.dev_fd` is open and `evs` is a valid buffer of 64 `InputEvent`s.
            let n = unsafe {
                libc::read(
                    d.dev_fd,
                    evs.as_mut_ptr().cast(),
                    core::mem::size_of_val(&evs),
                )
            };
            if n < 0 {
                let err = last_errno();
                if err == libc::EINTR {
                    continue;
                }
                if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                    break;
                }
                eprintln!("mn-pad: uinput read failed: {}", strerror_owned(err));
                break;
            }
            if n == 0 {
                break;
            }
            let cnt = (n as usize) / core::mem::size_of::<InputEvent>();
            for ev in &evs[..cnt] {
                if ev.r#type == EV_UINPUT {
                    if ev.code == UI_FF_UPLOAD {
                        // SAFETY: `UinputFfUpload` is plain-old-data where all-zero initialization is valid.
                        let mut up: UinputFfUpload = unsafe { core::mem::zeroed() };
                        up.request_id = ev.value as u32;
                        if ioctl_ptr(d.dev_fd, UI_BEGIN_FF_UPLOAD, &raw mut up) == 0 {
                            let now = monotonic_ms();
                            // SAFETY: kernel filled `up.effect` for `FF_RUMBLE` / upload.
                            let (strong, weak) = unsafe {
                                (
                                    up.effect.u.rumble.strong_magnitude,
                                    up.effect.u.rumble.weak_magnitude,
                                )
                            };
                            up.retval = d.rumble.upload(
                                i32::from(up.effect.id),
                                up.effect.r#type,
                                strong,
                                weak,
                                up.effect.replay.length,
                                up.effect.replay.delay,
                                now,
                                &mut d.tx,
                            );
                            if ioctl_ptr(d.dev_fd, UI_END_FF_UPLOAD, &raw mut up) < 0 {
                                eprintln!(
                                    "mn-pad: UI_END_FF_UPLOAD failed: {}",
                                    strerror_owned(last_errno())
                                );
                            }
                        }
                    } else if ev.code == UI_FF_ERASE {
                        let mut er = UinputFfErase {
                            request_id: ev.value as u32,
                            retval: 0,
                            effect_id: 0,
                        };
                        if ioctl_ptr(d.dev_fd, UI_BEGIN_FF_ERASE, &raw mut er) == 0 {
                            let now = monotonic_ms();
                            er.retval = d.rumble.erase(er.effect_id, now, &mut d.tx);
                            if ioctl_ptr(d.dev_fd, UI_END_FF_ERASE, &raw mut er) < 0 {
                                eprintln!(
                                    "mn-pad: UI_END_FF_ERASE failed: {}",
                                    strerror_owned(last_errno())
                                );
                            }
                        }
                    }
                } else if ev.r#type == EV_FF {
                    d.rumble.play(ev.code, ev.value, monotonic_ms(), &mut d.tx);
                }
            }
        }
    }

    fn handle_uhid_readable(d: &mut PadDaemon) {
        // SAFETY: `MnUhidEvent` is plain-old-data where all-zero initialization is valid.
        let mut ev: MnUhidEvent = unsafe { core::mem::zeroed() };
        let mut hex = [0u8; MN_PAD_UHID_DATA * 2 + 1];

        loop {
            // SAFETY: `d.dev_fd` is open and `ev` is 4380 bytes of writable storage.
            let n = unsafe {
                libc::read(
                    d.dev_fd,
                    (&raw mut ev).cast(),
                    core::mem::size_of::<MnUhidEvent>(),
                )
            };
            if n < 0 {
                let err = last_errno();
                if err == libc::EINTR {
                    continue;
                }
                if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                    break;
                }
                eprintln!("mn-pad: uhid read failed: {}", strerror_owned(err));
                break;
            }
            if n == 0 {
                break;
            }

            match ev.r#type {
                MN_UHID_OUTPUT => {
                    // SAFETY: `ev.r#type == MN_UHID_OUTPUT` selects `ev.u.output`.
                    let (rtype, size, data) =
                        unsafe { (ev.u.output.rtype, ev.u.output.size, ev.u.output.data) };
                    let Some(rt) = uhid_rtype_str(rtype) else {
                        continue;
                    };
                    let size = usize::from(size);
                    if size > MN_PAD_UHID_DATA {
                        continue;
                    }
                    let Some(hex_len) = hex_encode(&data[..size], &mut hex) else {
                        continue;
                    };
                    let hex_str = core::str::from_utf8(&hex[..hex_len]).unwrap_or("");
                    let line = format!("hid-output {rt} {hex_str}\n");
                    if line.len() < MN_PAD_LINE_MAX {
                        d.tx.queue_str(&line);
                    }
                }
                MN_UHID_GET_REPORT => {
                    // SAFETY: `ev.r#type == MN_UHID_GET_REPORT` selects `ev.u.get_report`.
                    let (id, rtype, rnum) = unsafe {
                        (
                            ev.u.get_report.id,
                            ev.u.get_report.rtype,
                            ev.u.get_report.rnum,
                        )
                    };
                    let Some(rt) = uhid_rtype_str(rtype) else {
                        continue;
                    };
                    let line = format!("hid-get {id} {rt} {rnum}\n");
                    if line.len() < MN_PAD_LINE_MAX {
                        d.tx.queue_str(&line);
                    }
                }
                MN_UHID_SET_REPORT => {
                    // SAFETY: `ev.r#type == MN_UHID_SET_REPORT` selects `ev.u.set_report`.
                    let (id, rtype, size, data) = unsafe {
                        (
                            ev.u.set_report.id,
                            ev.u.set_report.rtype,
                            ev.u.set_report.size,
                            ev.u.set_report.data,
                        )
                    };
                    let Some(rt) = uhid_rtype_str(rtype) else {
                        continue;
                    };
                    let size = usize::from(size);
                    if size > MN_PAD_UHID_DATA {
                        continue;
                    }
                    let Some(hex_len) = hex_encode(&data[..size], &mut hex) else {
                        continue;
                    };
                    let hex_str = core::str::from_utf8(&hex[..hex_len]).unwrap_or("");
                    let line = format!("hid-set {id} {rt} {hex_str}\n");
                    if line.len() < MN_PAD_LINE_MAX {
                        d.tx.queue_str(&line);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn run_daemon(port_path: &CStr) -> c_int {
        STOP.store(false, Ordering::Relaxed);
        // SAFETY: `sigaction` is a plain C struct initialized with zeros before setting `sa_handler`.
        let mut sa: libc::sigaction = unsafe { core::mem::zeroed() };
        sa.sa_sigaction = libc::SIG_IGN;
        // SAFETY: valid `sigaction` struct for `SIGPIPE`.
        unsafe { libc::sigaction(libc::SIGPIPE, &raw const sa, core::ptr::null_mut()) };
        sa.sa_sigaction = on_signal as *const () as usize;
        // SAFETY: valid `sigaction` struct for `SIGTERM` and `SIGINT`.
        unsafe {
            libc::sigaction(libc::SIGTERM, &raw const sa, core::ptr::null_mut());
            libc::sigaction(libc::SIGINT, &raw const sa, core::ptr::null_mut());
        }

        // SAFETY: `port_path` is a valid NUL-terminated C string.
        let port_fd = unsafe {
            libc::open(
                port_path.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if port_fd < 0 {
            let err = last_errno();
            if err == libc::ENOENT {
                return 0;
            }
            eprintln!(
                "mn-pad: open {} failed: {}",
                port_path.to_string_lossy(),
                strerror_owned(err)
            );
            return 1;
        }

        let mut phys = [0u8; 64];
        let base = port_basename(&port_path.to_string_lossy()).to_string();
        copy_cstr_truncated(&mut phys, base.as_bytes());

        let mut d = PadDaemon {
            port_fd,
            dev_fd: -1,
            dev_kind: ActiveDevKind::None,
            phys,
            tx: Box::new(TxBuf::new()),
            rumble: RumbleState::new(),
        };

        d.tx.queue_str("hello\n");
        // SAFETY: static C string path `/dev/uhid`.
        let uhid_probe = unsafe {
            libc::open(
                c"/dev/uhid".as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if uhid_probe >= 0 {
            // SAFETY: `uhid_probe` is an open descriptor.
            unsafe { libc::close(uhid_probe) };
            d.tx.queue_str("caps hid\n");
        }

        let mut line = vec![0u8; MN_PAD_LINE_MAX];
        let mut line_len = 0usize;
        let mut discard = false;
        let mut chunk = [0u8; 4096];
        let mut exit_code = 0;

        while !STOP.load(Ordering::Relaxed) {
            let now_ms = monotonic_ms();
            let next_deadline = d.rumble.tick(now_ms, &mut d.tx);
            if d.tx.len > 0 {
                if let Err(err) = d.tx.flush(d.port_fd) {
                    eprintln!("mn-pad: port write failed: {}", strerror_owned(err));
                    exit_code = 1;
                    break;
                }
            }

            let mut timeout_ms = if next_deadline != u64::MAX {
                let cur_ms = monotonic_ms();
                let rem = next_deadline.saturating_sub(cur_ms);
                if rem > i32::MAX as u64 {
                    i32::MAX
                } else {
                    rem as i32
                }
            } else {
                -1
            };
            if d.tx.len > 0 && !(0..=MN_PAD_POLL_TX_MS).contains(&timeout_ms) {
                timeout_ms = MN_PAD_POLL_TX_MS;
            }

            let mut pfds = [
                libc::pollfd {
                    fd: d.port_fd,
                    events: libc::POLLIN | if d.tx.len > 0 { libc::POLLOUT } else { 0 },
                    revents: 0,
                },
                libc::pollfd {
                    fd: d.dev_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds: libc::nfds_t = if d.dev_fd >= 0 { 2 } else { 1 };

            // SAFETY: `pfds` holds `nfds` valid `pollfd` entries.
            let pr = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
            if pr < 0 {
                let err = last_errno();
                if err == libc::EINTR {
                    continue;
                }
                eprintln!("mn-pad: poll failed: {}", strerror_owned(err));
                exit_code = 1;
                break;
            }

            if nfds == 2 && (pfds[1].revents & libc::POLLIN) != 0 {
                match d.dev_kind {
                    ActiveDevKind::Uinput => handle_uinput_readable(&mut d),
                    ActiveDevKind::Uhid => handle_uhid_readable(&mut d),
                    ActiveDevKind::None => {}
                }
            }

            if (pfds[0].revents & libc::POLLOUT) != 0 {
                if let Err(err) = d.tx.flush(d.port_fd) {
                    eprintln!("mn-pad: port write failed: {}", strerror_owned(err));
                    exit_code = 1;
                    break;
                }
            }

            if (pfds[0].revents & libc::POLLIN) != 0 {
                let mut eof = false;
                loop {
                    // SAFETY: `d.port_fd` is open and `chunk` is a 4096-byte buffer.
                    let n =
                        unsafe { libc::read(d.port_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
                    if n < 0 {
                        let err = last_errno();
                        if err == libc::EINTR {
                            continue;
                        }
                        if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                            break;
                        }
                        eprintln!("mn-pad: port read failed: {}", strerror_owned(err));
                        exit_code = 1;
                        eof = true;
                        break;
                    }
                    if n == 0 {
                        eof = true;
                        break;
                    }
                    for &c in &chunk[..n as usize] {
                        if c == b'\n' {
                            if !discard {
                                let mut end = line_len;
                                if end > 0 && line[end - 1] == b'\r' {
                                    end -= 1;
                                }
                                if let Some(cmd) = parse_line(&line[..end]) {
                                    dispatch_cmd(&mut d, &cmd);
                                }
                            }
                            line_len = 0;
                            discard = false;
                        } else if !discard {
                            if c == 0 || line_len >= MN_PAD_LINE_MAX - 1 {
                                discard = true;
                            } else {
                                line[line_len] = c;
                                line_len += 1;
                            }
                        }
                    }
                }
                if eof {
                    break;
                }
            } else if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                break;
            }
        }

        destroy_active_dev(&mut d);
        if d.tx.len > 0 {
            let _ = d.tx.flush(d.port_fd);
        }
        // SAFETY: `d.port_fd` is an open descriptor owned by `d`.
        unsafe { libc::close(d.port_fd) };
        exit_code
    }
}

pub fn check_uhid_abi() -> Result<(), &'static str> {
    use core::mem::{offset_of, size_of};
    if size_of::<MnUhidEvent>() != 4380 {
        return Err("sizeof MnUhidEvent != 4380");
    }
    if offset_of!(MnUhidEvent, r#type) != 0 || offset_of!(MnUhidEvent, u) != 4 {
        return Err("MnUhidEvent base offsets mismatch");
    }
    if offset_of!(MnUhidCreate2Req, name) != 0
        || offset_of!(MnUhidCreate2Req, phys) != 128
        || offset_of!(MnUhidCreate2Req, uniq) != 192
        || offset_of!(MnUhidCreate2Req, rd_size) != 256
        || offset_of!(MnUhidCreate2Req, bus) != 258
        || offset_of!(MnUhidCreate2Req, vendor) != 260
        || offset_of!(MnUhidCreate2Req, product) != 264
        || offset_of!(MnUhidCreate2Req, version) != 268
        || offset_of!(MnUhidCreate2Req, country) != 272
        || offset_of!(MnUhidCreate2Req, rd_data) != 276
    {
        return Err("MnUhidCreate2Req offsets mismatch");
    }
    if offset_of!(MnUhidInput2Req, size) != 0 || offset_of!(MnUhidInput2Req, data) != 2 {
        return Err("MnUhidInput2Req offsets mismatch");
    }
    if offset_of!(MnUhidOutputReq, data) != 0
        || offset_of!(MnUhidOutputReq, size) != 4096
        || offset_of!(MnUhidOutputReq, rtype) != 4098
    {
        return Err("MnUhidOutputReq offsets mismatch");
    }
    if offset_of!(MnUhidGetReportReq, id) != 0
        || offset_of!(MnUhidGetReportReq, rnum) != 4
        || offset_of!(MnUhidGetReportReq, rtype) != 5
    {
        return Err("MnUhidGetReportReq offsets mismatch");
    }
    if offset_of!(MnUhidGetReportReplyReq, id) != 0
        || offset_of!(MnUhidGetReportReplyReq, err) != 4
        || offset_of!(MnUhidGetReportReplyReq, size) != 6
        || offset_of!(MnUhidGetReportReplyReq, data) != 8
    {
        return Err("MnUhidGetReportReplyReq offsets mismatch");
    }
    if offset_of!(MnUhidSetReportReq, id) != 0
        || offset_of!(MnUhidSetReportReq, rnum) != 4
        || offset_of!(MnUhidSetReportReq, rtype) != 5
        || offset_of!(MnUhidSetReportReq, size) != 6
        || offset_of!(MnUhidSetReportReq, data) != 8
    {
        return Err("MnUhidSetReportReq offsets mismatch");
    }
    if offset_of!(MnUhidSetReportReplyReq, id) != 0 || offset_of!(MnUhidSetReportReplyReq, err) != 4
    {
        return Err("MnUhidSetReportReplyReq offsets mismatch");
    }
    Ok(())
}

pub fn run_selftest() -> c_int {
    if let Err(msg) = check_uhid_abi() {
        eprintln!("selftest FAIL: {msg}");
        return 1;
    }

    // Hex codec checks
    let Some(decoded) = hex_decode(b"0aFf12", 8) else {
        eprintln!("selftest FAIL: hex_decode valid");
        return 1;
    };
    if decoded != [0x0a, 0xff, 0x12] {
        eprintln!("selftest FAIL: hex_decode mismatch");
        return 1;
    }
    let mut encoded = [0u8; 16];
    let Some(enc_len) = hex_encode(&decoded, &mut encoded) else {
        eprintln!("selftest FAIL: hex_encode valid");
        return 1;
    };
    if &encoded[..enc_len] != b"0aff12" || hex_encode(&decoded, &mut encoded[..6]).is_some() {
        eprintln!("selftest FAIL: hex_encode checks");
        return 1;
    }
    if hex_decode(b"0", 8).is_some()
        || hex_decode(b"0g", 8).is_some()
        || hex_decode(b"001122334455667788", 8).is_some()
        || hex_decode(b"", 8).is_none_or(|v| !v.is_empty())
    {
        eprintln!("selftest FAIL: hex_decode edge cases");
        return 1;
    }

    // Rumble checks
    let mut rs = RumbleState::new();
    let mut tx = TxBuf::new();
    let take = |tx: &mut TxBuf| -> String {
        let s = String::from_utf8_lossy(&tx.buf[tx.off..tx.off + tx.len]).into_owned();
        tx.off = 0;
        tx.len = 0;
        s
    };
    if rs.upload(0, FF_RUMBLE + 1, 100, 100, 100, 0, 1000, &mut tx) != -libc::EINVAL
        || rs.upload(-1, FF_RUMBLE, 100, 100, 100, 0, 1000, &mut tx) != -libc::EINVAL
        || rs.upload(16, FF_RUMBLE, 100, 100, 100, 0, 1000, &mut tx) != -libc::EINVAL
        || rs.erase(16, 1000, &mut tx) != -libc::EINVAL
    {
        eprintln!("selftest FAIL: rumble bounds");
        return 1;
    }
    if rs.upload(0, FF_RUMBLE, 30000, 10000, 100, 0, 1000, &mut tx) != 0 {
        eprintln!("selftest FAIL: rumble upload");
        return 1;
    }
    rs.play(0, 1, 1000, &mut tx);
    if take(&mut tx) != "rumble 30000 10000\n"
        || rs.tick(1099, &mut tx) != 1100
        || !take(&mut tx).is_empty()
        || rs.tick(1100, &mut tx) != u64::MAX
        || take(&mut tx) != "rumble 0 0\n"
    {
        eprintln!("selftest FAIL: rumble play/expire");
        return 1;
    }

    // Protocol parser smoke check
    if parse_line(b"remove") != Some(PadCmd::Remove)
        || parse_line(b"unknown arg").is_some()
        || parse_line(b"create 0003 045e 028e 0114 - - DualSense").is_none()
    {
        eprintln!("selftest FAIL: protocol parser");
        return 1;
    }

    // Monotonic clock & pipe tx flush
    let t0 = monotonic_ms();
    let t1 = monotonic_ms();
    if t1 < t0 {
        eprintln!("selftest FAIL: monotonic_ms");
        return 1;
    }
    let mut fds = [0 as c_int; 2];
    // SAFETY: `fds` points to 2 ints.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        eprintln!("selftest FAIL: pipe");
        return 1;
    }
    // SAFETY: `fds[1]` is open.
    let fl = unsafe { libc::fcntl(fds[1], libc::F_GETFL, 0) };
    // SAFETY: `fds[1]` is open.
    if fl < 0 || unsafe { libc::fcntl(fds[1], libc::F_SETFL, fl | libc::O_NONBLOCK) } != 0 {
        // SAFETY: closing pipe fds.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        eprintln!("selftest FAIL: fcntl");
        return 1;
    }
    let mut tx_pipe = TxBuf::new();
    tx_pipe.queue_str("hello\n");
    tx_pipe.queue_str("caps hid\n");
    let flush_ok = tx_pipe.flush(fds[1]).is_ok() && tx_pipe.len == 0 && tx_pipe.off == 0;
    let mut buf = [0u8; 64];
    // SAFETY: `fds[0]` is open and `buf` has 64 bytes.
    let n = unsafe { libc::read(fds[0], buf.as_mut_ptr().cast(), buf.len()) };
    // SAFETY: closing pipe fds.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
    if !flush_ok || n != 15 || &buf[..15] != b"hello\ncaps hid\n" {
        eprintln!("selftest FAIL: tx_flush");
        return 1;
    }

    println!("mn-pad: selftest ok");
    0
}

pub unsafe fn mn_pad_main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    let arg0 = if argc > 0 && !argv.is_null() {
        // SAFETY: `argc > 0` guarantees `*argv` is readable.
        let p = unsafe { *argv };
        if p.is_null() {
            "mn-pad".to_owned()
        } else {
            // SAFETY: `p` is non-null NUL-terminated string.
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    } else {
        "mn-pad".to_owned()
    };

    if argc == 2 && !argv.is_null() {
        // SAFETY: `argc == 2` guarantees `argv.add(1)` is readable.
        let arg1 = unsafe { *argv.add(1) };
        if !arg1.is_null() {
            // SAFETY: `arg1` is non-null NUL-terminated string.
            if unsafe { CStr::from_ptr(arg1) }.to_bytes() == b"--selftest" {
                return run_selftest();
            }
        }
    }
    if argc > 1 {
        eprintln!("usage: {arg0} [--selftest]");
        return 2;
    }

    #[cfg(target_os = "linux")]
    {
        match std::env::var("MN_PAD_PORT") {
            Ok(port) if !port.is_empty() => {
                if let Ok(c_port) = std::ffi::CString::new(port) {
                    linux_daemon::run_daemon(&c_port)
                } else {
                    eprintln!("mn-pad: invalid MN_PAD_PORT");
                    1
                }
            }
            _ => linux_daemon::run_daemon(MN_PAD_DEFAULT_PORT),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("mn-pad: daemon mode requires Linux; use --selftest on host");
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx_take(tx: &mut TxBuf) -> String {
        let s = String::from_utf8_lossy(&tx.buf[tx.off..tx.off + tx.len]).into_owned();
        tx.off = 0;
        tx.len = 0;
        s
    }

    #[test]
    fn test_uhid_abi() {
        assert_eq!(check_uhid_abi(), Ok(()));
    }

    #[test]
    fn test_hex() {
        let decoded = hex_decode(b"0aFf12", 8).unwrap();
        assert_eq!(decoded, vec![0x0a, 0xff, 0x12]);

        let mut encoded = [0u8; 16];
        let n = hex_encode(&decoded, &mut encoded).unwrap();
        assert_eq!(&encoded[..n], b"0aff12");
        assert!(hex_encode(&decoded, &mut encoded[..6]).is_none());

        assert!(hex_decode(b"0", 8).is_none());
        assert!(hex_decode(b"0g", 8).is_none());
        assert!(hex_decode(b"001122334455667788", 8).is_none());
        assert_eq!(hex_decode(b"", 8), Some(Vec::new()));
    }

    #[test]
    fn test_rumble() {
        let mut rs = RumbleState::new();
        let mut tx = Box::new(TxBuf::new());

        // Reject non-FF_RUMBLE and out-of-range slots
        assert_eq!(
            rs.upload(0, FF_RUMBLE + 1, 100, 100, 100, 0, 1000, &mut tx),
            -libc::EINVAL
        );
        assert_eq!(
            rs.upload(-1, FF_RUMBLE, 100, 100, 100, 0, 1000, &mut tx),
            -libc::EINVAL
        );
        assert_eq!(
            rs.upload(16, FF_RUMBLE, 100, 100, 100, 0, 1000, &mut tx),
            -libc::EINVAL
        );
        assert_eq!(rs.erase(16, 1000, &mut tx), -libc::EINVAL);

        // Basic play & expiration
        assert_eq!(
            rs.upload(0, FF_RUMBLE, 30000, 10000, 100, 0, 1000, &mut tx),
            0
        );
        rs.play(0, 1, 1000, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 30000 10000\n");
        assert_eq!(rs.tick(1099, &mut tx), 1100);
        assert_eq!(tx_take(&mut tx), "");
        assert_eq!(rs.tick(1100, &mut tx), u64::MAX);
        assert_eq!(tx_take(&mut tx), "rumble 0 0\n");

        // Delay + repetitions (including multi-period jump)
        assert_eq!(
            rs.upload(1, FF_RUMBLE, 20000, 5000, 50, 40, 2000, &mut tx),
            0
        );
        rs.play(1, 3, 2000, &mut tx);
        assert_eq!(tx_take(&mut tx), "");
        assert_eq!(rs.tick(2039, &mut tx), 2040);
        assert_eq!(rs.tick(2040, &mut tx), 2090);
        assert_eq!(tx_take(&mut tx), "rumble 20000 5000\n");
        assert_eq!(rs.tick(2150, &mut tx), 2190);
        assert_eq!(tx_take(&mut tx), "");
        assert_eq!(rs.tick(2190, &mut tx), u64::MAX);
        assert_eq!(tx_take(&mut tx), "rumble 0 0\n");

        // Zero-length indefinite + explicit stop
        assert_eq!(rs.upload(2, FF_RUMBLE, 1234, 5678, 0, 0, 3000, &mut tx), 0);
        rs.play(2, 1, 3000, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 1234 5678\n");
        assert_eq!(rs.tick(9_000_000, &mut tx), u64::MAX);
        assert_eq!(tx_take(&mut tx), "");
        rs.play(2, 0, 9_000_001, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 0 0\n");

        // Re-upload while playing restarts start_ms = now + delay preserving plays_left
        assert_eq!(
            rs.upload(3, FF_RUMBLE, 10000, 2000, 100, 0, 4000, &mut tx),
            0
        );
        rs.play(3, 2, 4000, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 10000 2000\n");
        assert_eq!(
            rs.upload(3, FF_RUMBLE, 25000, 3000, 100, 25, 4050, &mut tx),
            0
        );
        assert_eq!(tx_take(&mut tx), "rumble 0 0\n");
        assert_eq!(rs.slots[3].plays_left, 2);
        assert_eq!(rs.tick(4075, &mut tx), 4175);
        assert_eq!(tx_take(&mut tx), "rumble 25000 3000\n");

        // Additive saturation + erase + reset
        assert_eq!(
            rs.upload(4, FF_RUMBLE, 50000, 64000, 500, 0, 4100, &mut tx),
            0
        );
        rs.play(4, 1, 4100, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 65535 65535\n");
        assert_eq!(rs.erase(3, 4110, &mut tx), 0);
        assert_eq!(tx_take(&mut tx), "rumble 50000 64000\n");
        rs.reset(&mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 0 0\n");
        rs.reset(&mut tx);
        assert_eq!(tx_take(&mut tx), "");

        // Huge clock jump (10 hours) with length_ms=1, value=1000000 completes in O(1)
        assert_eq!(rs.upload(5, FF_RUMBLE, 15000, 5000, 1, 0, 5000, &mut tx), 0);
        rs.play(5, 1_000_000, 5000, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 15000 5000\n");
        assert_eq!(rs.tick(5000 + 10 * 3600 * 1000, &mut tx), u64::MAX);
        assert!(!rs.slots[5].playing && rs.slots[5].plays_left == 0);
        assert_eq!(tx_take(&mut tx), "rumble 0 0\n");

        // Huge clock jump partial completion (10 hours = 36M periods out of 40M)
        assert_eq!(rs.upload(6, FF_RUMBLE, 12000, 4000, 1, 0, 6000, &mut tx), 0);
        rs.play(6, 40_000_000, 6000, &mut tx);
        assert_eq!(tx_take(&mut tx), "rumble 12000 4000\n");
        let jump10h = 6000 + 10 * 3600 * 1000;
        assert_eq!(rs.tick(jump10h, &mut tx), jump10h + 1);
        assert!(rs.slots[6].playing && rs.slots[6].plays_left == 4_000_000);
        assert_eq!(tx_take(&mut tx), "");
    }

    #[test]
    fn test_protocol_parser() {
        let cmd = parse_line(
            b"create 0003 045e 028e 0114 304,305,318 \
              0:-32768:32767:16:128,16:-1:1:0:0 Microsoft X-Box 360 pad",
        )
        .unwrap();
        match cmd {
            PadCmd::Create {
                bus,
                vid,
                pid,
                ver,
                keys,
                axes,
                name,
            } => {
                assert_eq!((bus, vid, pid, ver), (0x0003, 0x045e, 0x028e, 0x0114));
                assert_eq!(keys, vec![304, 305, 318]);
                assert_eq!(axes.len(), 2);
                assert_eq!(axes[0].min, -32768);
                assert_eq!(axes[1].code, 16);
                assert_eq!(axes[1].max, 1);
                let name_end = name.iter().position(|&b| b == 0).unwrap();
                assert_eq!(&name[..name_end], b"Microsoft X-Box 360 pad");
            }
            other => panic!("unexpected cmd: {other:?}"),
        }

        let cmd = parse_line(b"create 0003 054c 0ce6 8111 - - DualSense").unwrap();
        match cmd {
            PadCmd::Create { keys, axes, .. } => {
                assert!(keys.is_empty() && axes.is_empty());
            }
            other => panic!("unexpected cmd: {other:?}"),
        }

        // Max 4096-byte descriptor (8192 hex chars)
        let mut max_hid = b"hid-create 0003 054c 0ce6 8111 00 ".to_vec();
        max_hid.extend(core::iter::repeat_n(b'a', 8192));
        max_hid.extend_from_slice(b" Sony DualSense");
        assert!(max_hid.len() < MN_PAD_LINE_MAX);
        match parse_line(&max_hid).unwrap() {
            PadCmd::HidCreate { desc, name, .. } => {
                assert_eq!(desc.len(), 4096);
                let name_end = name.iter().position(|&b| b == 0).unwrap();
                assert_eq!(&name[..name_end], b"Sony DualSense");
            }
            other => panic!("unexpected cmd: {other:?}"),
        }

        assert_eq!(parse_line(b"remove"), Some(PadCmd::Remove));
        assert_eq!(
            parse_line(b"ev 1:304:1 3:0:-32768"),
            Some(PadCmd::Ev {
                items: vec![
                    PadEvItem {
                        r#type: EV_KEY,
                        code: 304,
                        value: 1,
                    },
                    PadEvItem {
                        r#type: EV_ABS,
                        code: 0,
                        value: -32768,
                    },
                ],
            })
        );
        assert_eq!(
            parse_line(b"hid-input 0102ff"),
            Some(PadCmd::HidInput {
                data: vec![0x01, 0x02, 0xff],
            })
        );
        assert_eq!(
            parse_line(b"hid-get-reply 42 0 aabb"),
            Some(PadCmd::HidGetReply {
                id: 42,
                err: 0,
                data: vec![0xaa, 0xbb],
            })
        );
        assert_eq!(
            parse_line(b"hid-get-reply 43 5"),
            Some(PadCmd::HidGetReply {
                id: 43,
                err: 5,
                data: Vec::new(),
            })
        );
        assert_eq!(
            parse_line(b"hid-set-reply 99 19"),
            Some(PadCmd::HidSetReply { id: 99, err: 19 })
        );

        let bad: &[&[u8]] = &[
            b"",
            b" ",
            b"unknown arg",
            b"remove extra",
            b"create 0003 045e 028e 0114 304 -",
            b"create 0003 045e 028e 0114 304 - ",
            b"create 000G 045e 028e 0114 - - Pad",
            b"create 00003 045e 028e 0114 - - Pad",
            b"create 0003 045e 028e 0114 304, - Pad",
            b"create 0003 045e 028e 0114 304,,305 - Pad",
            b"create 0003 045e 028e 0114 999 - Pad",
            b"create 0003 045e 028e 0114 - 0:10:-10:0:0 Pad",
            b"create 0003 045e 028e 0114 - 0:0:10:-1:0 Pad",
            b"create 0003 045e 028e 0114 - 0:0:10:0 Pad",
            b"create 0003 045e 028e 0114 - 64:0:10:0:0 Pad",
            b"hid-create 0003 054c 0ce6 8111 00 abc Pad",
            b"hid-create 0003 054c 0ce6 8111 00 01",
            b"hid-create 0003 054c 0ce6 8111 zz 0102 Pad",
            b"ev",
            b"ev 0:0:0",
            b"ev 2:0:1",
            b"ev 21:0:1",
            b"ev 1:304",
            b"ev 1:304:1:2",
            b"ev 1:65536:1",
            b"ev 1:304:3000000000",
            b"hid-input",
            b"hid-input 0",
            b"hid-input 0102 extra",
            b"hid-get-reply 1",
            b"hid-get-reply -1 0 aa",
            b"hid-get-reply 1 0 zzz",
            b"hid-get-reply 1 0 aa extra",
            b"hid-set-reply 1",
            b"hid-set-reply 1 0 extra",
        ];
        for line in bad {
            assert!(
                parse_line(line).is_none(),
                "accepted malformed line: {}",
                String::from_utf8_lossy(line)
            );
        }

        let mut over_hid = b"hid-create 0003 054c 0ce6 8111 00 ".to_vec();
        over_hid.extend(core::iter::repeat_n(b'a', 8194));
        over_hid.extend_from_slice(b" Over");
        assert!(parse_line(&over_hid).is_none());

        assert_eq!(port_basename("/dev/virtio-ports/mn.pad"), "mn.pad");
        assert_eq!(port_basename("/dev/virtio-ports/mn.pad2"), "mn.pad2");
        assert_eq!(port_basename("mn.pad"), "mn.pad");
    }

    #[test]
    fn test_tx_and_clock() {
        let t0 = monotonic_ms();
        let t1 = monotonic_ms();
        assert!(t1 >= t0);

        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` points to 2 valid ints.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `fds[1]` is open.
        let fl = unsafe { libc::fcntl(fds[1], libc::F_GETFL, 0) };
        assert!(fl >= 0);
        // SAFETY: `fds[1]` is open.
        assert_eq!(
            unsafe { libc::fcntl(fds[1], libc::F_SETFL, fl | libc::O_NONBLOCK) },
            0
        );

        let mut tx = Box::new(TxBuf::new());
        assert!(tx.queue_str("hello\n"));
        assert!(tx.queue_str("caps hid\n"));
        assert_eq!(tx.flush(fds[1]), Ok(()));
        assert_eq!(tx.len, 0);
        assert_eq!(tx.off, 0);

        let mut buf = [0u8; 64];
        // SAFETY: `fds[0]` is open and `buf` is 64 bytes.
        let n = unsafe { libc::read(fds[0], buf.as_mut_ptr().cast(), buf.len()) };
        assert_eq!(n, 15);
        assert_eq!(&buf[..15], b"hello\ncaps hid\n");

        // SAFETY: closing pipe descriptors.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
