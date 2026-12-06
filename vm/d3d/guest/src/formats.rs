//! D3D11/D3D10 resource descriptions and subresource byte sizing (`formats.h`).

use core::mem::{offset_of, size_of};

pub const D3D11_RESOURCE_DIMENSION_BUFFER: i32 = 1;
pub const D3D11_RESOURCE_DIMENSION_TEXTURE1D: i32 = 2;
pub const D3D11_RESOURCE_DIMENSION_TEXTURE2D: i32 = 3;
pub const D3D11_RESOURCE_DIMENSION_TEXTURE3D: i32 = 4;
pub const D3D11_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION: u32 = 2048;

const DXGI_FORMAT_UNKNOWN: u32 = 0;
const DXGI_FORMAT_R32G32B32A32_TYPELESS: u32 = 1;
const DXGI_FORMAT_R32G32B32A32_SINT: u32 = 4;
const DXGI_FORMAT_R32G32B32_TYPELESS: u32 = 5;
const DXGI_FORMAT_R32G32B32_SINT: u32 = 8;
const DXGI_FORMAT_R16G16B16A16_TYPELESS: u32 = 9;
const DXGI_FORMAT_X32_TYPELESS_G8X24_UINT: u32 = 22;
const DXGI_FORMAT_R8G8_TYPELESS: u32 = 48;
const DXGI_FORMAT_R16_SINT: u32 = 59;
const DXGI_FORMAT_R8_TYPELESS: u32 = 60;
const DXGI_FORMAT_A8_UNORM: u32 = 65;
const DXGI_FORMAT_R1_UNORM: u32 = 66;
const DXGI_FORMAT_R8G8_B8G8_UNORM: u32 = 68;
const DXGI_FORMAT_G8R8_G8B8_UNORM: u32 = 69;
const DXGI_FORMAT_BC1_TYPELESS: u32 = 70;
const DXGI_FORMAT_BC1_UNORM_SRGB: u32 = 72;
const DXGI_FORMAT_BC2_TYPELESS: u32 = 73;
const DXGI_FORMAT_BC3_UNORM_SRGB: u32 = 78;
const DXGI_FORMAT_BC4_TYPELESS: u32 = 79;
const DXGI_FORMAT_BC4_SNORM: u32 = 81;
const DXGI_FORMAT_BC5_TYPELESS: u32 = 82;
const DXGI_FORMAT_BC5_SNORM: u32 = 84;
const DXGI_FORMAT_B5G6R5_UNORM: u32 = 85;
const DXGI_FORMAT_B5G5R5A1_UNORM: u32 = 86;
const DXGI_FORMAT_BC6H_TYPELESS: u32 = 94;
const DXGI_FORMAT_BC7_UNORM_SRGB: u32 = 99;
const DXGI_FORMAT_Y416: u32 = 102;
const DXGI_FORMAT_YUY2: u32 = 107;
const DXGI_FORMAT_Y210: u32 = 108;
const DXGI_FORMAT_Y216: u32 = 109;
const DXGI_FORMAT_AI44: u32 = 111;
const DXGI_FORMAT_P8: u32 = 113;
const DXGI_FORMAT_A8P8: u32 = 114;
const DXGI_FORMAT_B4G4R4A4_UNORM: u32 = 115;
const DXGI_FORMAT_A4B4G4R4_UNORM: u32 = 191;

/// Texel block dimensions and byte size for a `DXGI_FORMAT`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MnFormat {
    pub block_w: u8,
    pub block_h: u8,
    pub bytes: u8,
}

/// Resource description extracted from D3D11/D3D10 creation descriptors.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MnRes {
    pub dim: i32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    pub array: u32,
}

/// C-ABI equivalent of Win32 `D3D11_BOX`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct D3d11Box {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

const _: () = {
    assert!(size_of::<MnFormat>() == 3);
    assert!(size_of::<MnRes>() == 28);
    assert!(offset_of!(MnRes, array) == 24);
    assert!(size_of::<D3d11Box>() == 24);
};

#[inline]
const fn max_u32(a: u32, b: u32) -> u32 {
    if a > b {
        a
    } else {
        b
    }
}

#[inline]
const fn mip_dim(val: u32, mip: u32) -> u32 {
    if mip >= 32 {
        1
    } else {
        max_u32(val >> mip, 1)
    }
}

/// Returns block dimensions and byte count for a numeric `DXGI_FORMAT` value.
#[must_use]
pub const fn format_of(format: u32) -> MnFormat {
    match format {
        DXGI_FORMAT_UNKNOWN => MnFormat {
            block_w: 1,
            block_h: 1,
            bytes: 0,
        },
        DXGI_FORMAT_R32G32B32A32_TYPELESS..=DXGI_FORMAT_R32G32B32A32_SINT => MnFormat {
            block_w: 1,
            block_h: 1,
            bytes: 16,
        },
        DXGI_FORMAT_R32G32B32_TYPELESS..=DXGI_FORMAT_R32G32B32_SINT => MnFormat {
            block_w: 1,
            block_h: 1,
            bytes: 12,
        },
        DXGI_FORMAT_R16G16B16A16_TYPELESS..=DXGI_FORMAT_X32_TYPELESS_G8X24_UINT
        | DXGI_FORMAT_Y416 => MnFormat {
            block_w: 1,
            block_h: 1,
            bytes: 8,
        },
        DXGI_FORMAT_Y210 | DXGI_FORMAT_Y216 => MnFormat {
            block_w: 2,
            block_h: 1,
            bytes: 8,
        },
        DXGI_FORMAT_R8G8_TYPELESS..=DXGI_FORMAT_R16_SINT
        | DXGI_FORMAT_B5G6R5_UNORM
        | DXGI_FORMAT_B5G5R5A1_UNORM
        | DXGI_FORMAT_A8P8
        | DXGI_FORMAT_B4G4R4A4_UNORM
        | DXGI_FORMAT_A4B4G4R4_UNORM => MnFormat {
            block_w: 1,
            block_h: 1,
            bytes: 2,
        },
        DXGI_FORMAT_R8_TYPELESS..=DXGI_FORMAT_A8_UNORM | DXGI_FORMAT_AI44..=DXGI_FORMAT_P8 => {
            MnFormat {
                block_w: 1,
                block_h: 1,
                bytes: 1,
            }
        }
        DXGI_FORMAT_R1_UNORM => MnFormat {
            block_w: 8,
            block_h: 1,
            bytes: 1,
        },
        DXGI_FORMAT_R8G8_B8G8_UNORM | DXGI_FORMAT_G8R8_G8B8_UNORM | DXGI_FORMAT_YUY2 => MnFormat {
            block_w: 2,
            block_h: 1,
            bytes: 4,
        },
        DXGI_FORMAT_BC1_TYPELESS..=DXGI_FORMAT_BC1_UNORM_SRGB
        | DXGI_FORMAT_BC4_TYPELESS..=DXGI_FORMAT_BC4_SNORM => MnFormat {
            block_w: 4,
            block_h: 4,
            bytes: 8,
        },
        DXGI_FORMAT_BC2_TYPELESS..=DXGI_FORMAT_BC3_UNORM_SRGB
        | DXGI_FORMAT_BC5_TYPELESS..=DXGI_FORMAT_BC5_SNORM
        | DXGI_FORMAT_BC6H_TYPELESS..=DXGI_FORMAT_BC7_UNORM_SRGB => MnFormat {
            block_w: 4,
            block_h: 4,
            bytes: 16,
        },
        // Planar video formats count their first plane only; default uncompressed is 4 B/texel.
        _ => MnFormat {
            block_w: 1,
            block_h: 1,
            bytes: 4,
        },
    }
}

/// Normalizes a resource description, computing full mip chain length when `mips == 0`.
#[must_use]
pub const fn res_of(
    dim: i32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mips: u32,
    array: u32,
) -> MnRes {
    let h = if height != 0 { height } else { 1 };
    let d = if depth != 0 { depth } else { 1 };
    let arr = if array != 0 { array } else { 1 };
    let resolved_mips = if mips == 0 {
        let longest = max_u32(max_u32(width, h), d);
        if longest == 0 {
            1
        } else {
            32 - longest.leading_zeros()
        }
    } else {
        mips
    };
    MnRes {
        dim,
        format,
        width,
        height: h,
        depth: d,
        mips: resolved_mips,
        array: arr,
    }
}

/// Returns `true` if `r` has a valid mip count and array size for D3D11 initial data.
#[must_use]
pub const fn described_ok(r: &MnRes) -> bool {
    if r.dim == D3D11_RESOURCE_DIMENSION_BUFFER {
        return true;
    }
    let mut longest = max_u32(r.width, r.height);
    if r.dim == D3D11_RESOURCE_DIMENSION_TEXTURE3D {
        longest = max_u32(longest, r.depth);
    }
    let chain = if longest == 0 {
        0
    } else {
        32 - longest.leading_zeros()
    };
    r.mips <= chain && r.array <= D3D11_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION
}

/// Returns the total subresource count of `r`.
#[must_use]
pub const fn subresources(r: &MnRes) -> u32 {
    if r.dim == D3D11_RESOURCE_DIMENSION_BUFFER {
        1
    } else if r.dim == D3D11_RESOURCE_DIMENSION_TEXTURE3D {
        r.mips
    } else {
        r.mips.saturating_mul(r.array)
    }
}

fn subresource_bytes_checked(
    r: &MnRes,
    sub: u32,
    box_opt: Option<&D3d11Box>,
    pitch: u32,
    slice: u32,
) -> Option<u64> {
    if r.dim == D3D11_RESOURCE_DIMENSION_BUFFER {
        return Some(match box_opt {
            Some(b) => u64::from(b.right.saturating_sub(b.left)),
            None => u64::from(r.width),
        });
    }
    let mip = sub % r.mips.max(1);
    let mut w = u64::from(mip_dim(r.width, mip));
    let mut h = u64::from(mip_dim(r.height, mip));
    let mut d = u64::from(mip_dim(r.depth, mip));
    if r.dim == D3D11_RESOURCE_DIMENSION_TEXTURE1D {
        h = 1;
        d = 1;
    }
    if r.dim != D3D11_RESOURCE_DIMENSION_TEXTURE3D {
        d = 1;
    }
    if let Some(b) = box_opt {
        w = u64::from(b.right.saturating_sub(b.left));
        h = u64::from(b.bottom.saturating_sub(b.top));
        d = u64::from(b.back.saturating_sub(b.front));
    }
    let f = format_of(r.format);
    if w == 0 || h == 0 || d == 0 || f.bytes == 0 {
        return Some(0);
    }
    let bw = u64::from(f.block_w.max(1));
    let bh = u64::from(f.block_h.max(1));
    let rows = h.checked_add(bh - 1)? / bh;
    let row = (w.checked_add(bw - 1)? / bw).checked_mul(u64::from(f.bytes))?;
    let slice_bytes = (d - 1).checked_mul(u64::from(slice))?;
    let row_bytes = (rows - 1).checked_mul(u64::from(pitch))?;
    slice_bytes.checked_add(row_bytes)?.checked_add(row)
}

/// Returns the byte span DXMT reads for subresource `sub` (or `box_opt`) with `pitch` and `slice`.
#[must_use]
pub fn subresource_bytes(
    r: &MnRes,
    sub: u32,
    box_opt: Option<&D3d11Box>,
    pitch: u32,
    slice: u32,
) -> u64 {
    subresource_bytes_checked(r, sub, box_opt, pitch, slice).unwrap_or(u64::MAX)
}

/// Validates that `sub` exists, `box_opt` lies within the mip, and `len` covers all read bytes.
#[must_use]
pub fn data_fits(
    r: &MnRes,
    sub: u32,
    box_opt: Option<&D3d11Box>,
    pitch: u32,
    slice: u32,
    len: u64,
) -> bool {
    if r.dim == 0 || sub >= subresources(r) {
        return false;
    }
    if let Some(b) = box_opt {
        let mip = if r.dim == D3D11_RESOURCE_DIMENSION_BUFFER {
            0
        } else {
            sub % r.mips.max(1)
        };
        let w = mip_dim(r.width, mip);
        let (h, d) = if r.dim == D3D11_RESOURCE_DIMENSION_BUFFER {
            (1, 1)
        } else {
            (mip_dim(r.height, mip), mip_dim(r.depth, mip))
        };
        if b.left > b.right
            || b.top > b.bottom
            || b.front > b.back
            || b.right > w
            || b.bottom > h
            || b.back > d
        {
            return false;
        }
    }
    subresource_bytes_checked(r, sub, box_opt, pitch, slice).is_some_and(|needed| needed <= len)
}

/// C ABI wrapper for [`format_of`].
///
/// # Safety
/// If `out` is non-null, it must be aligned and writable for `MnFormat`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_format_of_c(format: u32, out: *mut MnFormat) {
    // SAFETY: [Category 3/6 — Dereference] Caller guarantees `out` is valid for writes if non-null.
    if let Some(dst) = unsafe { out.as_mut() } {
        *dst = format_of(format);
    }
}

/// C ABI wrapper for [`res_of`].
///
/// # Safety
/// If `out` is non-null, it must be aligned and writable for `MnRes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_res_of_c(
    dim: i32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mips: u32,
    array: u32,
    out: *mut MnRes,
) {
    // SAFETY: [Category 3/6 — Dereference] Caller guarantees `out` is valid for writes if non-null.
    if let Some(dst) = unsafe { out.as_mut() } {
        *dst = res_of(dim, format, width, height, depth, mips, array);
    }
}

/// C ABI wrapper for [`described_ok`].
///
/// # Safety
/// If `r` is non-null, it must point to a valid initialized `MnRes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_described_ok_c(r: *const MnRes) -> u8 {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `r` points to an initialized `MnRes` if non-null.
    let Some(res) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    u8::from(described_ok(res))
}

/// C ABI wrapper for [`subresources`].
///
/// # Safety
/// If `r` is non-null, it must point to a valid initialized `MnRes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_subresources_c(r: *const MnRes) -> u32 {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `r` points to an initialized `MnRes` if non-null.
    let Some(res) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    subresources(res)
}

/// C ABI wrapper for [`subresource_bytes`].
///
/// # Safety
/// If `r` is non-null, it must point to an initialized `MnRes`. If `box_ptr` is non-null, it must
/// point to an initialized `D3d11Box`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_subresource_bytes_c(
    r: *const MnRes,
    sub: u32,
    box_ptr: *const D3d11Box,
    pitch: u32,
    slice: u32,
) -> u64 {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `r` points to an initialized `MnRes` if non-null.
    let Some(res) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `box_ptr` points to an initialized `D3d11Box` if non-null.
    let box_opt = unsafe { box_ptr.as_ref() };
    subresource_bytes(res, sub, box_opt, pitch, slice)
}

/// C ABI wrapper for [`data_fits`].
///
/// # Safety
/// If `r` is non-null, it must point to an initialized `MnRes`. If `box_ptr` is non-null, it must
/// point to an initialized `D3d11Box`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_data_fits_c(
    r: *const MnRes,
    sub: u32,
    box_ptr: *const D3d11Box,
    pitch: u32,
    slice: u32,
    len: u64,
) -> u8 {
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `r` points to an initialized `MnRes` if non-null.
    let Some(res) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    // SAFETY: [Category 3/4 — Dereference] Caller guarantees `box_ptr` points to an initialized `D3d11Box` if non-null.
    let box_opt = unsafe { box_ptr.as_ref() };
    u8::from(data_fits(res, sub, box_opt, pitch, slice, len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ptr;

    const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
    const DXGI_FORMAT_R32G32B32_FLOAT: u32 = 6;
    const DXGI_FORMAT_R8_UNORM: u32 = 61;
    const DXGI_FORMAT_BC7_UNORM: u32 = 98;

    const fn calc_subresource(mip_slice: u32, array_slice: u32, mip_levels: u32) -> u32 {
        mip_slice + array_slice * mip_levels
    }

    #[test]
    fn subresource_bytes_matches_formats_test_cpp() {
        let tex3d = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE3D,
            DXGI_FORMAT_R8_UNORM,
            16,
            16,
            8,
            1,
            1,
        );
        let box3 = D3d11Box {
            left: 2,
            top: 2,
            front: 1,
            right: 10,
            bottom: 10,
            back: 5,
        };
        assert_eq!(
            subresource_bytes(&tex3d, 0, Some(&box3), 12, 116),
            3 * 116 + 7 * 12 + 8
        );

        let arr = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            32,
            32,
            1,
            6,
            3,
        );
        assert_eq!(subresources(&arr), 18);
        assert_eq!(
            subresource_bytes(&arr, calc_subresource(3, 1, 6), None, 16, 0),
            3 * 16 + 16
        );

        let bc7 = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_BC7_UNORM,
            8,
            8,
            1,
            4,
            1,
        );
        let tail = D3d11Box {
            left: 0,
            top: 0,
            front: 0,
            right: 2,
            bottom: 2,
            back: 1,
        };
        assert_eq!(subresource_bytes(&bc7, 2, Some(&tail), 16, 0), 16);
        assert_eq!(subresource_bytes(&bc7, 0, None, 32, 0), 32 + 32);

        let wide = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R32G32B32_FLOAT,
            16,
            4,
            1,
            1,
            1,
        );
        assert_eq!(subresource_bytes(&wide, 0, None, 200, 0), 3 * 200 + 16 * 12);

        let chain = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            256,
            256,
            1,
            0,
            1,
        );
        assert_eq!(chain.mips, 9);

        let line = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE1D,
            DXGI_FORMAT_R8_UNORM,
            64,
            1,
            1,
            0,
            2,
        );
        assert_eq!(line.mips, 7);
        assert_eq!(subresources(&line), 14);
        assert_eq!(subresource_bytes(&line, 6, None, 0, 0), 1);

        let buf = res_of(
            D3D11_RESOURCE_DIMENSION_BUFFER,
            DXGI_FORMAT_UNKNOWN,
            512,
            1,
            1,
            1,
            1,
        );
        let bbox = D3d11Box {
            left: 100,
            top: 0,
            front: 0,
            right: 300,
            bottom: 1,
            back: 1,
        };
        assert_eq!(subresource_bytes(&buf, 0, None, 0, 0), 512);
        assert_eq!(subresource_bytes(&buf, 0, Some(&bbox), 0, 0), 200);
    }

    #[test]
    fn format_table_and_described_ok_match_formats_test_cpp() {
        assert_eq!(format_of(191).bytes, 2);
        assert_eq!(
            format_of(DXGI_FORMAT_UNKNOWN),
            MnFormat {
                block_w: 1,
                block_h: 1,
                bytes: 0
            }
        );
        assert_eq!(
            format_of(DXGI_FORMAT_R1_UNORM),
            MnFormat {
                block_w: 8,
                block_h: 1,
                bytes: 1
            }
        );
        assert_eq!(
            format_of(DXGI_FORMAT_Y210),
            MnFormat {
                block_w: 2,
                block_h: 1,
                bytes: 8
            }
        );
        assert_eq!(
            format_of(DXGI_FORMAT_Y416),
            MnFormat {
                block_w: 1,
                block_h: 1,
                bytes: 8
            }
        );
        assert_eq!(
            format_of(DXGI_FORMAT_BC1_TYPELESS),
            MnFormat {
                block_w: 4,
                block_h: 4,
                bytes: 8
            }
        );
        assert_eq!(
            format_of(DXGI_FORMAT_YUY2),
            MnFormat {
                block_w: 2,
                block_h: 1,
                bytes: 4
            }
        );

        assert!(described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R8_UNORM,
            256,
            256,
            1,
            9,
            1
        )));
        assert!(!described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R8_UNORM,
            256,
            256,
            1,
            10,
            1
        )));
        assert!(!described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R8_UNORM,
            16,
            16,
            1,
            u32::MAX,
            1
        )));
        assert!(described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE1D,
            DXGI_FORMAT_R8_UNORM,
            64,
            1,
            1,
            1,
            2048
        )));
        assert!(!described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE1D,
            DXGI_FORMAT_R8_UNORM,
            64,
            1,
            1,
            1,
            2049
        )));
        assert!(described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE3D,
            DXGI_FORMAT_R8_UNORM,
            8,
            8,
            64,
            7,
            1
        )));
        assert!(described_ok(&res_of(
            D3D11_RESOURCE_DIMENSION_BUFFER,
            DXGI_FORMAT_UNKNOWN,
            512,
            1,
            1,
            1,
            1
        )));
    }

    #[test]
    fn data_fits_validates_bounds_and_byte_lengths() {
        let tex = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE2D,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            16,
            16,
            1,
            5,
            2,
        );
        // Mip 1 is 8x8 -> 7 * 32 + 8 * 4 = 256 bytes.
        assert!(data_fits(&tex, 1, None, 32, 0, 256));
        assert!(!data_fits(&tex, 1, None, 32, 0, 255));
        assert!(!data_fits(&tex, 10, None, 32, 0, 4096));

        let uninit_res = MnRes::default();
        assert!(!data_fits(&uninit_res, 0, None, 0, 0, 1024));

        let valid_box = D3d11Box {
            left: 2,
            top: 2,
            front: 0,
            right: 6,
            bottom: 6,
            back: 1,
        };
        assert!(data_fits(&tex, 1, Some(&valid_box), 16, 0, 3 * 16 + 16));
        assert!(!data_fits(&tex, 1, Some(&valid_box), 16, 0, 3 * 16 + 15));

        let oob_right = D3d11Box {
            right: 9,
            ..valid_box
        };
        assert!(!data_fits(&tex, 1, Some(&oob_right), 16, 0, 4096));

        let inverted = D3d11Box {
            left: 5,
            right: 4,
            ..valid_box
        };
        assert!(!data_fits(&tex, 1, Some(&inverted), 16, 0, 4096));

        let buf = res_of(
            D3D11_RESOURCE_DIMENSION_BUFFER,
            DXGI_FORMAT_UNKNOWN,
            64,
            1,
            1,
            1,
            1,
        );
        let ok_buf_box = D3d11Box {
            left: 16,
            top: 0,
            front: 0,
            right: 64,
            bottom: 1,
            back: 1,
        };
        assert!(data_fits(&buf, 0, Some(&ok_buf_box), 0, 0, 48));
        assert!(!data_fits(&buf, 0, Some(&ok_buf_box), 0, 0, 47));
        let oob_buf_box = D3d11Box {
            right: 65,
            ..ok_buf_box
        };
        assert!(!data_fits(&buf, 0, Some(&oob_buf_box), 0, 0, 4096));

        // Overflowing pitch/slice must be rejected, never wrap.
        assert!(!data_fits(&tex, 0, None, u32::MAX, u32::MAX, 1024));
        let tex3d = res_of(
            D3D11_RESOURCE_DIMENSION_TEXTURE3D,
            DXGI_FORMAT_R8_UNORM,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            1,
            1,
        );
        assert!(!data_fits(
            &tex3d,
            0,
            None,
            u32::MAX,
            u32::MAX,
            u64::MAX - 1
        ));
    }

    #[test]
    fn ffi_c_abi_handles_nulls_and_roundtrips() {
        unsafe {
            mn_format_of_c(191, ptr::null_mut());
            mn_res_of_c(3, 28, 16, 16, 1, 1, 1, ptr::null_mut());
            assert_eq!(mn_described_ok_c(ptr::null()), 0);
            assert_eq!(mn_subresources_c(ptr::null()), 0);
            assert_eq!(mn_subresource_bytes_c(ptr::null(), 0, ptr::null(), 0, 0), 0);
            assert_eq!(mn_data_fits_c(ptr::null(), 0, ptr::null(), 0, 0, 0), 0);

            let mut fmt = MnFormat::default();
            mn_format_of_c(DXGI_FORMAT_BC7_UNORM, &raw mut fmt);
            assert_eq!(
                fmt,
                MnFormat {
                    block_w: 4,
                    block_h: 4,
                    bytes: 16
                }
            );

            let mut res = MnRes::default();
            mn_res_of_c(
                D3D11_RESOURCE_DIMENSION_TEXTURE2D,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                16,
                16,
                1,
                0,
                2,
                &raw mut res,
            );
            assert_eq!(res.mips, 5);
            assert_eq!(mn_described_ok_c(&raw const res), 1);
            assert_eq!(mn_subresources_c(&raw const res), 10);
            assert_eq!(
                mn_subresource_bytes_c(&raw const res, 0, ptr::null(), 64, 0),
                15 * 64 + 64
            );
            assert_eq!(
                mn_data_fits_c(&raw const res, 0, ptr::null(), 64, 0, 1024),
                1
            );
            assert_eq!(
                mn_data_fits_c(&raw const res, 0, ptr::null(), 64, 0, 1023),
                0
            );
        }
    }
}
