// A D3D11 or D3D10 resource as its creation described it, and the bytes of a subresource's data in it (M4 Task 4): what
// initial data and UpdateSubresource carry, which the forwarding sizes itself (the API passes only pointers and pitches).
#pragma once
#include <cstdint>
#include <windows.h>
#include <d3d11_4.h>
#include <d3d10.h>

struct mn_format {
    uint8_t block_w, block_h, bytes; // a block's texels and its bytes (1x1 for an uncompressed format)
};

// dim: D3D11_RESOURCE_DIMENSION's (D3D10's is the same), 0: not known yet. mips: the chain's length, never 0.
struct mn_res {
    int dim = 0;
    DXGI_FORMAT format = DXGI_FORMAT_UNKNOWN;
    UINT width = 0, height = 1, depth = 1, mips = 1, array = 1;
};

static_assert(sizeof(mn_format) == 3, "mn_format ABI size must match Rust MnFormat");
static_assert(sizeof(mn_res) == 28, "mn_res ABI size must match Rust MnRes");
static_assert(sizeof(D3D11_BOX) == 24, "D3D11_BOX ABI size must match Rust D3d11Box");

extern "C" {
void mn_format_of_c(uint32_t format, mn_format *out);
void mn_res_of_c(int32_t dim, uint32_t format, uint32_t width, uint32_t height, uint32_t depth, uint32_t mips,
                 uint32_t array, mn_res *out);
uint8_t mn_described_ok_c(const mn_res *r);
uint32_t mn_subresources_c(const mn_res *r);
uint64_t mn_subresource_bytes_c(const mn_res *r, uint32_t sub, const D3D11_BOX *box, uint32_t pitch, uint32_t slice);
uint8_t mn_data_fits_c(const mn_res *r, uint32_t sub, const D3D11_BOX *box, uint32_t pitch, uint32_t slice,
                        uint64_t len);
}

inline mn_format mn_format_of(DXGI_FORMAT format) {
    mn_format out = {};
    mn_format_of_c(static_cast<uint32_t>(format), &out);
    return out;
}

// A description's resource, its mips counted when MipLevels is 0 (the whole chain).
inline mn_res mn_res_of(int dim, DXGI_FORMAT format, UINT width, UINT height, UINT depth, UINT mips, UINT array) {
    mn_res out = {};
    mn_res_of_c(static_cast<int32_t>(dim), static_cast<uint32_t>(format), width, height, depth, mips, array, &out);
    return out;
}

// A creation's description's resource (D3D11's and D3D10's), guest and host alike.
inline mn_res described(const D3D11_BUFFER_DESC &d) { return mn_res_of(1, DXGI_FORMAT_UNKNOWN, d.ByteWidth, 1, 1, 1, 1); }
inline mn_res described(const D3D11_TEXTURE1D_DESC &d) {
    return mn_res_of(2, d.Format, d.Width, 1, 1, d.MipLevels, d.ArraySize);
}
inline mn_res described(const D3D11_TEXTURE2D_DESC &d) {
    return mn_res_of(3, d.Format, d.Width, d.Height, 1, d.MipLevels, d.ArraySize);
}
inline mn_res described(const D3D11_TEXTURE2D_DESC1 &d) {
    return mn_res_of(3, d.Format, d.Width, d.Height, 1, d.MipLevels, d.ArraySize);
}
inline mn_res described(const D3D11_TEXTURE3D_DESC &d) {
    return mn_res_of(4, d.Format, d.Width, d.Height, d.Depth, d.MipLevels, 1);
}
inline mn_res described(const D3D11_TEXTURE3D_DESC1 &d) {
    return mn_res_of(4, d.Format, d.Width, d.Height, d.Depth, d.MipLevels, 1);
}
inline mn_res described(const D3D10_BUFFER_DESC &d) { return mn_res_of(1, DXGI_FORMAT_UNKNOWN, d.ByteWidth, 1, 1, 1, 1); }
inline mn_res described(const D3D10_TEXTURE1D_DESC &d) {
    return mn_res_of(2, d.Format, d.Width, 1, 1, d.MipLevels, d.ArraySize);
}
inline mn_res described(const D3D10_TEXTURE2D_DESC &d) {
    return mn_res_of(3, d.Format, d.Width, d.Height, 1, d.MipLevels, d.ArraySize);
}
inline mn_res described(const D3D10_TEXTURE3D_DESC &d) {
    return mn_res_of(4, d.Format, d.Width, d.Height, d.Depth, d.MipLevels, 1);
}

// A description D3D11 takes (M4's deferred findings): a mip chain no longer than its size allows and an array of at
// most 2048; the guest reads a creation's initial data only for one.
inline bool mn_described_ok(const mn_res &r) { return mn_described_ok_c(&r) != 0; }

// Its subresources: mips, times the array (not a 3D texture's).
inline UINT mn_subresources(const mn_res &r) { return mn_subresources_c(&r); }

// The bytes of subresource sub's data laid out with pitch and slice (box: within it, or the whole subresource):
// (depth - 1) * slice + (rows - 1) * pitch + a row's blocks, rows counted in blocks; a buffer's, its width (or box's).
inline uint64_t mn_subresource_bytes(const mn_res &r, UINT sub, const D3D11_BOX *box, UINT pitch, UINT slice) {
    return mn_subresource_bytes_c(&r, sub, box, pitch, slice);
}

// The host's check (M4's final review): subresource sub of r exists, box (or none) lies inside it, and len bytes cover
// what DXMT reads of its data with pitch and slice.
inline bool mn_data_fits(const mn_res &r, UINT sub, const D3D11_BOX *box, UINT pitch, UINT slice, uint64_t len) {
    return mn_data_fits_c(&r, sub, box, pitch, slice, len) != 0;
}
