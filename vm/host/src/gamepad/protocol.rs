// Clean-room MIT virtio-console gamepad line protocol encoders and decoders.

use std::fmt::Write;

use super::hid::HidReportType;
use super::mapping::{PadEvState, PadProfile, ABS_CODES, KEY_CODES};

pub const HID_MAX_DESC: usize = 4096;
pub const HID_MAX_REP: usize = 4096;

const STD_AXES: &str = "0:-32768:32767:16:128,1:-32768:32767:16:128,2:0:255:0:0,\
                        3:-32768:32767:16:128,4:-32768:32767:16:128,5:0:255:0:0,\
                        16:-1:1:0:0,17:-1:1:0:0";

pub fn encode_create(profile: PadProfile) -> String {
    let bus = 0x0003u16;
    let (vid, pid, ver, keys, name) = match profile {
        PadProfile::Xbox360 => (
            0x045eu16,
            0x028eu16,
            0x0114u16,
            "304,305,307,308,310,311,314,315,316,317,318",
            "Microsoft X-Box 360 pad",
        ),
        PadProfile::DualSense => (
            0x054cu16,
            0x0ce6u16,
            0x8111u16,
            "304,305,307,308,310,311,312,313,314,315,316,317,318",
            "Sony Interactive Entertainment DualSense Wireless Controller",
        ),
        PadProfile::DualShock4 => (
            0x054cu16,
            0x09ccu16,
            0x8111u16,
            "304,305,307,308,310,311,312,313,314,315,316,317,318",
            "Sony Interactive Entertainment Wireless Controller",
        ),
    };
    format!(
        "create {:04x} {:04x} {:04x} {:04x} {} {} {}\n",
        bus, vid, pid, ver, keys, STD_AXES, name
    )
}

pub fn encode_ev_diff(profile: PadProfile, prev: &PadEvState, next: &PadEvState) -> Option<String> {
    let mut out = String::new();
    let mut any = false;

    let mut push_tok = |kind: u16, code: u16, val: i32| {
        if !any {
            out.push_str("ev ");
            any = true;
        } else {
            out.push(' ');
        }
        let _ = write!(out, "{}:{}:{}", kind, code, val);
    };

    for (i, &code) in KEY_CODES.iter().enumerate() {
        if profile == PadProfile::Xbox360 && (i == 6 || i == 7) {
            continue;
        }
        if prev.keys[i] != next.keys[i] {
            push_tok(1, code, i32::from(next.keys[i]));
        }
    }
    for (i, &code) in ABS_CODES.iter().enumerate() {
        if prev.abs[i] != next.abs[i] {
            push_tok(3, code, next.abs[i]);
        }
    }
    if prev.hat_x != next.hat_x {
        push_tok(3, 16, next.hat_x);
    }
    if prev.hat_y != next.hat_y {
        push_tok(3, 17, next.hat_y);
    }

    if !any {
        return None;
    }
    out.push('\n');
    Some(out)
}

pub fn encode_remove() -> &'static str {
    "remove\n"
}

fn push_hex(out: &mut String, data: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(data.len() * 2);
    for &b in data {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

pub fn encode_hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    push_hex(&mut out, data);
    out
}

#[allow(clippy::too_many_arguments)]
pub fn encode_hid_create(
    bus: u16,
    vid: u16,
    pid: u16,
    ver: u16,
    country: u8,
    desc: &[u8],
    name: &str,
) -> Option<String> {
    if desc.is_empty() || desc.len() > HID_MAX_DESC {
        return None;
    }
    let src_name = if name.is_empty() { "HID Gamepad" } else { name };
    let mut safe_name = String::with_capacity(src_name.len().min(127));
    for ch in src_name.chars() {
        let mapped = if ch == '\n' || ch == '\r' { ' ' } else { ch };
        if safe_name.len() + mapped.len_utf8() > 127 {
            break;
        }
        safe_name.push(mapped);
    }

    let mut out = String::with_capacity(32 + desc.len() * 2 + safe_name.len() + 2);
    let _ = write!(
        out,
        "hid-create {:04x} {:04x} {:04x} {:04x} {:02x} ",
        bus, vid, pid, ver, country
    );
    push_hex(&mut out, desc);
    out.push(' ');
    out.push_str(&safe_name);
    out.push('\n');
    Some(out)
}

pub fn encode_hid_input(report: &[u8]) -> Option<String> {
    if report.is_empty() || report.len() > HID_MAX_REP {
        return None;
    }
    let mut out = String::with_capacity(11 + report.len() * 2);
    out.push_str("hid-input ");
    push_hex(&mut out, report);
    out.push('\n');
    Some(out)
}

pub fn encode_hid_get_reply(req_id: u32, err: u16, data: Option<&[u8]>) -> Option<String> {
    if err == 0 {
        if let Some(bytes) = data {
            if !bytes.is_empty() {
                if bytes.len() > HID_MAX_REP {
                    return None;
                }
                let mut out = String::with_capacity(24 + bytes.len() * 2);
                let _ = write!(out, "hid-get-reply {} 0 ", req_id);
                push_hex(&mut out, bytes);
                out.push('\n');
                return Some(out);
            }
        }
    }
    Some(format!("hid-get-reply {} {}\n", req_id, err))
}

pub fn encode_hid_set_reply(req_id: u32, err: u16) -> String {
    format!("hid-set-reply {} {}\n", req_id, err)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestCommand {
    Hello,
    CapsHid,
    Rumble {
        strong: u16,
        weak: u16,
    },
    HidOutput {
        rtype: HidReportType,
        data: Vec<u8>,
    },
    HidGet {
        req_id: u32,
        rtype: HidReportType,
        rnum: u8,
    },
    HidGetInvalid {
        req_id: u32,
    },
    HidSet {
        req_id: u32,
        rtype: HidReportType,
        data: Vec<u8>,
    },
    HidSetInvalid {
        req_id: u32,
    },
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn parse_hex(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) || bytes.len() / 2 > HID_MAX_REP {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (chunks, _) = bytes.as_chunks::<2>();
    for &[c0, c1] in chunks {
        let hi = hex_nibble(c0)?;
        let lo = hex_nibble(c1)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn parse_report_type(s: &str) -> Option<HidReportType> {
    match s {
        "feature" => Some(HidReportType::Feature),
        "output" => Some(HidReportType::Output),
        "input" => Some(HidReportType::Input),
        _ => None,
    }
}

fn parse_u32_strict(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_rumble_arg(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v = s.parse::<u64>().unwrap_or(u64::MAX);
    Some(if v > 65535 { 65535 } else { v as u16 })
}

/// Parses one guest->host protocol line (without trailing `\n`; trims trailing `\r`).
pub fn parse_guest_line(raw: &str) -> Option<GuestCommand> {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    if line.is_empty() {
        return None;
    }
    if line == "hello" {
        return Some(GuestCommand::Hello);
    }
    if line == "caps hid" {
        return Some(GuestCommand::CapsHid);
    }
    if let Some(rest) = line.strip_prefix("rumble ") {
        let (s_str, w_str) = rest.split_once(' ')?;
        let strong = parse_rumble_arg(s_str)?;
        let weak = parse_rumble_arg(w_str)?;
        return Some(GuestCommand::Rumble { strong, weak });
    }
    if let Some(rest) = line.strip_prefix("hid-output ") {
        let (type_str, hex_str) = rest.split_once(' ')?;
        let rtype = parse_report_type(type_str)?;
        let data = parse_hex(hex_str)?;
        return Some(GuestCommand::HidOutput { rtype, data });
    }
    if let Some(rest) = line.strip_prefix("hid-get ") {
        let (id_str, after_id) = rest.split_once(' ')?;
        let (type_str, rnum_str) = after_id.split_once(' ')?;
        let req_id = parse_u32_strict(id_str)?;
        let Some(rtype) = parse_report_type(type_str) else {
            return Some(GuestCommand::HidGetInvalid { req_id });
        };
        let Some(rnum_u32) = parse_u32_strict(rnum_str) else {
            return Some(GuestCommand::HidGetInvalid { req_id });
        };
        let Ok(rnum) = u8::try_from(rnum_u32) else {
            return Some(GuestCommand::HidGetInvalid { req_id });
        };
        return Some(GuestCommand::HidGet {
            req_id,
            rtype,
            rnum,
        });
    }
    if let Some(rest) = line.strip_prefix("hid-set ") {
        let (id_str, after_id) = rest.split_once(' ')?;
        let (type_str, hex_str) = after_id.split_once(' ')?;
        let req_id = parse_u32_strict(id_str)?;
        let Some(rtype) = parse_report_type(type_str) else {
            return Some(GuestCommand::HidSetInvalid { req_id });
        };
        let Some(data) = parse_hex(hex_str) else {
            return Some(GuestCommand::HidSetInvalid { req_id });
        };
        return Some(GuestCommand::HidSet {
            req_id,
            rtype,
            data,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_line_encoders() {
        let s = encode_create(PadProfile::Xbox360);
        assert!(s.starts_with(
            "create 0003 045e 028e 0114 304,305,307,308,310,311,314,315,316,317,318 "
        ));
        assert!(s.ends_with(" Microsoft X-Box 360 pad\n"));

        let s = encode_create(PadProfile::DualSense);
        assert!(s.starts_with(
            "create 0003 054c 0ce6 8111 304,305,307,308,310,311,312,313,314,315,316,317,318 "
        ));
        assert!(s.ends_with(" Sony Interactive Entertainment DualSense Wireless Controller\n"));

        let s = encode_create(PadProfile::DualShock4);
        assert!(s.starts_with("create 0003 054c 09cc 8111 "));
        assert!(s.ends_with(" Sony Interactive Entertainment Wireless Controller\n"));

        let s0 = PadEvState::default();
        let mut s1 = s0;
        assert!(encode_ev_diff(PadProfile::Xbox360, &s0, &s1).is_none());

        s1.keys[0] = 1; // 304
        s1.keys[6] = 1; // 312 (ignored on Xbox 360)
        s1.abs[0] = 16384;
        s1.hat_y = -1;
        assert_eq!(
            encode_ev_diff(PadProfile::Xbox360, &s0, &s1).as_deref(),
            Some("ev 1:304:1 3:0:16384 3:17:-1\n")
        );
        assert_eq!(
            encode_ev_diff(PadProfile::DualSense, &s0, &s1).as_deref(),
            Some("ev 1:304:1 1:312:1 3:0:16384 3:17:-1\n")
        );

        assert_eq!(encode_remove(), "remove\n");

        let desc = [0x05u8, 0x01, 0x09, 0x05];
        assert_eq!(
            encode_hid_create(0x0003, 0x054c, 0x0ce6, 0x0100, 0x21, &desc, "Pad\nTest").as_deref(),
            Some("hid-create 0003 054c 0ce6 0100 21 05010905 Pad Test\n")
        );
        assert!(encode_hid_create(0x0003, 1, 2, 3, 0, &[], "x").is_none());

        let rep = [0x01u8, 0xab, 0xcd];
        assert_eq!(
            encode_hid_input(&rep).as_deref(),
            Some("hid-input 01abcd\n")
        );
        assert_eq!(
            encode_hid_get_reply(7, 0, Some(&rep)).as_deref(),
            Some("hid-get-reply 7 0 01abcd\n")
        );
        assert_eq!(
            encode_hid_get_reply(7, 5, None).as_deref(),
            Some("hid-get-reply 7 5\n")
        );
        assert_eq!(encode_hid_set_reply(9, 19), "hid-set-reply 9 19\n");
    }

    #[test]
    fn test_guest_line_parser() {
        assert_eq!(parse_guest_line("hello\r"), Some(GuestCommand::Hello));
        assert_eq!(parse_guest_line("caps hid"), Some(GuestCommand::CapsHid));
        assert_eq!(
            parse_guest_line("rumble 49152 999999"),
            Some(GuestCommand::Rumble {
                strong: 49152,
                weak: 65535
            })
        );
        assert_eq!(
            parse_guest_line("hid-get 78 invalid 999"),
            Some(GuestCommand::HidGetInvalid { req_id: 78 })
        );
        assert_eq!(
            parse_guest_line("hid-set 12 feature badhex"),
            Some(GuestCommand::HidSetInvalid { req_id: 12 })
        );
        assert_eq!(parse_guest_line("malformed_ignored_line"), None);
    }
}
