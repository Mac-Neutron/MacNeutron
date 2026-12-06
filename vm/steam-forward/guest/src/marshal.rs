// allow: SIZE_OK — C ABI marshaller port with comprehensive unit tests in the same module.
//! Wire marshalling of lsteamclient Unix-call parameters (C ABI compatible with `marshal.h`).

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::mem::size_of;
use std::ptr;
use std::sync::Mutex;

/// Wire header magic (`"MNSF"`).
pub const MN_MAGIC: u32 = 0x4653_4e4d;
/// Wire sentinel for a null pointer or absent buffer.
pub const MN_NULL: u32 = 0xffff_ffff;
/// Maximum payload bytes in a single forwarded message (64 MiB).
pub const MN_MAX_MESSAGE: usize = 64 << 20;
/// Bit set on request `index` when dispatching a WoW64 call.
pub const MN_WOW64: u32 = 0x8000_0000;
/// Registry log record kind for `NtSetValueKey`.
pub const MN_REG_SET_VALUE: u16 = 1;
/// Marker XORed into a 32-bit-only guest's handshake checksum.
pub const MN_HANDSHAKE_WOW64_ONLY: u32 = 0x3262_6e6d;
/// Byte prefix reserved before `MN_COUNT_PTR` / `MN_CAP` host buffers to store request length.
pub const COUNT_PTR_PREFIX: usize = 16;

/// Field kind: NUL-terminated input string.
pub const MN_STR_IN: u8 = 1;
/// Field kind: fixed-size pointee copied in and back.
pub const MN_FIXED: u8 = 2;
/// Field kind: counted buffer or array copied in and back.
pub const MN_BUF: u8 = 3;
/// Field kind: call cannot be forwarded.
pub const MN_UNSUPPORTED: u8 = 4;
/// Field kind: returned `u_buffer { u64 ptr, u64 len }` copied to guest.
pub const MN_RET_BUF: u8 = 5;

/// Field flag: pointee is const (not copied back).
pub const MN_IN_ONLY: u8 = 1;
/// Field flag: pointee contains an inner pointer and byte count.
pub const MN_INNER: u8 = 2;
/// Field flag: element count is behind a `u32 *` at `size_offset`.
pub const MN_COUNT_PTR: u8 = 4;
/// Field flag: pointer, count pointer, and inner pointer are 4 bytes (WoW64).
pub const MN_PTR32: u8 = 8;
/// Field flag: buffer count is capacity in and needed size out.
pub const MN_CAP: u8 = 16;

/// Error code: descriptor marks a field or call as unsupported.
pub const MN_E_UNSUPPORTED: c_int = -1;
/// Error code: malformed wire message or out-of-bounds descriptor offset.
pub const MN_E_FORMAT: c_int = -2;
/// Error code: message or field exceeds `MN_MAX_MESSAGE`.
pub const MN_E_TOO_BIG: c_int = -3;
/// Error code: reply field size does not match caller parameters.
pub const MN_E_MISMATCH: c_int = -4;
/// Error code: allocator failure or exhausted low-address arena.
pub const MN_E_NOMEM: c_int = -5;

const FNV_OFFSET_BASIS: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;
const MAX_SAVED_FIELDS: usize = 64;

/// Wire header for a guest-to-host request.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnReqHdr {
    pub magic: u32,
    pub index: u32,
    pub len: u32,
}

/// Wire header for a host-to-guest reply.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnRepHdr {
    pub magic: u32,
    pub status: u32,
    pub len: u32,
}

/// Wire header for a host-recorded registry write.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnRegHdr {
    pub kind: u16,
    pub reserved: u16,
    pub rtype: u32,
    pub key_len: u32,
    pub name_len: u32,
    pub data_len: u32,
}

/// Descriptor for a single pointer or `u_buffer` field inside a params struct.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnField {
    pub offset: u16,
    pub kind: u8,
    pub flags: u8,
    pub size: u32,
    pub size_offset: u16,
    pub size_width: u8,
    pub reserved: u8,
    pub inner_ptr: u16,
    pub inner_size: u16,
}

/// Descriptor for one Unix-call entry in `mn_calls` or `mn_calls_wow64`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnCallDesc {
    pub name: *const c_char,
    pub params_size: u32,
    pub nfields: u16,
    pub fields: *const MnField,
}

// SAFETY: [Category 9 — Send/Sync] `MnCallDesc` tables are generated immutable static metadata
// whose `name` and `fields` pointers remain valid and unmodified for the process lifetime.
unsafe impl Sync for MnCallDesc {}
// SAFETY: [Category 9 — Send/Sync] `MnCallDesc` tables are generated immutable static metadata
// whose `name` and `fields` pointers remain valid and unmodified for the process lifetime.
unsafe impl Send for MnCallDesc {}

/// Growable byte buffer backed by `libc::realloc` / `libc::free` for C/ASan interoperability.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnBuf {
    pub data: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl Default for MnBuf {
    fn default() -> Self {
        Self {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }
}

/// Host-side per-call allocation arena backed by `libc::calloc` and an optional low-4 GiB buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnArena {
    pub ptrs: *mut *mut c_void,
    pub n: usize,
    pub cap: usize,
    pub low: *mut u8,
    pub low_used: usize,
    pub low_cap: usize,
}

impl Default for MnArena {
    fn default() -> Self {
        Self {
            ptrs: ptr::null_mut(),
            n: 0,
            cap: 0,
            low: ptr::null_mut(),
            low_used: 0,
            low_cap: 0,
        }
    }
}

/// Serialized list of registry writes captured during a host call.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnRegLog {
    pub entries: MnBuf,
    pub count: u32,
}

/// Guest callback invoked for each replayed registry write in a reply.
pub type MnRegFn = Option<
    unsafe extern "C" fn(
        ctx: *mut c_void,
        rtype: u32,
        key: *const c_char,
        key_len: usize,
        name: *const c_char,
        name_len: usize,
        data: *const c_void,
        data_len: usize,
    ),
>;

struct KeptBlob {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: [Category 9 — Send/Sync] `ptr` points to a `libc::malloc` allocation that is written
// once before insertion into `KEPT_STORE` and never mutated or freed afterward.
unsafe impl Send for KeptBlob {}

static KEPT_STORE: Mutex<Vec<KeptBlob>> = Mutex::new(Vec::new());

fn keep(bytes: &[u8]) -> *const u8 {
    let mut store = KEPT_STORE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for blob in &*store {
        if blob.len == bytes.len() {
            let existing = if blob.len == 0 {
                &[]
            } else {
                // SAFETY: [Category 3/10 — Valid slice] `blob.ptr` was allocated with `blob.len`
                // bytes via `libc::malloc` and remains live for the process lifetime.
                unsafe { std::slice::from_raw_parts(blob.ptr, blob.len) }
            };
            if existing == bytes {
                return blob.ptr.cast_const();
            }
        }
    }

    let alloc_len = bytes.len().max(1);
    // SAFETY: [Category 8 — FFI alloc] `alloc_len >= 1`; `libc::malloc` returns null or a valid
    // allocation kept for the process lifetime.
    let ptr = unsafe { libc::malloc(alloc_len) }.cast::<u8>();
    if ptr.is_null() {
        return ptr::null();
    }
    if !bytes.is_empty() {
        // SAFETY: [Category 10 — Bounds] `ptr` has `bytes.len()` writable bytes and does not alias `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    }
    store.push(KeptBlob {
        ptr,
        len: bytes.len(),
    });
    ptr.cast_const()
}

fn fields_of(d: &MnCallDesc) -> Result<&[MnField], c_int> {
    if d.nfields == 0 {
        Ok(&[])
    } else if d.fields.is_null() {
        Err(MN_E_FORMAT)
    } else {
        // SAFETY: [Category 10 — Bounds] Caller guarantees `d.fields` points to `d.nfields` valid entries.
        Ok(unsafe { std::slice::from_raw_parts(d.fields, usize::from(d.nfields)) })
    }
}

const fn is_ptr32(f: &MnField) -> bool {
    (f.flags & MN_PTR32) != 0
}

const fn ptr_width(f: &MnField) -> usize {
    if is_ptr32(f) {
        4
    } else {
        size_of::<usize>()
    }
}

fn buf_put(b: &mut MnBuf, data: *const u8, n: usize) -> c_int {
    let max_total = MN_MAX_MESSAGE + size_of::<MnRepHdr>();
    let Some(new_len) = b.len.checked_add(n) else {
        return MN_E_TOO_BIG;
    };
    if new_len > max_total {
        return MN_E_TOO_BIG;
    }
    if new_len > b.cap {
        let mut cap = if b.cap != 0 { b.cap } else { 256 };
        while cap < new_len {
            let Some(next) = cap.checked_mul(2) else {
                return MN_E_NOMEM;
            };
            cap = next;
        }
        // SAFETY: [Category 8/12 — FFI realloc] `b.data` is null or allocated by `libc::realloc`.
        let next_ptr = unsafe { libc::realloc(b.data.cast(), cap) }.cast::<u8>();
        if next_ptr.is_null() {
            return MN_E_NOMEM;
        }
        b.data = next_ptr;
        b.cap = cap;
    }
    if n > 0 {
        if data.is_null() {
            return MN_E_FORMAT;
        }
        // SAFETY: [Category 10 — Bounds] `b.data` has at least `new_len` bytes and `data` does not alias `b.data`.
        unsafe { ptr::copy_nonoverlapping(data, b.data.add(b.len), n) };
    }
    b.len = new_len;
    0
}

fn buf_put_slice(b: &mut MnBuf, slice: &[u8]) -> c_int {
    buf_put(b, slice.as_ptr(), slice.len())
}

fn buf_u32(b: &mut MnBuf, v: u32) -> c_int {
    buf_put_slice(b, &v.to_ne_bytes())
}

fn arena_alloc(a: &mut MnArena, n: usize, low: bool) -> *mut u8 {
    if low {
        let Some(at) = a.low_used.checked_add(15).map(|v| v & !15usize) else {
            return ptr::null_mut();
        };
        if a.low.is_null() || at > a.low_cap || n > a.low_cap - at {
            return ptr::null_mut();
        }
        // SAFETY: [Category 10 — Bounds] `at + n <= a.low_cap` inside `a.low`.
        let dst = unsafe { a.low.add(at) };
        if n > 0 {
            // SAFETY: [Category 4/10 — Init] `dst` has `n` writable bytes within `a.low`.
            unsafe { ptr::write_bytes(dst, 0, n) };
        }
        a.low_used = at + n;
        return dst;
    }

    if a.n == a.cap {
        let Some(cap) = (if a.cap != 0 {
            a.cap.checked_mul(2)
        } else {
            Some(16)
        }) else {
            return ptr::null_mut();
        };
        let Some(bytes) = cap.checked_mul(size_of::<*mut c_void>()) else {
            return ptr::null_mut();
        };
        // SAFETY: [Category 8 — FFI realloc] `a.ptrs` is null or allocated by `libc::realloc`.
        let next_ptrs = unsafe { libc::realloc(a.ptrs.cast(), bytes) }.cast::<*mut c_void>();
        if next_ptrs.is_null() {
            return ptr::null_mut();
        }
        a.ptrs = next_ptrs;
        a.cap = cap;
    }

    // SAFETY: [Category 8 — FFI calloc] `n.max(1) >= 1`; returned pointer is zero-initialized and tracked in `a.ptrs`.
    let mem = unsafe { libc::calloc(1, n.max(1)) };
    if !mem.is_null() {
        // SAFETY: [Category 10 — Bounds] `a.n < a.cap` was ensured above.
        unsafe { *a.ptrs.add(a.n) = mem };
        a.n += 1;
    }
    mem.cast()
}

#[derive(Clone, Copy)]
struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    const fn left(&self) -> usize {
        self.bytes.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], c_int> {
        if n > self.bytes.len() {
            return Err(MN_E_FORMAT);
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }

    fn take_u32(&mut self) -> Result<u32, c_int> {
        let b = self.take(4)?;
        Ok(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// # Safety
/// `base + off` must be readable for 4 bytes when `ptr32` is true, or `size_of::<usize>()` bytes otherwise.
unsafe fn get_ptr(base: *const u8, off: u16, ptr32: bool) -> *mut u8 {
    // SAFETY: [Category 6/10 — Unaligned read] Caller verified `off + ptr_width <= buffer_len`.
    let src = unsafe { base.add(usize::from(off)) };
    if ptr32 {
        let mut b = [0u8; 4];
        // SAFETY: [Category 6/10 — Unaligned copy] `src` is valid for 4 bytes.
        unsafe { ptr::copy_nonoverlapping(src, b.as_mut_ptr(), 4) };
        ptr::with_exposed_provenance_mut(u32::from_ne_bytes(b) as usize)
    } else {
        let mut b = [0u8; size_of::<usize>()];
        // SAFETY: [Category 6/10 — Unaligned copy] `src` is valid for `size_of::<usize>()` bytes.
        unsafe { ptr::copy_nonoverlapping(src, b.as_mut_ptr(), size_of::<usize>()) };
        ptr::with_exposed_provenance_mut(usize::from_ne_bytes(b))
    }
}

/// # Safety
/// `base + off` must be writable for 4 bytes when `ptr32` is true, or `size_of::<usize>()` bytes otherwise.
unsafe fn set_ptr(base: *mut u8, off: u16, val: *mut u8, ptr32: bool) {
    // SAFETY: [Category 6/10 — Unaligned write] Caller verified `off + ptr_width <= buffer_len`.
    let dst = unsafe { base.add(usize::from(off)) };
    let addr = val.expose_provenance();
    if ptr32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "MN_PTR32 stores a 32-bit guest address"
        )]
        let w = (addr as u32).to_ne_bytes();
        // SAFETY: [Category 6/10 — Unaligned copy] `dst` is valid for 4 bytes.
        unsafe { ptr::copy_nonoverlapping(w.as_ptr(), dst, 4) };
    } else {
        let w = addr.to_ne_bytes();
        // SAFETY: [Category 6/10 — Unaligned copy] `dst` is valid for `size_of::<usize>()` bytes.
        unsafe { ptr::copy_nonoverlapping(w.as_ptr(), dst, size_of::<usize>()) };
    }
}

/// # Safety
/// `base + off` must be readable for `width` bytes when `width` is 1, 2, 4, or 8.
unsafe fn get_count(base: *const u8, off: u16, width: u8) -> u64 {
    // SAFETY: [Category 10 — Bounds] Caller checked `off + width <= params_size` for widths 1/2/4/8.
    let p = unsafe { base.add(usize::from(off)) };
    match width {
        1 => {
            let mut b = [0u8; 1];
            // SAFETY: [Category 10 — Bounds] `p` is valid for 1 byte.
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 1) };
            let v = i8::from_ne_bytes(b);
            u64::try_from(v).unwrap_or(0)
        }
        2 => {
            let mut b = [0u8; 2];
            // SAFETY: [Category 6/10 — Unaligned copy] `p` is valid for 2 bytes.
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 2) };
            let v = i16::from_ne_bytes(b);
            u64::try_from(v).unwrap_or(0)
        }
        4 => {
            let mut b = [0u8; 4];
            // SAFETY: [Category 6/10 — Unaligned copy] `p` is valid for 4 bytes.
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 4) };
            let v = i32::from_ne_bytes(b);
            u64::try_from(v).unwrap_or(0)
        }
        8 => {
            let mut b = [0u8; 8];
            // SAFETY: [Category 6/10 — Unaligned copy] `p` is valid for 8 bytes.
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 8) };
            u64::from_ne_bytes(b)
        }
        _ => 0,
    }
}

/// # Safety
/// `params` must have `f.size_offset + ptr_width(f) <= params_size`, and any non-null count pointer
/// must point to a readable `u32`.
unsafe fn ptr_count(params: *const u8, f: &MnField) -> u64 {
    // SAFETY: Caller verified `size_offset` bounds in `params`.
    let p = unsafe { get_ptr(params, f.size_offset, is_ptr32(f)) };
    if p.is_null() {
        return 0;
    }
    let mut b = [0u8; 4];
    // SAFETY: [Category 6/10 — Unaligned copy] Caller guarantees non-null count pointer holds 4 readable bytes.
    unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 4) };
    u64::from(u32::from_ne_bytes(b))
}

/// # Safety
/// `copy` must have been allocated with [`COUNT_PTR_PREFIX`] bytes immediately preceding it.
unsafe fn request_bytes(copy: *const u8) -> u32 {
    let mut b = [0u8; 4];
    // SAFETY: [Category 6/10 — Prefix read] `mn_unpack_request` writes the 4-byte length at `copy - COUNT_PTR_PREFIX`.
    unsafe { ptr::copy_nonoverlapping(copy.sub(COUNT_PTR_PREFIX), b.as_mut_ptr(), 4) };
    u32::from_ne_bytes(b)
}

/// # Safety
/// `pointee + f.inner_size` must be readable for 4 bytes.
unsafe fn inner_count(pointee: *const u8, f: &MnField) -> u32 {
    let mut b = [0u8; 4];
    // SAFETY: [Category 6/10 — Unaligned read] Caller verified `inner_size + 4 <= pointee_size`.
    unsafe { ptr::copy_nonoverlapping(pointee.add(usize::from(f.inner_size)), b.as_mut_ptr(), 4) };
    u32::try_from(i32::from_ne_bytes(b)).unwrap_or(0)
}

/// # Safety
/// `params` must valid for `f`'s count offsets; `pointee` must point to a NUL-terminated string when `f.kind == MN_STR_IN`.
unsafe fn field_bytes(f: &MnField, params: *const u8, pointee: *const u8) -> Result<usize, c_int> {
    match f.kind {
        MN_STR_IN => {
            // SAFETY: [Category 10 — Bounded string scan] `strnlen` stops at NUL or `MN_MAX_MESSAGE`.
            let n = unsafe { libc::strnlen(pointee.cast(), MN_MAX_MESSAGE) };
            if n == MN_MAX_MESSAGE {
                return Err(MN_E_TOO_BIG);
            }
            Ok(n + 1)
        }
        MN_FIXED => Ok(f.size as usize),
        MN_BUF => {
            let count = if (f.flags & MN_COUNT_PTR) != 0 {
                // SAFETY: Caller verified `params` holds valid count pointer at `f.size_offset`.
                unsafe { ptr_count(params, f) }
            } else {
                // SAFETY: Caller verified `params` holds valid scalar count at `f.size_offset`.
                unsafe { get_count(params, f.size_offset, f.size_width) }
            };
            let elem = u64::from(f.size);
            if elem != 0 && count > (MN_MAX_MESSAGE as u64) / elem {
                return Err(MN_E_TOO_BIG);
            }
            let total = count.checked_mul(elem).ok_or(MN_E_TOO_BIG)?;
            usize::try_from(total).map_err(|_| MN_E_TOO_BIG)
        }
        _ => Err(MN_E_UNSUPPORTED),
    }
}

/// # Safety
/// `base + off` must be readable for 16 bytes (`struct u_buffer`).
unsafe fn get_ubuf(base: *const u8, off: u16) -> (u64, u64) {
    let mut ptr_bytes = [0u8; 8];
    let mut len_bytes = [0u8; 8];
    // SAFETY: [Category 6/10 — Unaligned read] Caller verified `off + 16 <= params_size`.
    let src = unsafe { base.add(usize::from(off)) };
    // SAFETY: [Category 6/10 — Unaligned read] `src` is valid for 8 bytes.
    unsafe { ptr::copy_nonoverlapping(src, ptr_bytes.as_mut_ptr(), 8) };
    // SAFETY: [Category 6/10 — Unaligned read] `src.add(8)` is valid for 8 bytes.
    unsafe { ptr::copy_nonoverlapping(src.add(8), len_bytes.as_mut_ptr(), 8) };
    (u64::from_ne_bytes(ptr_bytes), u64::from_ne_bytes(len_bytes))
}

/// # Safety
/// `base + off` must be writable for 16 bytes (`struct u_buffer`).
unsafe fn set_ubuf(base: *mut u8, off: u16, ptr_val: u64, len_val: u64) {
    // SAFETY: [Category 6/10 — Unaligned write] Caller verified `off + 16 <= params_size`.
    let dst = unsafe { base.add(usize::from(off)) };
    // SAFETY: [Category 6/10 — Unaligned write] `dst` is valid for 8 bytes.
    unsafe { ptr::copy_nonoverlapping(ptr_val.to_ne_bytes().as_ptr(), dst, 8) };
    // SAFETY: [Category 6/10 — Unaligned write] `dst.add(8)` is valid for 8 bytes.
    unsafe { ptr::copy_nonoverlapping(len_val.to_ne_bytes().as_ptr(), dst.add(8), 8) };
}

fn validate_field_bounds(f: &MnField, psize: usize) -> Result<(), c_int> {
    let off = usize::from(f.offset);
    if f.kind == MN_RET_BUF {
        if off.checked_add(16).is_none_or(|end| end > psize) {
            return Err(MN_E_FORMAT);
        }
        return Ok(());
    }
    if off.checked_add(ptr_width(f)).is_none_or(|end| end > psize) {
        return Err(MN_E_FORMAT);
    }
    if f.kind == MN_BUF {
        let size_off = usize::from(f.size_offset);
        if (f.flags & MN_COUNT_PTR) != 0 {
            if size_off
                .checked_add(ptr_width(f))
                .is_none_or(|end| end > psize)
            {
                return Err(MN_E_FORMAT);
            }
        } else if matches!(f.size_width, 1 | 2 | 4 | 8)
            && size_off
                .checked_add(usize::from(f.size_width))
                .is_none_or(|end| end > psize)
        {
            return Err(MN_E_FORMAT);
        }
    }
    Ok(())
}

fn validate_inner_bounds(f: &MnField, pointee_size: usize) -> Result<(), c_int> {
    let iptr = usize::from(f.inner_ptr);
    let isize = usize::from(f.inner_size);
    if iptr
        .checked_add(ptr_width(f))
        .is_none_or(|end| end > pointee_size)
        || isize.checked_add(4).is_none_or(|end| end > pointee_size)
    {
        return Err(MN_E_FORMAT);
    }
    Ok(())
}

/// Frees `b.data` and resets `b` to an empty state.
///
/// # Safety
/// `b` must be null or point to a valid [`MnBuf`] whose `data` was allocated by `mn-steam-guest`
/// (via `libc::realloc`) or is null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_buf_free(b: *mut MnBuf) {
    if b.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `b` is a valid mutable `MnBuf`.
    let buf = unsafe { &mut *b };
    // SAFETY: [Category 8/12 — FFI free] `buf.data` is null or allocated by `libc::realloc`.
    unsafe { libc::free(buf.data.cast()) };
    buf.data = ptr::null_mut();
    buf.len = 0;
    buf.cap = 0;
}

/// Frees all heap allocations in `a` and resets `a.low_used = 0` while preserving `a.low` and `a.low_cap`.
///
/// # Safety
/// `a` must be null or point to a valid [`MnArena`] initialized to zero or populated by `mn_unpack_request`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_arena_free(a: *mut MnArena) {
    if a.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `a` is a valid mutable `MnArena`.
    let arena = unsafe { &mut *a };
    if !arena.ptrs.is_null() {
        for i in 0..arena.n {
            // SAFETY: [Category 10/12 — Bounds/Free] `i < arena.n` and each entry came from `libc::calloc`.
            let p = unsafe { *arena.ptrs.add(i) };
            // SAFETY: [Category 8/12 — FFI free] `p` was allocated with `libc::calloc`.
            unsafe { libc::free(p) };
        }
        // SAFETY: [Category 8/12 — FFI free] `arena.ptrs` was allocated with `libc::realloc`.
        unsafe { libc::free(arena.ptrs.cast()) };
    }
    arena.ptrs = ptr::null_mut();
    arena.n = 0;
    arena.cap = 0;
    arena.low_used = 0;
}

fn pack_request_inner(
    d: &MnCallDesc,
    index: u32,
    params: *const u8,
    out: &mut MnBuf,
) -> Result<(), c_int> {
    let fields = fields_of(d)?;
    for f in fields {
        if f.kind == MN_UNSUPPORTED {
            return Err(MN_E_UNSUPPORTED);
        }
    }
    let psize = d.params_size as usize;
    if params.is_null() && (psize > 0 || !fields.is_empty()) {
        return Err(MN_E_FORMAT);
    }

    let hdr = MnReqHdr {
        magic: MN_MAGIC,
        index,
        len: 0,
    };
    let mut hdr_bytes = [0u8; size_of::<MnReqHdr>()];
    hdr_bytes[0..4].copy_from_slice(&hdr.magic.to_ne_bytes());
    hdr_bytes[4..8].copy_from_slice(&hdr.index.to_ne_bytes());
    hdr_bytes[8..12].copy_from_slice(&hdr.len.to_ne_bytes());
    let r = buf_put_slice(out, &hdr_bytes);
    if r != 0 {
        return Err(r);
    }
    let r = buf_put(out, params, psize);
    if r != 0 {
        return Err(r);
    }

    for f in fields {
        validate_field_bounds(f, psize)?;
        if f.kind == MN_RET_BUF {
            continue;
        }
        // SAFETY: `validate_field_bounds` verified `f.offset + ptr_width(f) <= psize`.
        let p = unsafe { get_ptr(params, f.offset, is_ptr32(f)) };
        if p.is_null() {
            let r = buf_u32(out, MN_NULL);
            if r != 0 {
                return Err(r);
            }
            continue;
        }
        // SAFETY: `p` is non-null and `validate_field_bounds` verified count offsets in `params`.
        let n = unsafe { field_bytes(f, params, p) }?;
        let n_u32 = u32::try_from(n).map_err(|_| MN_E_TOO_BIG)?;
        let r = buf_u32(out, n_u32);
        if r != 0 {
            return Err(r);
        }
        let r = buf_put(out, p, n);
        if r != 0 {
            return Err(r);
        }
        if (f.flags & MN_INNER) != 0 {
            validate_inner_bounds(f, n)?;
            // SAFETY: `validate_inner_bounds` verified `inner_ptr` within `n` bytes of `p`.
            let inner = unsafe { get_ptr(p, f.inner_ptr, is_ptr32(f)) };
            // SAFETY: `validate_inner_bounds` verified `inner_size` within `n` bytes of `p`.
            let m = unsafe { inner_count(p, f) };
            if inner.is_null() {
                let r = buf_u32(out, MN_NULL);
                if r != 0 {
                    return Err(r);
                }
            } else {
                let r = buf_u32(out, m);
                if r != 0 {
                    return Err(r);
                }
                let r = buf_put(out, inner, m as usize);
                if r != 0 {
                    return Err(r);
                }
            }
        }
    }

    let body_len = u32::try_from(out.len - size_of::<MnReqHdr>()).map_err(|_| MN_E_TOO_BIG)?;
    // SAFETY: [Category 10 — Bounds] `out.data` begins with `MnReqHdr` (12 bytes); offset 8 is `len`.
    unsafe { ptr::copy_nonoverlapping(body_len.to_ne_bytes().as_ptr(), out.data.add(8), 4) };
    Ok(())
}

/// Packs one guest Unix call request into `out`.
///
/// # Safety
/// `d` and `out` must be valid pointers; `params` must be readable for `d.params_size` bytes
/// (or may be null when `d.params_size == 0 && d.nfields == 0`) along with all described pointees.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_pack_request(
    d: *const MnCallDesc,
    index: u32,
    params: *const c_void,
    out: *mut MnBuf,
) -> c_int {
    if d.is_null() || out.is_null() {
        return MN_E_FORMAT;
    }
    // SAFETY: Caller guarantees `d` and `out` are valid pointers.
    let (desc, out_buf) = unsafe { (&*d, &mut *out) };
    out_buf.len = 0;
    match pack_request_inner(desc, index, params.cast::<u8>(), out_buf) {
        Ok(()) => 0,
        Err(err) => {
            out_buf.len = 0;
            err
        }
    }
}

fn unpack_request_inner(
    descs: &[MnCallDesc],
    msg: &[u8],
    arena: &mut MnArena,
) -> Result<(u32, *mut u8), c_int> {
    let mut c = Cursor::new(msg);
    let hp = c.take(size_of::<MnReqHdr>())?;
    let magic = u32::from_ne_bytes([hp[0], hp[1], hp[2], hp[3]]);
    let raw_index = u32::from_ne_bytes([hp[4], hp[5], hp[6], hp[7]]);
    let hdr_len = u32::from_ne_bytes([hp[8], hp[9], hp[10], hp[11]]);

    let call = raw_index & !MN_WOW64;
    if magic != MN_MAGIC || (call as usize) >= descs.len() || (hdr_len as usize) != c.left() {
        return Err(MN_E_FORMAT);
    }
    let d = &descs[call as usize];
    let fields = fields_of(d)?;
    for f in fields {
        if f.kind == MN_UNSUPPORTED {
            return Err(MN_E_UNSUPPORTED);
        }
    }

    let psize = d.params_size as usize;
    let pb = c.take(psize)?;
    let params = arena_alloc(arena, psize, false);
    if params.is_null() {
        return Err(MN_E_NOMEM);
    }
    if psize > 0 {
        // SAFETY: [Category 10 — Bounds] `params` was allocated with `psize.max(1)` bytes; `pb` has `psize` bytes.
        unsafe { ptr::copy_nonoverlapping(pb.as_ptr(), params, psize) };
    }

    for f in fields {
        validate_field_bounds(f, psize)?;
        if f.kind == MN_RET_BUF {
            continue;
        }
        let n = c.take_u32()?;
        if n == MN_NULL {
            // SAFETY: `validate_field_bounds` verified `f.offset + ptr_width(f) <= psize`.
            unsafe { set_ptr(params, f.offset, ptr::null_mut(), is_ptr32(f)) };
            continue;
        }
        let n_usize = n as usize;
        let src = c.take(n_usize)?;
        if f.kind == MN_STR_IN {
            if n_usize == 0 || src[n_usize - 1] != 0 {
                return Err(MN_E_FORMAT);
            }
        } else if (f.flags & MN_COUNT_PTR) != 0 {
            if n_usize > MN_MAX_MESSAGE {
                return Err(MN_E_FORMAT);
            }
        } else {
            // SAFETY: `validate_field_bounds` verified count fields inside `params`; `MN_STR_IN` handled above.
            let expected =
                unsafe { field_bytes(f, params, ptr::null()) }.map_err(|_| MN_E_FORMAT)?;
            if n_usize != expected {
                return Err(MN_E_FORMAT);
            }
        }

        let copy = if (f.flags & (MN_COUNT_PTR | MN_CAP)) != 0 {
            let total = COUNT_PTR_PREFIX.checked_add(n_usize).ok_or(MN_E_TOO_BIG)?;
            let block = arena_alloc(arena, total, is_ptr32(f));
            if block.is_null() {
                return Err(MN_E_NOMEM);
            }
            // SAFETY: [Category 10 — Bounds] `block` has `COUNT_PTR_PREFIX + n_usize >= 16` bytes.
            unsafe { ptr::copy_nonoverlapping(n.to_ne_bytes().as_ptr(), block, 4) };
            // SAFETY: [Category 10 — Bounds] `block` has at least `COUNT_PTR_PREFIX` bytes.
            unsafe { block.add(COUNT_PTR_PREFIX) }
        } else {
            let mem = arena_alloc(arena, n_usize, is_ptr32(f));
            if mem.is_null() {
                return Err(MN_E_NOMEM);
            }
            mem
        };

        if n_usize > 0 {
            // SAFETY: [Category 10 — Bounds] `copy` has `n_usize` bytes and `src` has `n_usize` bytes.
            unsafe { ptr::copy_nonoverlapping(src.as_ptr(), copy, n_usize) };
        }
        // SAFETY: `validate_field_bounds` verified `f.offset + ptr_width(f) <= psize`.
        unsafe { set_ptr(params, f.offset, copy, is_ptr32(f)) };

        if (f.flags & MN_INNER) != 0 {
            validate_inner_bounds(f, n_usize)?;
            let m = c.take_u32()?;
            if m == MN_NULL {
                // SAFETY: `validate_inner_bounds` verified `inner_ptr` within `n_usize` bytes of `copy`.
                unsafe { set_ptr(copy, f.inner_ptr, ptr::null_mut(), is_ptr32(f)) };
                continue;
            }
            let m_usize = m as usize;
            let isrc = c.take(m_usize)?;
            // SAFETY: `validate_inner_bounds` verified `inner_size` within `n_usize` bytes of `copy`.
            let want = unsafe { inner_count(copy, f) };
            if m != want {
                return Err(MN_E_FORMAT);
            }
            let icopy = arena_alloc(arena, m_usize, is_ptr32(f));
            if icopy.is_null() {
                return Err(MN_E_NOMEM);
            }
            if m_usize > 0 {
                // SAFETY: [Category 10 — Bounds] `icopy` and `isrc` each hold `m_usize` bytes.
                unsafe { ptr::copy_nonoverlapping(isrc.as_ptr(), icopy, m_usize) };
            }
            // SAFETY: `validate_inner_bounds` verified `inner_ptr` within `n_usize` bytes of `copy`.
            unsafe { set_ptr(copy, f.inner_ptr, icopy, is_ptr32(f)) };
        }
    }

    if c.left() != 0 {
        return Err(MN_E_FORMAT);
    }

    for f in fields {
        if (f.flags & MN_COUNT_PTR) == 0 {
            continue;
        }
        // SAFETY: `validate_field_bounds` verified `f.offset` and `f.size_offset` within `psize`.
        let buf = unsafe { get_ptr(params, f.offset, is_ptr32(f)) };
        if buf.is_null() {
            continue;
        }
        // SAFETY: `validate_field_bounds` verified `f.size_offset` within `psize`.
        if unsafe { get_ptr(params, f.size_offset, is_ptr32(f)) }.is_null() {
            return Err(MN_E_FORMAT);
        }
        // SAFETY: Both `params` and the unpacked `u32` count pointee are valid inside `arena`.
        let cnt = unsafe { ptr_count(params, f) };
        let bytes = cnt.checked_mul(u64::from(f.size)).ok_or(MN_E_FORMAT)?;
        // SAFETY: `buf` was allocated with `COUNT_PTR_PREFIX` when `MN_COUNT_PTR` is set.
        if bytes != u64::from(unsafe { request_bytes(buf) }) {
            return Err(MN_E_FORMAT);
        }
    }

    Ok((call, params))
}

/// Unpacks a guest request `msg[..len]` into `arena`-backed host params.
///
/// # Safety
/// `descs` must point to `ndescs` valid [`MnCallDesc`] entries; `msg` must be readable for `len`
/// bytes; `index`, `host_params`, and `arena` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_unpack_request(
    descs: *const MnCallDesc,
    ndescs: u32,
    msg: *const c_void,
    len: usize,
    index: *mut u32,
    host_params: *mut *mut c_void,
    arena: *mut MnArena,
) -> c_int {
    if index.is_null() || host_params.is_null() || arena.is_null() || msg.is_null() {
        return MN_E_FORMAT;
    }
    if ndescs > 0 && descs.is_null() {
        return MN_E_FORMAT;
    }
    let desc_slice = if ndescs == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `descs` points to `ndescs` valid entries.
        unsafe { std::slice::from_raw_parts(descs, ndescs as usize) }
    };
    let msg_slice = if len == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `msg` is readable for `len` bytes.
        unsafe { std::slice::from_raw_parts(msg.cast::<u8>(), len) }
    };
    // SAFETY: Caller guarantees `arena` is a valid mutable `MnArena`.
    let arena_ref = unsafe { &mut *arena };
    match unpack_request_inner(desc_slice, msg_slice, arena_ref) {
        Ok((idx, params)) => {
            // SAFETY: Caller guarantees `index` and `host_params` are valid writable pointers.
            unsafe {
                *index = idx;
                *host_params = params.cast();
            }
            0
        }
        Err(err) => err,
    }
}

/// Appends one registry `SetValue` write to `log`.
///
/// # Safety
/// `log` must point to a valid [`MnRegLog`]; `key`, `name`, and `data` must be readable for their
/// respective lengths whenever the length is non-zero.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_reg_log_add(
    log: *mut MnRegLog,
    rtype: u32,
    key: *const c_char,
    key_len: usize,
    name: *const c_char,
    name_len: usize,
    data: *const c_void,
    data_len: usize,
) -> c_int {
    if log.is_null() {
        return MN_E_FORMAT;
    }
    if (key_len > 0 && key.is_null())
        || (name_len > 0 && name.is_null())
        || (data_len > 0 && data.is_null())
    {
        return MN_E_FORMAT;
    }
    let Ok(key_len_u32) = u32::try_from(key_len) else {
        return MN_E_TOO_BIG;
    };
    let Ok(name_len_u32) = u32::try_from(name_len) else {
        return MN_E_TOO_BIG;
    };
    let Ok(data_len_u32) = u32::try_from(data_len) else {
        return MN_E_TOO_BIG;
    };

    // SAFETY: Caller guarantees `log` is a valid mutable `MnRegLog`.
    let log_ref = unsafe { &mut *log };
    let saved_len = log_ref.entries.len;

    let mut hdr = [0u8; size_of::<MnRegHdr>()];
    hdr[0..2].copy_from_slice(&MN_REG_SET_VALUE.to_ne_bytes());
    hdr[2..4].copy_from_slice(&0u16.to_ne_bytes());
    hdr[4..8].copy_from_slice(&rtype.to_ne_bytes());
    hdr[8..12].copy_from_slice(&key_len_u32.to_ne_bytes());
    hdr[12..16].copy_from_slice(&name_len_u32.to_ne_bytes());
    hdr[16..20].copy_from_slice(&data_len_u32.to_ne_bytes());

    let mut r = buf_put_slice(&mut log_ref.entries, &hdr);
    if r == 0 {
        r = buf_put(&mut log_ref.entries, key.cast::<u8>(), key_len);
    }
    if r == 0 {
        r = buf_put(&mut log_ref.entries, name.cast::<u8>(), name_len);
    }
    if r == 0 {
        r = buf_put(&mut log_ref.entries, data.cast::<u8>(), data_len);
    }
    if r == 0 {
        log_ref.count += 1;
    } else {
        log_ref.entries.len = saved_len;
    }
    r
}

fn pack_reply_inner(
    d: &MnCallDesc,
    status: u32,
    host_params: *const u8,
    log: Option<&MnRegLog>,
    out: &mut MnBuf,
) -> Result<(), c_int> {
    let fields = fields_of(d)?;
    let psize = d.params_size as usize;
    if host_params.is_null() && (psize > 0 || !fields.is_empty()) {
        return Err(MN_E_FORMAT);
    }

    let mut hdr = [0u8; size_of::<MnRepHdr>()];
    hdr[0..4].copy_from_slice(&MN_MAGIC.to_ne_bytes());
    hdr[4..8].copy_from_slice(&status.to_ne_bytes());
    hdr[8..12].copy_from_slice(&0u32.to_ne_bytes());
    let r = buf_put_slice(out, &hdr);
    if r != 0 {
        return Err(r);
    }
    let r = buf_put(out, host_params, psize);
    if r != 0 {
        return Err(r);
    }

    for f in fields {
        validate_field_bounds(f, psize)?;
        if f.kind == MN_RET_BUF {
            // SAFETY: `validate_field_bounds` verified `f.offset + 16 <= psize`.
            let (ptr_val, len_val) = unsafe { get_ubuf(host_params, f.offset) };
            if ptr_val == 0 || len_val == 0 {
                let r = buf_u32(out, MN_NULL);
                if r != 0 {
                    return Err(r);
                }
            } else if len_val > MN_MAX_MESSAGE as u64 {
                return Err(MN_E_TOO_BIG);
            } else {
                let ptr_addr = usize::try_from(ptr_val).map_err(|_| MN_E_FORMAT)?;
                let len_usize = usize::try_from(len_val).map_err(|_| MN_E_TOO_BIG)?;
                let len_u32 = u32::try_from(len_usize).map_err(|_| MN_E_TOO_BIG)?;
                let r = buf_u32(out, len_u32);
                if r != 0 {
                    return Err(r);
                }
                let src = ptr::with_exposed_provenance::<u8>(ptr_addr);
                let r = buf_put(out, src, len_usize);
                if r != 0 {
                    return Err(r);
                }
            }
            continue;
        }

        // SAFETY: `validate_field_bounds` verified `f.offset + ptr_width(f) <= psize`.
        let p = unsafe { get_ptr(host_params, f.offset, is_ptr32(f)) };
        if p.is_null() || (f.flags & MN_IN_ONLY) != 0 {
            continue;
        }
        let n = if (f.flags & (MN_COUNT_PTR | MN_CAP)) != 0 {
            // SAFETY: `p` was unpacked by `mn_unpack_request` with `COUNT_PTR_PREFIX`.
            unsafe { request_bytes(p) as usize }
        } else {
            // SAFETY: `p` and `host_params` hold valid pointee / count fields.
            unsafe { field_bytes(f, host_params, p) }?
        };
        let n_u32 = u32::try_from(n).map_err(|_| MN_E_TOO_BIG)?;
        let r = buf_u32(out, n_u32);
        if r != 0 {
            return Err(r);
        }
        let r = buf_put(out, p, n);
        if r != 0 {
            return Err(r);
        }

        if (f.flags & MN_INNER) != 0 {
            validate_inner_bounds(f, n)?;
            // SAFETY: `validate_inner_bounds` verified `inner_ptr` within `n` bytes of `p`.
            let inner = unsafe { get_ptr(p, f.inner_ptr, is_ptr32(f)) };
            // SAFETY: `validate_inner_bounds` verified `inner_size` within `n` bytes of `p`.
            let m = unsafe { inner_count(p, f) };
            if inner.is_null() {
                let r = buf_u32(out, MN_NULL);
                if r != 0 {
                    return Err(r);
                }
            } else {
                let r = buf_u32(out, m);
                if r != 0 {
                    return Err(r);
                }
                let r = buf_put(out, inner, m as usize);
                if r != 0 {
                    return Err(r);
                }
            }
        }
    }

    let reg_count = log.map_or(0, |l| l.count);
    let r = buf_u32(out, reg_count);
    if r != 0 {
        return Err(r);
    }
    if let Some(l) = log {
        if l.entries.len > 0 {
            let r = buf_put(out, l.entries.data, l.entries.len);
            if r != 0 {
                return Err(r);
            }
        }
    }

    let body_len = u32::try_from(out.len - size_of::<MnRepHdr>()).map_err(|_| MN_E_TOO_BIG)?;
    // SAFETY: [Category 10 — Bounds] `out.data` begins with `MnRepHdr` (12 bytes); offset 8 is `len`.
    unsafe { ptr::copy_nonoverlapping(body_len.to_ne_bytes().as_ptr(), out.data.add(8), 4) };
    Ok(())
}

/// Packs one host reply (results and optional registry log) into `out`.
///
/// # Safety
/// `d` and `out` must be valid pointers; `host_params` must be valid for `d.params_size` bytes
/// with host pointers as produced by [`mn_unpack_request`] (or null when `params_size == 0 && nfields == 0`);
/// `log` must be null or a valid [`MnRegLog`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_pack_reply(
    d: *const MnCallDesc,
    status: u32,
    host_params: *const c_void,
    log: *const MnRegLog,
    out: *mut MnBuf,
) -> c_int {
    if d.is_null() || out.is_null() {
        return MN_E_FORMAT;
    }
    // SAFETY: Caller guarantees `d`, `out`, and (when non-null) `log` are valid pointers.
    let (desc, out_buf, log_ref) = unsafe { (&*d, &mut *out, log.as_ref()) };
    out_buf.len = 0;
    match pack_reply_inner(desc, status, host_params.cast::<u8>(), log_ref, out_buf) {
        Ok(()) => 0,
        Err(err) => {
            out_buf.len = 0;
            err
        }
    }
}

/// # Safety
/// `params` must be valid for `d.params_size` bytes and all caller pointees when `d.params_size > 0`.
unsafe fn reply_fields(
    d: &MnCallDesc,
    c: &mut Cursor<'_>,
    params: *mut u8,
    apply: bool,
) -> Result<(), c_int> {
    let fields = fields_of(d)?;
    let psize = d.params_size as usize;
    for f in fields {
        validate_field_bounds(f, psize)?;
        if f.kind == MN_RET_BUF {
            let n = c.take_u32()?;
            let src = if n == MN_NULL {
                None
            } else {
                Some(c.take(n as usize)?)
            };
            let copy = match (src, apply) {
                (Some(bytes), true) => keep(bytes),
                _ => ptr::null(),
            };
            if apply {
                let len_out = if copy.is_null() { 0 } else { u64::from(n) };
                // SAFETY: `validate_field_bounds` verified `f.offset + 16 <= psize`.
                unsafe { set_ubuf(params, f.offset, copy.addr() as u64, len_out) };
            }
            continue;
        }

        // SAFETY: `validate_field_bounds` verified `f.offset + ptr_width(f) <= psize`.
        let p = unsafe { get_ptr(params, f.offset, is_ptr32(f)) };
        if p.is_null() || (f.flags & MN_IN_ONLY) != 0 {
            continue;
        }
        let n = c.take_u32()?;
        let src = c.take(n as usize)?;
        // SAFETY: `p` is non-null caller buffer; `params` holds valid count offsets.
        let expected = unsafe { field_bytes(f, params, p) }?;
        if (n as usize) != expected {
            return Err(MN_E_MISMATCH);
        }

        let (inner, want_inner) = if (f.flags & MN_INNER) != 0 {
            validate_inner_bounds(f, n as usize)?;
            // SAFETY: `validate_inner_bounds` verified `inner_ptr` and `inner_size` within `n` bytes of `p`.
            unsafe { (get_ptr(p, f.inner_ptr, is_ptr32(f)), inner_count(p, f)) }
        } else {
            (ptr::null_mut(), 0)
        };

        if apply {
            if n > 0 {
                // SAFETY: [Category 10 — Bounds] `p` holds `n` writable bytes and does not alias `src`.
                unsafe { ptr::copy_nonoverlapping(src.as_ptr(), p, n as usize) };
            }
            if (f.flags & MN_INNER) != 0 {
                // SAFETY: `validate_inner_bounds` verified `inner_ptr` within `n` bytes of `p`.
                unsafe { set_ptr(p, f.inner_ptr, inner, is_ptr32(f)) };
            }
        }

        if (f.flags & MN_INNER) != 0 {
            let m = c.take_u32()?;
            if m == MN_NULL {
                if !inner.is_null() {
                    return Err(MN_E_MISMATCH);
                }
                continue;
            }
            let isrc = c.take(m as usize)?;
            if inner.is_null() || m != want_inner {
                return Err(MN_E_MISMATCH);
            }
            if apply && m > 0 {
                // SAFETY: [Category 10 — Bounds] `inner` holds `m` writable bytes and does not alias `isrc`.
                unsafe { ptr::copy_nonoverlapping(isrc.as_ptr(), inner, m as usize) };
            }
        }
    }
    Ok(())
}

fn read_reg_hdr(bytes: &[u8]) -> MnRegHdr {
    MnRegHdr {
        kind: u16::from_ne_bytes([bytes[0], bytes[1]]),
        reserved: u16::from_ne_bytes([bytes[2], bytes[3]]),
        rtype: u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        key_len: u32::from_ne_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        name_len: u32::from_ne_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        data_len: u32::from_ne_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
    }
}

fn unpack_reply_inner(
    d: &MnCallDesc,
    msg: &[u8],
    params: *mut u8,
    apply: MnRegFn,
    ctx: *mut c_void,
) -> Result<u32, c_int> {
    let fields = fields_of(d)?;
    let psize = d.params_size as usize;
    if params.is_null() && (psize > 0 || !fields.is_empty()) {
        return Err(MN_E_FORMAT);
    }
    if fields.len() > MAX_SAVED_FIELDS {
        return Err(MN_E_UNSUPPORTED);
    }

    let mut c = Cursor::new(msg);
    let hp = c.take(size_of::<MnRepHdr>())?;
    let magic = u32::from_ne_bytes([hp[0], hp[1], hp[2], hp[3]]);
    let rep_status = u32::from_ne_bytes([hp[4], hp[5], hp[6], hp[7]]);
    let hdr_len = u32::from_ne_bytes([hp[8], hp[9], hp[10], hp[11]]);
    if magic != MN_MAGIC || (hdr_len as usize) != c.left() {
        return Err(MN_E_FORMAT);
    }
    let pb = c.take(psize)?;

    let mut check = c;
    // SAFETY: Caller guarantees `params` and its pointees are valid for `d`.
    unsafe { reply_fields(d, &mut check, params, false) }?;
    let nreg = check.take_u32()?;
    let mut regs = check;
    for _ in 0..nreg {
        let rh = check.take(size_of::<MnRegHdr>())?;
        let e = read_reg_hdr(rh);
        let _ = check.take(e.key_len as usize)?;
        let _ = check.take(e.name_len as usize)?;
        let _ = check.take(e.data_len as usize)?;
    }
    if check.left() != 0 {
        return Err(MN_E_FORMAT);
    }

    let mut saved = [ptr::null_mut::<u8>(); MAX_SAVED_FIELDS];
    for (slot, f) in saved.iter_mut().zip(fields.iter()) {
        // SAFETY: `reply_fields` validated `f.offset` within `psize`.
        *slot = unsafe { get_ptr(params, f.offset, is_ptr32(f)) };
    }
    let mut before = Vec::new();
    if psize > 0 {
        before.resize(psize, 0);
        // SAFETY: [Category 10 — Bounds] `params` and `before` both have `psize` bytes.
        unsafe { ptr::copy_nonoverlapping(params, before.as_mut_ptr(), psize) };
        // SAFETY: [Category 10 — Bounds] `pb` and `params` both have `psize` bytes.
        unsafe { ptr::copy_nonoverlapping(pb.as_ptr(), params, psize) };
    }
    for (slot, f) in saved.iter().zip(fields.iter()) {
        // SAFETY: `reply_fields` validated `f.offset` within `psize`.
        unsafe { set_ptr(params, f.offset, *slot, is_ptr32(f)) };
    }
    for f in fields {
        if f.kind == MN_BUF && f.size_width > 0 {
            let w = usize::from(f.size_width);
            let off = usize::from(f.size_offset);
            if off.checked_add(w).is_some_and(|end| end <= psize) {
                // SAFETY: [Category 10 — Bounds] `off + w <= psize` checked above.
                unsafe { ptr::copy_nonoverlapping(before.as_ptr().add(off), params.add(off), w) };
            }
        }
    }
    drop(before);

    // SAFETY: Check pass succeeded; copy result pointees into caller's buffers.
    unsafe { reply_fields(d, &mut c, params, true) }?;

    for f in fields {
        if f.kind == MN_BUF && (f.flags & MN_CAP) != 0 && f.size_width > 0 {
            let w = usize::from(f.size_width);
            let off = usize::from(f.size_offset);
            if off.checked_add(w).is_some_and(|end| end <= psize) {
                // SAFETY: [Category 10 — Bounds] `off + w <= psize` checked above.
                unsafe { ptr::copy_nonoverlapping(pb.as_ptr().add(off), params.add(off), w) };
            }
        }
    }

    if let Some(apply_fn) = apply {
        for _ in 0..nreg {
            let Ok(rh) = regs.take(size_of::<MnRegHdr>()) else {
                break;
            };
            let e = read_reg_hdr(rh);
            let Ok(key) = regs.take(e.key_len as usize) else {
                break;
            };
            let Ok(name) = regs.take(e.name_len as usize) else {
                break;
            };
            let Ok(data) = regs.take(e.data_len as usize) else {
                break;
            };
            // SAFETY: [Category 8 — FFI callback] `key`, `name`, `data` slices are valid for their lengths.
            unsafe {
                apply_fn(
                    ctx,
                    e.rtype,
                    key.as_ptr().cast::<c_char>(),
                    key.len(),
                    name.as_ptr().cast::<c_char>(),
                    name.len(),
                    data.as_ptr().cast::<c_void>(),
                    data.len(),
                );
            }
        }
    }

    Ok(rep_status)
}

/// Unpacks a host reply `msg[..len]` into caller `params`, replays registry writes via `apply`, and stores call status.
///
/// # Safety
/// `d` and `status` must be valid pointers; `msg` must be readable for `len` bytes; `params` must
/// be valid for `d.params_size` bytes and all caller pointees (or null when `params_size == 0 && nfields == 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_unpack_reply(
    d: *const MnCallDesc,
    msg: *const c_void,
    len: usize,
    params: *mut c_void,
    status: *mut u32,
    apply: MnRegFn,
    ctx: *mut c_void,
) -> c_int {
    if d.is_null() || msg.is_null() || status.is_null() {
        return MN_E_FORMAT;
    }
    let msg_slice = if len == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `msg` is readable for `len` bytes.
        unsafe { std::slice::from_raw_parts(msg.cast::<u8>(), len) }
    };
    // SAFETY: Caller guarantees `d` is a valid `MnCallDesc`.
    let desc = unsafe { &*d };
    match unpack_reply_inner(desc, msg_slice, params.cast::<u8>(), apply, ctx) {
        Ok(st) => {
            // SAFETY: Caller guarantees `status` is writable.
            unsafe { *status = st };
            0
        }
        Err(err) => err,
    }
}

fn fnv_u64(mut h: u32, v: u64) -> u32 {
    for b in v.to_le_bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Computes FNV-1a checksum over all sizes and offsets in `descs[..n]`.
///
/// # Safety
/// `descs` must be readable for `n` [`MnCallDesc`] entries when `n > 0`, and each entry's `fields`
/// pointer must be valid for `nfields` entries when `nfields > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_table_checksum(descs: *const MnCallDesc, n: c_uint) -> u32 {
    if n == 0 || descs.is_null() {
        return FNV_OFFSET_BASIS;
    }
    // SAFETY: Caller guarantees `descs` is readable for `n` entries.
    let table = unsafe { std::slice::from_raw_parts(descs, n as usize) };
    let mut h = FNV_OFFSET_BASIS;
    for d in table {
        h = fnv_u64(h, u64::from(d.params_size));
        h = fnv_u64(h, u64::from(d.nfields));
        if let Ok(fields) = fields_of(d) {
            for f in fields {
                h = fnv_u64(h, u64::from(f.offset));
                h = fnv_u64(h, u64::from(f.kind));
                h = fnv_u64(h, u64::from(f.flags));
                h = fnv_u64(h, u64::from(f.size));
                h = fnv_u64(h, u64::from(f.size_offset));
                h = fnv_u64(h, u64::from(f.size_width));
                h = fnv_u64(h, u64::from(f.inner_ptr));
                h = fnv_u64(h, u64::from(f.inner_size));
            }
        }
    }
    h
}

/// Returns the handshake token for a 64-bit (`wow64_only == 0`) or 32-bit-only (`wow64_only != 0`) guest.
#[unsafe(no_mangle)]
pub extern "C" fn mn_handshake_value(full: u32, wow64: u32, wow64_only: c_int) -> u32 {
    if wow64_only != 0 {
        wow64.wrapping_mul(FNV_PRIME) ^ MN_HANDSHAKE_WOW64_ONLY
    } else {
        full
    }
}

/// Checks whether a guest handshake value matches `full` or a marked `wow64`-only guest.
///
/// # Safety
/// `wow64_only` must be null or point to a writable `c_int`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mn_handshake_accept(
    theirs: u32,
    full: u32,
    wow64: u32,
    wow64_only: *mut c_int,
) -> c_int {
    let only32 = theirs != full;
    if !wow64_only.is_null() {
        // SAFETY: Caller guarantees non-null `wow64_only` is writable.
        unsafe { *wow64_only = c_int::from(only32) };
    }
    c_int::from(theirs == full || theirs == mn_handshake_value(full, wow64, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[repr(C, packed)]
    struct StrParams {
        ret: i32,
        name: *const c_char,
    }

    #[repr(C, packed)]
    struct TicketParams {
        iface: u64,
        ret: u32,
        ticket: *mut u8,
        max_ticket: i32,
        pcb_ticket: *mut u32,
        identity: *const u64,
    }

    #[repr(C, packed)]
    struct PropParams {
        iface: u64,
        ret: i8,
        name: *const c_char,
        buf: *mut u8,
        size: *mut u32,
    }

    #[repr(C, packed)]
    struct CapParams {
        ret: i8,
        callback: *mut u8,
        size: u32,
    }

    #[repr(C, packed)]
    struct CbMsg {
        user: i32,
        id: i32,
        pub_ptr: *mut u8,
        cub: i32,
    }

    #[repr(C, packed)]
    struct CbParams {
        cookie: u64,
        msg: *mut CbMsg,
    }

    #[repr(C, packed)]
    struct RetBufParams {
        iface: u64,
        ptr: u64,
        len: u64,
    }

    #[repr(C, packed)]
    struct W64Params {
        str_ptr: u32,
        buf_ptr: u32,
        n: u32,
        out_ptr: u32,
    }

    fn host_roundtrip(
        descs: &[MnCallDesc],
        req: &MnBuf,
        log: Option<&MnRegLog>,
        rep: &mut MnBuf,
        call: impl FnOnce(u32, *mut c_void),
    ) -> c_int {
        let mut idx = 0u32;
        let mut hp: *mut c_void = ptr::null_mut();
        let mut arena = MnArena::default();
        let mut r = unsafe {
            mn_unpack_request(
                descs.as_ptr(),
                descs.len() as u32,
                req.data.cast(),
                req.len,
                &raw mut idx,
                &raw mut hp,
                &raw mut arena,
            )
        };
        if r == 0 {
            call(idx, hp);
            r = unsafe {
                mn_pack_reply(
                    &descs[idx as usize],
                    0,
                    hp,
                    log.map_or(ptr::null(), ptr::from_ref),
                    rep,
                )
            };
        }
        unsafe { mn_arena_free(&raw mut arena) };
        r
    }

    #[test]
    fn roundtrip_str_ticket_cap_inner_and_null_params() {
        let str_fields = [MnField {
            offset: offset_of!(StrParams, name) as u16,
            kind: MN_STR_IN,
            flags: MN_IN_ONLY,
            ..Default::default()
        }];
        let ticket_fields = [
            MnField {
                offset: offset_of!(TicketParams, ticket) as u16,
                kind: MN_BUF,
                size: 1,
                size_offset: offset_of!(TicketParams, max_ticket) as u16,
                size_width: 4,
                ..Default::default()
            },
            MnField {
                offset: offset_of!(TicketParams, pcb_ticket) as u16,
                kind: MN_FIXED,
                size: 4,
                ..Default::default()
            },
            MnField {
                offset: offset_of!(TicketParams, identity) as u16,
                kind: MN_FIXED,
                flags: MN_IN_ONLY,
                size: 8,
                ..Default::default()
            },
        ];
        let cap_fields = [MnField {
            offset: offset_of!(CapParams, callback) as u16,
            kind: MN_BUF,
            flags: MN_CAP,
            size: 1,
            size_offset: offset_of!(CapParams, size) as u16,
            size_width: 4,
            ..Default::default()
        }];
        let cb_fields = [MnField {
            offset: offset_of!(CbParams, msg) as u16,
            kind: MN_FIXED,
            flags: MN_INNER,
            size: size_of::<CbMsg>() as u32,
            inner_ptr: offset_of!(CbMsg, pub_ptr) as u16,
            inner_size: offset_of!(CbMsg, cub) as u16,
            ..Default::default()
        }];

        let descs = [
            MnCallDesc {
                name: c"str".as_ptr(),
                params_size: size_of::<StrParams>() as u32,
                nfields: 1,
                fields: str_fields.as_ptr(),
            },
            MnCallDesc {
                name: c"ticket".as_ptr(),
                params_size: size_of::<TicketParams>() as u32,
                nfields: 3,
                fields: ticket_fields.as_ptr(),
            },
            MnCallDesc {
                name: c"cap".as_ptr(),
                params_size: size_of::<CapParams>() as u32,
                nfields: 1,
                fields: cap_fields.as_ptr(),
            },
            MnCallDesc {
                name: c"cb".as_ptr(),
                params_size: size_of::<CbParams>() as u32,
                nfields: 1,
                fields: cb_fields.as_ptr(),
            },
            MnCallDesc {
                name: c"empty".as_ptr(),
                params_size: 0,
                nfields: 0,
                fields: ptr::null(),
            },
        ];

        // 0) MN_STR_IN standalone + error rejections (unsupported, bad magic, index OOB, unterminated string)
        let mut req = MnBuf::default();
        let mut rep = MnBuf::default();
        let mut sp = StrParams {
            ret: 0,
            name: c"SteamClient017".as_ptr(),
        };
        assert_eq!(
            unsafe { mn_pack_request(&descs[0], 0, (&raw const sp).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let s = &mut *hp.cast::<StrParams>();
                s.ret = std::ffi::CStr::from_ptr(s.name).to_bytes().len() as i32;
            }),
            0
        );
        let mut status = 99u32;
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[0],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut sp).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!({ sp.ret }, 14);

        let unsup_field = [MnField {
            offset: 0,
            kind: MN_UNSUPPORTED,
            ..Default::default()
        }];
        let unsup_desc = MnCallDesc {
            name: c"unsup".as_ptr(),
            params_size: 8,
            nfields: 1,
            fields: unsup_field.as_ptr(),
        };
        let dummy = [0u8; 8];
        assert_eq!(
            unsafe { mn_pack_request(&unsup_desc, 0, dummy.as_ptr().cast(), &raw mut req) },
            MN_E_UNSUPPORTED
        );
        assert_eq!(req.len, 0);

        // Bad magic, out-of-range index, unterminated string
        assert_eq!(
            unsafe { mn_pack_request(&descs[0], 0, (&raw const sp).cast(), &raw mut req) },
            0
        );
        let mut idx = 0u32;
        let mut hp = ptr::null_mut();
        let mut arena = MnArena::default();
        unsafe { *req.data ^= 1 };
        assert_eq!(
            unsafe {
                mn_unpack_request(
                    descs.as_ptr(),
                    descs.len() as u32,
                    req.data.cast(),
                    req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut arena,
                )
            },
            MN_E_FORMAT
        );
        unsafe {
            *req.data ^= 1;
            ptr::copy_nonoverlapping(
                (descs.len() as u32).to_ne_bytes().as_ptr(),
                req.data.add(4),
                4,
            );
        }
        assert_eq!(
            unsafe {
                mn_unpack_request(
                    descs.as_ptr(),
                    descs.len() as u32,
                    req.data.cast(),
                    req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut arena,
                )
            },
            MN_E_FORMAT
        );
        unsafe {
            ptr::copy_nonoverlapping(0u32.to_ne_bytes().as_ptr(), req.data.add(4), 4);
            *req.data.add(req.len - 1) = b'x';
        }
        assert_eq!(
            unsafe {
                mn_unpack_request(
                    descs.as_ptr(),
                    descs.len() as u32,
                    req.data.cast(),
                    req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut arena,
                )
            },
            MN_E_FORMAT
        );
        unsafe { mn_arena_free(&raw mut arena) };

        // 1) MN_BUF + MN_FIXED (const vs mutable)
        let mut ticket_buf = [0u8; 300];
        let mut cb_out = 0u32;
        let id = 77u64;
        let mut tp = TicketParams {
            iface: 0x1111,
            ret: 0,
            ticket: ticket_buf.as_mut_ptr(),
            max_ticket: 300,
            pcb_ticket: &raw mut cb_out,
            identity: &raw const id,
        };
        assert_eq!(
            unsafe { mn_pack_request(&descs[1], 1, (&raw const tp).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let s = &mut *hp.cast::<TicketParams>();
                for i in 0..200u8 {
                    *s.ticket.add(i as usize) = i;
                }
                *s.pcb_ticket = 200;
                s.ret = 0xabc;
                s.iface = 0xdead_beef;
                *s.identity.cast_mut() = 0; // MN_IN_ONLY must not propagate back
            }),
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[1],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut tp).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(status, 0);
        assert_eq!(cb_out, 200);
        assert_eq!(ticket_buf[199], 199);
        assert_eq!(ticket_buf[200], 0);
        assert_eq!(id, 77);
        assert_eq!({ tp.iface }, 0xdead_beef);
        assert_eq!({ tp.ret }, 0xabc);
        assert_eq!({ tp.ticket }, ticket_buf.as_mut_ptr());

        // Truncated requests and replies fail cleanly without OOB reads.
        for trunc in 0..req.len {
            let mut idx = 0u32;
            let mut hp = ptr::null_mut();
            let mut arena = MnArena::default();
            assert_eq!(
                unsafe {
                    mn_unpack_request(
                        descs.as_ptr(),
                        descs.len() as u32,
                        req.data.cast(),
                        trunc,
                        &raw mut idx,
                        &raw mut hp,
                        &raw mut arena,
                    )
                },
                MN_E_FORMAT
            );
            unsafe { mn_arena_free(&raw mut arena) };
        }
        for trunc in 0..rep.len {
            let mut st = 0u32;
            assert_eq!(
                unsafe {
                    mn_unpack_reply(
                        &descs[1],
                        rep.data.cast(),
                        trunc,
                        (&raw mut tp).cast(),
                        &raw mut st,
                        None,
                        ptr::null_mut(),
                    )
                },
                MN_E_FORMAT
            );
        }

        // Mismatched count rejects reply without modifying caller params.
        tp.max_ticket = 100;
        let mut st = 77u32;
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[1],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut tp).cast(),
                    &raw mut st,
                    None,
                    ptr::null_mut(),
                )
            },
            MN_E_MISMATCH
        );
        assert_eq!(st, 77);
        unsafe {
            mn_buf_free(&raw mut req);
            mn_buf_free(&raw mut rep);
        }

        // 2) MN_CAP: null -> small -> exact capacity
        let mut cap = CapParams {
            ret: 0,
            callback: ptr::null_mut(),
            size: 0,
        };
        assert_eq!(
            unsafe { mn_pack_request(&descs[2], 2, (&raw const cap).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let c = &mut *hp.cast::<CapParams>();
                c.size = 40;
                c.ret = 1;
            }),
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[2],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut cap).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!({ cap.ret }, 1);
        assert_eq!({ cap.size }, 40);

        let mut small = [0u8; 16];
        cap.callback = small.as_mut_ptr();
        cap.size = 16;
        assert_eq!(
            unsafe { mn_pack_request(&descs[2], 2, (&raw const cap).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let c = &mut *hp.cast::<CapParams>();
                c.size = 40;
                c.ret = 1;
            }),
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[2],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut cap).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!({ cap.size }, 40);
        assert_eq!(small, [0u8; 16]);

        // 3) MN_INNER
        let mut inner_buf = [0u8; 12];
        let mut msg = CbMsg {
            user: 1,
            id: 0,
            pub_ptr: inner_buf.as_mut_ptr(),
            cub: 12,
        };
        let mut cb_params = CbParams {
            cookie: 42,
            msg: &raw mut msg,
        };
        assert_eq!(
            unsafe { mn_pack_request(&descs[3], 3, (&raw const cb_params).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let c = &mut *hp.cast::<CbParams>();
                (*c.msg).id = 703;
                ptr::write_bytes((*c.msg).pub_ptr, 0xcf, 12);
            }),
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[3],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut cb_params).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!({ msg.id }, 703);
        assert_eq!({ msg.pub_ptr }, inner_buf.as_mut_ptr());
        assert_eq!(inner_buf, [0xcfu8; 12]);

        // 4) Null params when params_size == 0
        assert_eq!(
            unsafe { mn_pack_request(&descs[4], 4, ptr::null(), &raw mut req) },
            0
        );
        assert_eq!(host_roundtrip(&descs, &req, None, &mut rep, |_, _| {}), 0);
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[4],
                    rep.data.cast(),
                    rep.len,
                    ptr::null_mut(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );

        unsafe {
            mn_buf_free(&raw mut req);
            mn_buf_free(&raw mut rep);
        }
    }

    #[test]
    fn count_ptr_ret_buf_dedup_and_reg_log_replay() {
        let prop_fields = [
            MnField {
                offset: offset_of!(PropParams, name) as u16,
                kind: MN_STR_IN,
                flags: MN_IN_ONLY,
                ..Default::default()
            },
            MnField {
                offset: offset_of!(PropParams, buf) as u16,
                kind: MN_BUF,
                flags: MN_COUNT_PTR,
                size: 1,
                size_offset: offset_of!(PropParams, size) as u16,
                size_width: 4,
                ..Default::default()
            },
            MnField {
                offset: offset_of!(PropParams, size) as u16,
                kind: MN_FIXED,
                size: 4,
                ..Default::default()
            },
        ];
        let retbuf_fields = [MnField {
            offset: offset_of!(RetBufParams, ptr) as u16,
            kind: MN_RET_BUF,
            ..Default::default()
        }];
        let descs = [
            MnCallDesc {
                name: c"prop".as_ptr(),
                params_size: size_of::<PropParams>() as u32,
                nfields: 3,
                fields: prop_fields.as_ptr(),
            },
            MnCallDesc {
                name: c"retbuf".as_ptr(),
                params_size: size_of::<RetBufParams>() as u32,
                nfields: 1,
                fields: retbuf_fields.as_ptr(),
            },
        ];

        // Inflated count from callee only copies back guest's 8-byte buffer.
        let mut buf = [b'x'; 16];
        let mut size = 8u32;
        let mut pp = PropParams {
            iface: 1,
            ret: 0,
            name: c"prop".as_ptr(),
            buf: buf.as_mut_ptr(),
            size: &raw mut size,
        };
        let mut req = MnBuf::default();
        let mut rep = MnBuf::default();
        let mut log = MnRegLog::default();
        assert_eq!(
            unsafe {
                mn_reg_log_add(
                    &raw mut log,
                    1,
                    c"Software\\Valve".as_ptr(),
                    14,
                    c"".as_ptr(),
                    0,
                    c"ok".as_ptr().cast(),
                    3,
                )
            },
            0
        );
        assert_eq!(
            unsafe { mn_pack_request(&descs[0], 0, (&raw const pp).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, Some(&log), &mut rep, |_, hp| unsafe {
                let s = &mut *hp.cast::<PropParams>();
                ptr::copy_nonoverlapping(b"hello, world!".as_ptr(), s.buf, 8);
                *s.size = 17;
                s.ret = 0;
            }),
            0
        );

        unsafe extern "C" fn capture_reg(
            ctx: *mut c_void,
            rtype: u32,
            key: *const c_char,
            key_len: usize,
            _name: *const c_char,
            name_len: usize,
            data: *const c_void,
            data_len: usize,
        ) {
            let out = unsafe { &mut *ctx.cast::<(u32, Vec<u8>, usize, Vec<u8>)>() };
            let k = unsafe { std::slice::from_raw_parts(key.cast::<u8>(), key_len) }.to_vec();
            let d = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), data_len) }.to_vec();
            *out = (rtype, k, name_len, d);
        }

        let mut captured = (0u32, Vec::new(), 99usize, Vec::new());
        let mut status = 0u32;
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[0],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut pp).cast(),
                    &raw mut status,
                    Some(capture_reg),
                    (&raw mut captured).cast(),
                )
            },
            0
        );
        assert_eq!(size, 17);
        assert_eq!(&buf[..8], b"hello, w");
        assert_eq!(&buf[8..], &[b'x'; 8]);
        assert_eq!(
            captured,
            (1, b"Software\\Valve".to_vec(), 0, b"ok\0".to_vec())
        );

        // Spoofed count larger than transmitted buffer is rejected on unpack.
        let mut lie_req = req;
        lie_req.data = unsafe { libc::malloc(req.len) }.cast();
        unsafe { ptr::copy_nonoverlapping(req.data, lie_req.data, req.len) };
        let lie_off = lie_req.len - 4;
        unsafe {
            ptr::copy_nonoverlapping(4096u32.to_ne_bytes().as_ptr(), lie_req.data.add(lie_off), 4)
        };
        let mut idx = 0u32;
        let mut hp = ptr::null_mut();
        let mut arena = MnArena::default();
        assert_eq!(
            unsafe {
                mn_unpack_request(
                    descs.as_ptr(),
                    descs.len() as u32,
                    lie_req.data.cast(),
                    lie_req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut arena,
                )
            },
            MN_E_FORMAT
        );
        unsafe {
            mn_arena_free(&raw mut arena);
            libc::free(lie_req.data.cast());
        }

        // MN_RET_BUF deduplication and MN_NULL handling.
        static HOST_STR: &[u8] = b"PersonaUniqueTest\0";
        let mut r1 = RetBufParams {
            iface: 1,
            ptr: 0,
            len: 0,
        };
        let mut r2 = RetBufParams {
            iface: 1,
            ptr: 0,
            len: 0,
        };
        let mut r3 = RetBufParams {
            iface: 1,
            ptr: 1,
            len: 9,
        };
        assert_eq!(
            unsafe { mn_pack_request(&descs[1], 1, (&raw const r1).cast(), &raw mut req) },
            0
        );
        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let s = &mut *hp.cast::<RetBufParams>();
                s.ptr = HOST_STR.as_ptr() as usize as u64;
                s.len = HOST_STR.len() as u64;
            }),
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[1],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut r1).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[1],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut r2).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_ne!({ r1.ptr }, 0);
        assert_ne!({ r1.ptr }, HOST_STR.as_ptr() as usize as u64);
        assert_eq!({ r1.ptr }, { r2.ptr });
        assert_eq!({ r1.len }, HOST_STR.len() as u64);

        assert_eq!(
            host_roundtrip(&descs, &req, None, &mut rep, |_, hp| unsafe {
                let s = &mut *hp.cast::<RetBufParams>();
                s.ptr = 0;
                s.len = 0;
            }),
            0
        );
        assert_eq!(
            unsafe {
                mn_unpack_reply(
                    &descs[1],
                    rep.data.cast(),
                    rep.len,
                    (&raw mut r3).cast(),
                    &raw mut status,
                    None,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!({ r3.ptr }, 0);
        assert_eq!({ r3.len }, 0);

        // Empty (0-byte) kept blob deduplication.
        let e1 = keep(&[]);
        let e2 = keep(&[]);
        assert!(!e1.is_null());
        assert_eq!(e1, e2);

        unsafe {
            mn_buf_free(&raw mut log.entries);
            mn_buf_free(&raw mut req);
            mn_buf_free(&raw mut rep);
        }
    }

    #[test]
    fn wow64_arena_reuse_and_checksum_handshake() {
        let w64_fields = [
            MnField {
                offset: offset_of!(W64Params, str_ptr) as u16,
                kind: MN_STR_IN,
                flags: MN_IN_ONLY | MN_PTR32,
                ..Default::default()
            },
            MnField {
                offset: offset_of!(W64Params, buf_ptr) as u16,
                kind: MN_BUF,
                flags: MN_PTR32,
                size: 1,
                size_offset: offset_of!(W64Params, n) as u16,
                size_width: 4,
                ..Default::default()
            },
            MnField {
                offset: offset_of!(W64Params, out_ptr) as u16,
                kind: MN_FIXED,
                flags: MN_PTR32,
                size: 8,
                ..Default::default()
            },
        ];
        let desc = [MnCallDesc {
            name: c"w64".as_ptr(),
            params_size: size_of::<W64Params>() as u32,
            nfields: 3,
            fields: w64_fields.as_ptr(),
        }];

        // Build a synthetic request so it doesn't depend on < 4 GiB guest pointers on 64-bit macOS.
        let p = W64Params {
            str_ptr: 0,
            buf_ptr: 0,
            n: 16,
            out_ptr: 0,
        };
        let mut req = MnBuf::default();
        let body_len = (size_of::<W64Params>() + 4 + 4 + 4 + 16 + 4 + 8) as u32;
        buf_u32(&mut req, MN_MAGIC);
        buf_u32(&mut req, MN_WOW64);
        buf_u32(&mut req, body_len);
        buf_put(&mut req, (&raw const p).cast(), size_of::<W64Params>());
        buf_u32(&mut req, 4);
        buf_put_slice(&mut req, b"abc\0");
        buf_u32(&mut req, 16);
        buf_put_slice(&mut req, &[1u8; 16]);
        buf_u32(&mut req, 8);
        buf_put_slice(&mut req, &[2u8; 8]);

        let mut idx = 0u32;
        let mut hp = ptr::null_mut();
        let mut none_arena = MnArena::default();
        assert_eq!(
            unsafe {
                mn_unpack_request(
                    desc.as_ptr(),
                    1,
                    req.data.cast(),
                    req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut none_arena,
                )
            },
            MN_E_NOMEM
        );

        let mut low = [0u8; 4096];
        let mut arena = MnArena {
            low: low.as_mut_ptr(),
            low_cap: low.len(),
            ..Default::default()
        };
        assert_eq!(
            unsafe {
                mn_unpack_request(
                    desc.as_ptr(),
                    1,
                    req.data.cast(),
                    req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut arena,
                )
            },
            0
        );
        let first_str_ptr = unsafe { (*hp.cast::<W64Params>()).str_ptr };
        assert_eq!(first_str_ptr, low.as_ptr() as usize as u32);
        assert!(arena.low_used > 0);

        unsafe { mn_arena_free(&raw mut arena) };
        assert_eq!(arena.low_used, 0);
        assert_eq!(arena.low, low.as_mut_ptr());
        assert_eq!(arena.low_cap, low.len());

        assert_eq!(
            unsafe {
                mn_unpack_request(
                    desc.as_ptr(),
                    1,
                    req.data.cast(),
                    req.len,
                    &raw mut idx,
                    &raw mut hp,
                    &raw mut arena,
                )
            },
            0
        );
        assert_eq!(unsafe { (*hp.cast::<W64Params>()).str_ptr }, first_str_ptr);
        unsafe {
            mn_arena_free(&raw mut arena);
            mn_buf_free(&raw mut req);
        }

        // Checksum + handshake discrimination.
        let c1 = unsafe { mn_table_checksum(desc.as_ptr(), 1) };
        let mut changed = w64_fields;
        changed[1].size_offset += 1;
        let desc2 = [MnCallDesc {
            name: c"w64".as_ptr(),
            params_size: size_of::<W64Params>() as u32,
            nfields: 3,
            fields: changed.as_ptr(),
        }];
        let c2 = unsafe { mn_table_checksum(desc2.as_ptr(), 1) };
        assert_ne!(c1, c2);

        let full = 0x1234_abcd;
        let wow = 0x5e95_21af;
        let mut only32 = -1;
        assert_eq!(
            unsafe {
                mn_handshake_accept(mn_handshake_value(full, wow, 0), full, wow, &raw mut only32)
            },
            1
        );
        assert_eq!(only32, 0);
        assert_eq!(
            unsafe {
                mn_handshake_accept(mn_handshake_value(full, wow, 1), full, wow, &raw mut only32)
            },
            1
        );
        assert_eq!(only32, 1);
        assert_eq!(
            unsafe { mn_handshake_accept(wow, full, wow, &raw mut only32) },
            0
        );
    }
}
