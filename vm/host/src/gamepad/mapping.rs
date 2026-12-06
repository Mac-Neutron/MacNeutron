// Clean-room MIT GameController -> Linux evdev input mapping and radial deadzone math.

pub const DEADZONE: f32 = 0.08;

pub const KEY_CODES: [u16; 13] = [
    304, // BTN_SOUTH / BTN_A
    305, // BTN_EAST  / BTN_B
    307, // BTN_NORTH / BTN_X
    308, // BTN_WEST  / BTN_Y
    310, // BTN_TL
    311, // BTN_TR
    312, // BTN_TL2
    313, // BTN_TR2
    314, // BTN_SELECT
    315, // BTN_START
    316, // BTN_MODE
    317, // BTN_THUMBL
    318, // BTN_THUMBR
];

pub const ABS_CODES: [u16; 6] = [
    0, // ABS_X
    1, // ABS_Y
    2, // ABS_Z (LT)
    3, // ABS_RX
    4, // ABS_RY
    5, // ABS_RZ (RT)
];

/// Controller uinput profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PadProfile {
    #[default]
    Xbox360 = 0,
    DualSense = 1,
    DualShock4 = 2,
}

/// Canonical logical controller input snapshot (GCController space: +Y is up, triggers 0..1).
#[derive(Debug, Clone, Copy, Default)]
pub struct PadInput {
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
    pub lt: f32,
    pub rt: f32,
    pub dpad_x: f32,
    pub dpad_y: f32,
    pub a: u8,
    pub b: u8,
    pub x: u8,
    pub y: u8,
    pub lb: u8,
    pub rb: u8,
    pub lt_btn: u8,
    pub rt_btn: u8,
    pub options: u8,
    pub menu: u8,
    pub home: u8,
    pub l3: u8,
    pub r3: u8,
}

/// Encoded Linux evdev state snapshot used for diffing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PadEvState {
    /// 0:X, 1:Y, 2:Z(LT), 3:RX, 4:RY, 5:RZ(RT)
    pub abs: [i32; 6],
    /// 16:HAT0X (-1, 0, 1)
    pub hat_x: i32,
    /// 17:HAT0Y (-1, 0, 1)
    pub hat_y: i32,
    /// 304,305,307,308,310,311,312,313,314,315,316,317,318
    pub keys: [u8; 13],
}

#[inline]
fn clampf_range(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

#[inline]
fn scale_axis_s16(v: f32) -> i32 {
    let v = clampf_range(v, -1.0, 1.0);
    let r = (v * 32767.0_f32).round_ties_even();
    if r <= -32768.0 {
        -32768
    } else if r >= 32767.0 {
        32767
    } else {
        r as i32
    }
}

#[inline]
fn scale_trigger_u8(v: f32) -> i32 {
    let v = clampf_range(v, 0.0, 1.0);
    let r = (v * 255.0_f32).round_ties_even();
    if r <= 0.0 {
        0
    } else if r >= 255.0 {
        255
    } else {
        r as i32
    }
}

/// Applies radial deadzone and rescales magnitude linearly into [0, 1].
pub fn apply_radial_deadzone(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let dz = if deadzone < 0.0 { 0.0 } else { deadzone };
    let r = (x * x + y * y).sqrt();
    if r <= dz || dz >= 1.0 || r == 0.0 {
        return (0.0, 0.0);
    }
    let mut norm_r = (r - dz) / (1.0 - dz);
    if norm_r > 1.0 {
        norm_r = 1.0;
    }
    let scale = norm_r / r;
    (
        clampf_range(x * scale, -1.0, 1.0),
        clampf_range(y * scale, -1.0, 1.0),
    )
}

/// Maps a canonical `PadInput` snapshot into Linux evdev state for `profile`.
pub fn map_input(profile: PadProfile, input: &PadInput, deadzone: f32) -> PadEvState {
    let mut out = PadEvState::default();

    let (lx, ly) = apply_radial_deadzone(input.lx, input.ly, deadzone);
    let (rx, ry) = apply_radial_deadzone(input.rx, input.ry, deadzone);

    // GCController +Y is up; Linux evdev ABS_Y / ABS_RY +Y is down.
    out.abs[0] = scale_axis_s16(lx);
    out.abs[1] = scale_axis_s16(-ly);
    out.abs[2] = scale_trigger_u8(input.lt);
    out.abs[3] = scale_axis_s16(rx);
    out.abs[4] = scale_axis_s16(-ry);
    out.abs[5] = scale_trigger_u8(input.rt);

    out.hat_x = if input.dpad_x > 0.5 {
        1
    } else if input.dpad_x < -0.5 {
        -1
    } else {
        0
    };
    // GCController dpad +Y is up; Linux ABS_HAT0Y -1 is up, +1 is down.
    out.hat_y = if input.dpad_y > 0.5 {
        -1
    } else if input.dpad_y < -0.5 {
        1
    } else {
        0
    };

    out.keys[0] = u8::from(input.a != 0);
    out.keys[1] = u8::from(input.b != 0);
    if profile == PadProfile::Xbox360 {
        // xpad.c maps left face button X -> BTN_X (307) and top face button Y -> BTN_Y (308).
        out.keys[2] = u8::from(input.x != 0);
        out.keys[3] = u8::from(input.y != 0);
    } else {
        // hid-sony / hid-playstation maps top Triangle -> BTN_NORTH (307) and left Square -> BTN_WEST (308).
        out.keys[2] = u8::from(input.y != 0);
        out.keys[3] = u8::from(input.x != 0);
    }
    out.keys[4] = u8::from(input.lb != 0);
    out.keys[5] = u8::from(input.rb != 0);
    if profile != PadProfile::Xbox360 {
        out.keys[6] = u8::from(input.lt_btn != 0 || input.lt > 0.1);
        out.keys[7] = u8::from(input.rt_btn != 0 || input.rt > 0.1);
    }
    out.keys[8] = u8::from(input.options != 0);
    out.keys[9] = u8::from(input.menu != 0);
    out.keys[10] = u8::from(input.home != 0);
    out.keys[11] = u8::from(input.l3 != 0);
    out.keys[12] = u8::from(input.r3 != 0);

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mapping_math() {
        let (ox, oy) = apply_radial_deadzone(0.05, 0.05, 0.08);
        assert_eq!(ox, 0.0);
        assert_eq!(oy, 0.0);

        let (ox, oy) = apply_radial_deadzone(0.54, 0.0, 0.08);
        assert!((ox - 0.5).abs() < 1e-4);
        assert!(oy.abs() < 1e-4);

        let (ox, oy) = apply_radial_deadzone(1.0, 1.0, 0.08);
        assert!((ox * ox + oy * oy - 1.0).abs() < 1e-4);

        let input = PadInput {
            lx: 1.0,
            ly: 1.0, // +Y up in GCController -> negative ABS_Y in Linux evdev
            rx: 0.0,
            ry: -1.0, // -Y down in GCController -> positive ABS_RY in Linux evdev
            lt: 1.0,
            rt: 0.5,
            dpad_x: -1.0,
            dpad_y: 1.0, // +Y up -> HAT0Y = -1
            x: 1,
            y: 0,
            ..PadInput::default()
        };

        let ev_xbox = map_input(PadProfile::Xbox360, &input, 0.0);
        let ev_sony = map_input(PadProfile::DualSense, &input, 0.0);

        // Radial deadzone clamps (1,1) onto unit circle (~0.7071).
        assert!(ev_xbox.abs[0] > 23000 && ev_xbox.abs[0] < 23300);
        assert!(ev_xbox.abs[1] < -23000 && ev_xbox.abs[1] > -23300);
        assert_eq!(ev_xbox.abs[2], 255);
        assert_eq!(ev_xbox.abs[4], 32767);
        assert_eq!(ev_xbox.abs[5], 128);
        assert_eq!(ev_xbox.hat_x, -1);
        assert_eq!(ev_xbox.hat_y, -1);

        // Face button X (left): xpad uses 307 (keys[2]=1, keys[3]=0); Sony uses 308 (keys[2]=0, keys[3]=1).
        assert_eq!(ev_xbox.keys[2], 1);
        assert_eq!(ev_xbox.keys[3], 0);
        assert_eq!(ev_sony.keys[2], 0);
        assert_eq!(ev_sony.keys[3], 1);
        assert_eq!(ev_xbox.keys[6], 0);
        assert_eq!(ev_sony.keys[6], 1);
    }
}
