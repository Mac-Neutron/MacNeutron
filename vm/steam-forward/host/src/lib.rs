use std::ffi::{c_char, c_void};
use std::mem::size_of;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

pub const MN_MAGIC: u32 = 0x4653_4e4d; // "MNSF"
pub const MN_NULL: u32 = 0xffff_ffff;
pub const MN_MAX_MESSAGE: usize = 64 << 20;
pub const MN_WOW64: u32 = 0x8000_0000;
pub const TEMP_PATH_BUFFER_LENGTH: usize = 4096;

pub const MN_REG_SET_VALUE: u16 = 1;
pub const MN_HANDSHAKE_WOW64_ONLY: u32 = 0x3262_6e6d; // "mnb2"

pub const MN_STR_IN: u8 = 1;
pub const MN_FIXED: u8 = 2;
pub const MN_BUF: u8 = 3;
pub const MN_UNSUPPORTED: u8 = 4;
pub const MN_RET_BUF: u8 = 5;

pub const MN_IN_ONLY: u8 = 1;
pub const MN_INNER: u8 = 2;
pub const MN_COUNT_PTR: u8 = 4;
pub const MN_PTR32: u8 = 8;
pub const MN_CAP: u8 = 16;

pub const MN_E_UNSUPPORTED: i32 = -1;
pub const MN_E_FORMAT: i32 = -2;
pub const MN_E_TOO_BIG: i32 = -3;
pub const MN_E_MISMATCH: i32 = -4;
pub const MN_E_NOMEM: i32 = -5;

pub const COUNT_PTR_PREFIX: usize = 16;

pub const LOW_BASE: usize = 0x2000_0000;
pub const LOW_SLOT: usize = MN_MAX_MESSAGE + (4 << 20);
pub const LOW_SLOTS: usize = 32;
pub const LOW_HDR_BYTES: usize = 1 << 20;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnReqHdr {
    pub magic: u32,
    pub index: u32,
    pub len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnRepHdr {
    pub magic: u32,
    pub status: u32,
    pub len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnRegHdr {
    pub kind: u16,
    pub reserved: u16,
    pub rtype: u32,
    pub key_len: u32,
    pub name_len: u32,
    pub data_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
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

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnCallDesc {
    pub name: *const c_char,
    pub params_size: u32,
    pub nfields: u16,
    pub fields: *const MnField,
}

// SAFETY: Generated `MnCallDesc` tables (`descriptors.c`) are immutable static data for the process lifetime.
unsafe impl Sync for MnCallDesc {}
// SAFETY: Generated `MnCallDesc` tables (`descriptors.c`) are immutable static data for the process lifetime.
unsafe impl Send for MnCallDesc {}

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

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnRegLog {
    pub entries: MnBuf,
    pub count: u32,
}

#[derive(Default)]
pub struct RegLogGuard(pub MnRegLog);

impl Drop for RegLogGuard {
    fn drop(&mut self) {
        if !self.0.entries.data.is_null() {
            // SAFETY: `entries.data` was allocated by `mn-steam-ntdll` via `libc::realloc`.
            unsafe {
                libc::free(self.0.entries.data.cast());
            }
            self.0.entries.data = ptr::null_mut();
            self.0.entries.len = 0;
            self.0.entries.cap = 0;
        }
    }
}

pub struct HostArena<'a> {
    heap: Vec<Vec<u128>>,
    low: Option<&'a mut [u8]>,
    low_used: usize,
}

impl<'a> HostArena<'a> {
    pub fn new(low: Option<&'a mut [u8]>) -> Self {
        Self {
            heap: Vec::new(),
            low,
            low_used: 0,
        }
    }

    pub fn reset_low(&mut self) {
        self.low_used = 0;
    }

    pub fn alloc(&mut self, n: usize, low: bool) -> Result<*mut u8, i32> {
        if low {
            let Some(buf) = self.low.as_mut() else {
                return Err(MN_E_NOMEM);
            };
            let at = (self.low_used + 15) & !15usize;
            if at > buf.len() || n > buf.len() - at {
                return Err(MN_E_NOMEM);
            }
            buf[at..at + n].fill(0);
            self.low_used = at + n;
            return Ok(buf[at..].as_mut_ptr());
        }
        let words = n.div_ceil(16).max(1);
        let mut block = vec![0u128; words];
        let ptr = block.as_mut_ptr().cast::<u8>();
        self.heap.push(block);
        Ok(ptr)
    }
}

pub struct LowPool {
    region: *mut u8,
    total_size: usize,
    busy: Mutex<u32>,
    freed: Condvar,
}

// SAFETY: `region` is an anonymous `mmap` divided into disjoint `LOW_SLOT` regions synchronized by `busy: Mutex<u32>`.
// The first `LOW_HDR_BYTES` header is only used as `g_tmppath` by `steamclient_init`.
unsafe impl Send for LowPool {}
// SAFETY: Disjoint slots are exclusively owned while their bit in `busy` is set.
unsafe impl Sync for LowPool {}

pub struct LowSlotGuard<'a> {
    pool: &'a LowPool,
    slot: usize,
}

impl<'a> LowSlotGuard<'a> {
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        let ptr = self.pool.slot_ptr(self.slot);
        // SAFETY: `self.slot` is exclusively leased by this guard for `LOW_SLOT` bytes.
        unsafe { std::slice::from_raw_parts_mut(ptr, LOW_SLOT) }
    }
}

impl Drop for LowSlotGuard<'_> {
    fn drop(&mut self) {
        self.pool.give(self.slot);
    }
}

impl LowPool {
    pub fn init() -> Result<Self, String> {
        let total_size = LOW_HDR_BYTES + LOW_SLOTS * LOW_SLOT;
        // SAFETY: `MAP_PRIVATE | MAP_ANON | MAP_FIXED` at `LOW_BASE` mirrors `host.c` `low_init`.
        let p = unsafe {
            libc::mmap(
                LOW_BASE as *mut c_void,
                total_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self {
            region: p.cast::<u8>(),
            total_size,
            busy: Mutex::new(0),
            freed: Condvar::new(),
        })
    }

    pub fn hdr_ptr(&self) -> *mut u8 {
        self.region
    }

    fn slot_ptr(&self, slot: usize) -> *mut u8 {
        // SAFETY: `slot < LOW_SLOTS` and `region` spans `LOW_HDR_BYTES + LOW_SLOTS * LOW_SLOT`.
        unsafe { self.region.add(LOW_HDR_BYTES + slot * LOW_SLOT) }
    }

    pub fn take(&self) -> LowSlotGuard<'_> {
        let mut guard = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *guard != u32::MAX {
                let slot = (!*guard).trailing_zeros() as usize;
                *guard |= 1u32 << slot;
                return LowSlotGuard { pool: self, slot };
            }
            guard = self.freed.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn give(&self, slot: usize) {
        // SAFETY: `slot` is exclusively owned until its bit in `busy` is cleared below.
        unsafe {
            libc::madvise(self.slot_ptr(slot).cast(), LOW_SLOT, libc::MADV_FREE);
        }
        let mut guard = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        *guard &= !(1u32 << slot);
        self.freed.notify_one();
    }
}

impl Drop for LowPool {
    fn drop(&mut self) {
        // SAFETY: `region` was mapped with `total_size` bytes in `LowPool::init`.
        unsafe {
            libc::munmap(self.region.cast(), self.total_size);
        }
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn left(&self) -> usize {
        self.bytes.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], i32> {
        if n > self.bytes.len() {
            return Err(MN_E_FORMAT);
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }

    fn take_u32(&mut self) -> Result<u32, i32> {
        let p = self.take(4)?;
        Ok(u32::from_ne_bytes([p[0], p[1], p[2], p[3]]))
    }
}

fn fields_of(d: &MnCallDesc) -> &[MnField] {
    if d.nfields == 0 || d.fields.is_null() {
        &[]
    } else {
        // SAFETY: `d.fields` points to `d.nfields` static `MnField` entries.
        unsafe { std::slice::from_raw_parts(d.fields, d.nfields as usize) }
    }
}

fn is_ptr32(f: &MnField) -> bool {
    (f.flags & MN_PTR32) != 0
}

unsafe fn get_ptr(base: *const u8, off: u16, ptr32: bool) -> *mut u8 {
    // SAFETY: Caller ensures `base + off` is valid for 4 (if `ptr32`) or `size_of::<usize>()` bytes.
    unsafe {
        let src = base.add(off as usize);
        if ptr32 {
            let mut b = [0u8; 4];
            ptr::copy_nonoverlapping(src, b.as_mut_ptr(), 4);
            u32::from_ne_bytes(b) as usize as *mut u8
        } else {
            let mut b = [0u8; size_of::<usize>()];
            ptr::copy_nonoverlapping(src, b.as_mut_ptr(), size_of::<usize>());
            usize::from_ne_bytes(b) as *mut u8
        }
    }
}

unsafe fn set_ptr(base: *mut u8, off: u16, val: *mut u8, ptr32: bool) {
    // SAFETY: Caller ensures `base + off` is valid for 4 (if `ptr32`) or `size_of::<usize>()` bytes.
    unsafe {
        let dst = base.add(off as usize);
        if ptr32 {
            let w = (val as usize as u32).to_ne_bytes();
            ptr::copy_nonoverlapping(w.as_ptr(), dst, 4);
        } else {
            let w = (val as usize).to_ne_bytes();
            ptr::copy_nonoverlapping(w.as_ptr(), dst, size_of::<usize>());
        }
    }
}

unsafe fn get_count(base: *const u8, off: u16, width: u8) -> u64 {
    // SAFETY: Caller ensures `base + off` is valid for `width` bytes.
    unsafe {
        let p = base.add(off as usize);
        match width {
            1 => {
                let v = (*p) as i8;
                if v < 0 {
                    0
                } else {
                    v as u64
                }
            }
            2 => {
                let mut b = [0u8; 2];
                ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 2);
                let v = i16::from_ne_bytes(b);
                if v < 0 {
                    0
                } else {
                    v as u64
                }
            }
            4 => {
                let mut b = [0u8; 4];
                ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 4);
                let v = i32::from_ne_bytes(b);
                if v < 0 {
                    0
                } else {
                    v as u64
                }
            }
            8 => {
                let mut b = [0u8; 8];
                ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 8);
                u64::from_ne_bytes(b)
            }
            _ => 0,
        }
    }
}

unsafe fn ptr_count(params: *const u8, f: &MnField) -> u64 {
    // SAFETY: `params` is a valid params buffer; `p` (when non-null) points to a `u32` count.
    unsafe {
        let p = get_ptr(params, f.size_offset, is_ptr32(f));
        if p.is_null() {
            return 0;
        }
        let mut b = [0u8; 4];
        ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 4);
        u64::from(u32::from_ne_bytes(b))
    }
}

unsafe fn request_bytes(copy: *const u8) -> u32 {
    // SAFETY: `copy` was allocated with `COUNT_PTR_PREFIX` bytes immediately preceding it.
    unsafe {
        let mut b = [0u8; 4];
        ptr::copy_nonoverlapping(copy.sub(COUNT_PTR_PREFIX), b.as_mut_ptr(), 4);
        u32::from_ne_bytes(b)
    }
}

unsafe fn inner_count(pointee: *const u8, f: &MnField) -> i32 {
    // SAFETY: Caller ensures `pointee + f.inner_size` is valid for 4 bytes.
    unsafe {
        let mut b = [0u8; 4];
        ptr::copy_nonoverlapping(pointee.add(f.inner_size as usize), b.as_mut_ptr(), 4);
        i32::from_ne_bytes(b).max(0)
    }
}

unsafe fn field_bytes(f: &MnField, params: *const u8, pointee: *const u8) -> Result<usize, i32> {
    match f.kind {
        MN_STR_IN => {
            // SAFETY: Caller guarantees `pointee` points to a NUL-terminated string within `MN_MAX_MESSAGE`.
            let slice = unsafe { std::slice::from_raw_parts(pointee, MN_MAX_MESSAGE) };
            let Some(n) = slice.iter().position(|&b| b == 0) else {
                return Err(MN_E_TOO_BIG);
            };
            Ok(n + 1)
        }
        MN_FIXED => Ok(f.size as usize),
        MN_BUF => {
            // SAFETY: Caller ensures `params` holds valid count fields / pointers.
            let count = unsafe {
                if (f.flags & MN_COUNT_PTR) != 0 {
                    ptr_count(params, f)
                } else {
                    get_count(params, f.size_offset, f.size_width)
                }
            };
            let elem = u64::from(f.size);
            if elem != 0 && count > (MN_MAX_MESSAGE as u64) / elem {
                return Err(MN_E_TOO_BIG);
            }
            Ok((count * elem) as usize)
        }
        _ => Err(MN_E_UNSUPPORTED),
    }
}

unsafe fn get_ubuf(base: *const u8, off: u16) -> (u64, u64) {
    // SAFETY: Caller ensures `base + off` is valid for 16 bytes (`struct u_buffer`).
    unsafe {
        let mut p = [0u8; 8];
        let mut l = [0u8; 8];
        ptr::copy_nonoverlapping(base.add(off as usize), p.as_mut_ptr(), 8);
        ptr::copy_nonoverlapping(base.add(off as usize + 8), l.as_mut_ptr(), 8);
        (u64::from_ne_bytes(p), u64::from_ne_bytes(l))
    }
}

pub fn unpack_request(
    descs: &[MnCallDesc],
    msg: &[u8],
    arena: &mut HostArena<'_>,
) -> Result<(u32, *mut u8), i32> {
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
    let fields = fields_of(d);
    for f in fields {
        if f.kind == MN_UNSUPPORTED {
            return Err(MN_E_UNSUPPORTED);
        }
    }

    let psize = d.params_size as usize;
    let pb = c.take(psize)?;
    let params = arena.alloc(psize, false)?;
    // SAFETY: `params` was just allocated with at least `psize` bytes.
    unsafe {
        ptr::copy_nonoverlapping(pb.as_ptr(), params, psize);
    }

    for f in fields {
        if f.kind == MN_RET_BUF {
            continue;
        }
        let ptr_width = if is_ptr32(f) { 4 } else { size_of::<usize>() };
        if (f.offset as usize) + ptr_width > psize {
            return Err(MN_E_FORMAT);
        }
        let n = c.take_u32()?;
        if n == MN_NULL {
            // SAFETY: Bounds checked above.
            unsafe {
                set_ptr(params, f.offset, ptr::null_mut(), is_ptr32(f));
            }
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
            // SAFETY: `params` has `psize` bytes; `field_bytes` for non-`MN_STR_IN` does not read pointee.
            let expected =
                unsafe { field_bytes(f, params, ptr::null()) }.map_err(|_| MN_E_FORMAT)?;
            if n_usize != expected {
                return Err(MN_E_FORMAT);
            }
        }

        let copy = if (f.flags & (MN_COUNT_PTR | MN_CAP)) != 0 {
            let block = arena.alloc(COUNT_PTR_PREFIX + n_usize, is_ptr32(f))?;
            // SAFETY: `block` has `COUNT_PTR_PREFIX + n_usize` bytes; store request byte length at offset 0.
            unsafe {
                ptr::copy_nonoverlapping(n.to_ne_bytes().as_ptr(), block, 4);
                block.add(COUNT_PTR_PREFIX)
            }
        } else {
            arena.alloc(n_usize, is_ptr32(f))?
        };
        // SAFETY: `copy` has `n_usize` bytes; `params + f.offset` is within `psize`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), copy, n_usize);
            set_ptr(params, f.offset, copy, is_ptr32(f));
        }

        if (f.flags & MN_INNER) != 0 {
            if (f.inner_ptr as usize) + ptr_width > n_usize || (f.inner_size as usize) + 4 > n_usize
            {
                return Err(MN_E_FORMAT);
            }
            let m = c.take_u32()?;
            if m == MN_NULL {
                // SAFETY: `copy` has `n_usize` bytes and `inner_ptr` bounds were checked above.
                unsafe {
                    set_ptr(copy, f.inner_ptr, ptr::null_mut(), is_ptr32(f));
                }
                continue;
            }
            let m_usize = m as usize;
            let isrc = c.take(m_usize)?;
            // SAFETY: `inner_size` bounds were checked above.
            let want = unsafe { inner_count(copy, f) };
            if m_usize != want as usize {
                return Err(MN_E_FORMAT);
            }
            let icopy = arena.alloc(m_usize, is_ptr32(f))?;
            // SAFETY: `icopy` has `m_usize` bytes; `inner_ptr` bounds were checked above.
            unsafe {
                ptr::copy_nonoverlapping(isrc.as_ptr(), icopy, m_usize);
                set_ptr(copy, f.inner_ptr, icopy, is_ptr32(f));
            }
        }
    }

    if c.left() != 0 {
        return Err(MN_E_FORMAT);
    }

    for f in fields {
        if (f.flags & MN_COUNT_PTR) == 0 {
            continue;
        }
        // SAFETY: `params` is valid; check that any non-null `MN_COUNT_PTR` buffer has a valid count pointer matching its request length.
        unsafe {
            let buf = get_ptr(params, f.offset, is_ptr32(f));
            if buf.is_null() {
                continue;
            }
            let ptr_width = if is_ptr32(f) { 4 } else { size_of::<usize>() };
            if (f.size_offset as usize) + ptr_width > psize {
                return Err(MN_E_FORMAT);
            }
            if get_ptr(params, f.size_offset, is_ptr32(f)).is_null() {
                return Err(MN_E_FORMAT);
            }
            let cnt = ptr_count(params, f);
            let Some(bytes) = cnt.checked_mul(u64::from(f.size)) else {
                return Err(MN_E_FORMAT);
            };
            if bytes != u64::from(request_bytes(buf)) {
                return Err(MN_E_FORMAT);
            }
        }
    }

    Ok((call, params))
}

fn push_checked(out: &mut Vec<u8>, data: &[u8]) -> Result<(), i32> {
    let max_total = MN_MAX_MESSAGE + size_of::<MnRepHdr>();
    let Some(new_len) = out.len().checked_add(data.len()) else {
        return Err(MN_E_TOO_BIG);
    };
    if new_len > max_total {
        return Err(MN_E_TOO_BIG);
    }
    out.extend_from_slice(data);
    Ok(())
}

/// # Safety
/// `host_params` must be valid for `d.params_size` bytes with valid unpacked host pointers as produced by `unpack_request`.
pub unsafe fn pack_reply(
    d: &MnCallDesc,
    status: u32,
    host_params: *const u8,
    log: Option<&MnRegLog>,
    out: &mut Vec<u8>,
) -> Result<(), i32> {
    out.clear();
    let hdr_size = size_of::<MnRepHdr>();
    let res = (|| -> Result<(), i32> {
        let hdr = MnRepHdr {
            magic: MN_MAGIC,
            status,
            len: 0,
        };
        // SAFETY: `MnRepHdr` is plain `#[repr(C)]` integers.
        let hdr_bytes =
            unsafe { std::slice::from_raw_parts((&raw const hdr).cast::<u8>(), hdr_size) };
        push_checked(out, hdr_bytes)?;
        let psize = d.params_size as usize;
        let params_slice = if psize == 0 {
            &[]
        } else {
            // SAFETY: `host_params` holds `d.params_size` bytes.
            unsafe { std::slice::from_raw_parts(host_params, psize) }
        };
        push_checked(out, params_slice)?;

        for f in fields_of(d) {
            if f.kind == MN_RET_BUF {
                // SAFETY: `host_params + f.offset` holds a 16-byte `u_buffer`.
                let (ptr_val, len_val) = unsafe { get_ubuf(host_params, f.offset) };
                if ptr_val == 0 || len_val == 0 {
                    push_checked(out, &MN_NULL.to_ne_bytes())?;
                } else if len_val > MN_MAX_MESSAGE as u64 {
                    return Err(MN_E_TOO_BIG);
                } else {
                    push_checked(out, &(len_val as u32).to_ne_bytes())?;
                    // SAFETY: Callee returned a valid `(ptr, len)` buffer of `len_val` bytes.
                    let slice = unsafe {
                        std::slice::from_raw_parts(ptr_val as usize as *const u8, len_val as usize)
                    };
                    push_checked(out, slice)?;
                }
                continue;
            }
            // SAFETY: `host_params` is valid; `f.offset` is within `d.params_size`.
            let p = unsafe { get_ptr(host_params, f.offset, is_ptr32(f)) };
            if p.is_null() || (f.flags & MN_IN_ONLY) != 0 {
                continue;
            }
            let n = if (f.flags & (MN_COUNT_PTR | MN_CAP)) != 0 {
                // SAFETY: `p` was allocated with `COUNT_PTR_PREFIX` in `unpack_request`.
                unsafe { request_bytes(p) as usize }
            } else {
                // SAFETY: `p` and `host_params` hold valid pointee / count bytes.
                unsafe { field_bytes(f, host_params, p) }?
            };
            push_checked(out, &(n as u32).to_ne_bytes())?;
            let p_slice = if n == 0 {
                &[]
            } else {
                // SAFETY: `p` points to at least `n` bytes.
                unsafe { std::slice::from_raw_parts(p, n) }
            };
            push_checked(out, p_slice)?;

            if (f.flags & MN_INNER) != 0 {
                // SAFETY: `p` holds `inner_ptr` and `inner_size`.
                let inner = unsafe { get_ptr(p, f.inner_ptr, is_ptr32(f)) };
                // SAFETY: `p` holds `inner_size`.
                let m = unsafe { inner_count(p, f) } as usize;
                if inner.is_null() {
                    push_checked(out, &MN_NULL.to_ne_bytes())?;
                } else {
                    push_checked(out, &(m as u32).to_ne_bytes())?;
                    let inner_slice = if m == 0 {
                        &[]
                    } else {
                        // SAFETY: `inner` points to `m` bytes.
                        unsafe { std::slice::from_raw_parts(inner, m) }
                    };
                    push_checked(out, inner_slice)?;
                }
            }
        }

        let reg_count = log.map_or(0, |l| l.count);
        push_checked(out, &reg_count.to_ne_bytes())?;
        if let Some(l) = log {
            if l.entries.len > 0 && !l.entries.data.is_null() {
                // SAFETY: `l.entries.data` is valid for `l.entries.len` bytes.
                let entries = unsafe { std::slice::from_raw_parts(l.entries.data, l.entries.len) };
                push_checked(out, entries)?;
            }
        }
        Ok(())
    })();

    if let Err(e) = res {
        out.clear();
        return Err(e);
    }
    let body_len = (out.len() - hdr_size) as u32;
    out[8..12].copy_from_slice(&body_len.to_ne_bytes());
    Ok(())
}

fn fnv(mut h: u32, v: u64) -> u32 {
    for i in 0..8 {
        h ^= ((v >> (8 * i)) & 0xff) as u32;
        h = h.wrapping_mul(16_777_619);
    }
    h
}

pub fn table_checksum(descs: &[MnCallDesc]) -> u32 {
    let mut h = 2_166_136_261u32;
    for d in descs {
        h = fnv(h, u64::from(d.params_size));
        h = fnv(h, u64::from(d.nfields));
        for f in fields_of(d) {
            h = fnv(h, u64::from(f.offset));
            h = fnv(h, u64::from(f.kind));
            h = fnv(h, u64::from(f.flags));
            h = fnv(h, u64::from(f.size));
            h = fnv(h, u64::from(f.size_offset));
            h = fnv(h, u64::from(f.size_width));
            h = fnv(h, u64::from(f.inner_ptr));
            h = fnv(h, u64::from(f.inner_size));
        }
    }
    h
}

pub fn tables_checksum(calls: &[MnCallDesc], calls_wow64: &[MnCallDesc]) -> u32 {
    table_checksum(calls) ^ table_checksum(calls_wow64).wrapping_mul(16_777_619)
}

pub fn handshake_value(full: u32, wow64: u32, wow64_only: bool) -> u32 {
    if wow64_only {
        wow64.wrapping_mul(16_777_619) ^ MN_HANDSHAKE_WOW64_ONLY
    } else {
        full
    }
}

/// Returns `Some(wow64_only)` if accepted, or `None` if rejected.
pub fn handshake_accept(theirs: u32, full: u32, wow64: u32) -> Option<bool> {
    if theirs == full {
        Some(false)
    } else if theirs == handshake_value(full, wow64, true) {
        Some(true)
    } else {
        None
    }
}

pub fn read_full(fd: RawFd, buf: &mut [u8]) -> std::io::Result<()> {
    let mut got = 0usize;
    while got < buf.len() {
        // SAFETY: `fd` is a valid file descriptor; `buf[got..]` has `buf.len() - got` writable bytes.
        let r = unsafe { libc::read(fd, buf[got..].as_mut_ptr().cast(), buf.len() - got) };
        if r > 0 {
            got += r as usize;
        } else if r == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        } else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
    Ok(())
}

pub fn write_full(fd: RawFd, buf: &[u8]) -> std::io::Result<()> {
    let mut put = 0usize;
    while put < buf.len() {
        // SAFETY: `fd` is a valid file descriptor; `buf[put..]` has `buf.len() - put` readable bytes.
        let r = unsafe { libc::write(fd, buf[put..].as_ptr().cast(), buf.len() - put) };
        if r > 0 {
            put += r as usize;
        } else if r == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::WriteZero));
        } else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn serve_connection<D, R>(
    fd: OwnedFd,
    calls: &[MnCallDesc],
    calls_wow64: &[MnCallDesc],
    low_pool: Option<&LowPool>,
    has_wow64: bool,
    init_index: Option<u32>,
    tmppath: *mut u8,
    mut dispatch: D,
    mut set_reg_log: R,
) where
    D: FnMut(bool, u32, *mut u8) -> u32,
    R: FnMut(*mut MnRegLog),
{
    let raw_fd = fd.as_raw_fd();
    let mine = tables_checksum(calls, calls_wow64);
    let mut theirs_bytes = [0u8; 4];
    if read_full(raw_fd, &mut theirs_bytes).is_err() {
        return;
    }
    let theirs = u32::from_ne_bytes(theirs_bytes);
    let accepted = handshake_accept(theirs, mine, table_checksum(calls_wow64));
    let answer = if accepted.is_some() { theirs } else { mine };
    let write_err = write_full(raw_fd, &answer.to_ne_bytes()).is_err();
    let Some(only32) = accepted else {
        eprintln!("mn-steam-host: guest table {theirs:08x} differs from ours {mine:08x}");
        return;
    };
    if write_err {
        eprintln!("mn-steam-host: guest table {theirs:08x} differs from ours {mine:08x}");
        return;
    }

    let hdr_size = size_of::<MnReqHdr>();
    let mut rep = Vec::new();
    loop {
        let mut h_bytes = [0u8; size_of::<MnReqHdr>()];
        if read_full(raw_fd, &mut h_bytes).is_err() {
            break;
        }
        let h_magic = u32::from_ne_bytes([h_bytes[0], h_bytes[1], h_bytes[2], h_bytes[3]]);
        let h_index = u32::from_ne_bytes([h_bytes[4], h_bytes[5], h_bytes[6], h_bytes[7]]);
        let h_len = u32::from_ne_bytes([h_bytes[8], h_bytes[9], h_bytes[10], h_bytes[11]]);
        if h_magic != MN_MAGIC || (h_len as usize) > MN_MAX_MESSAGE {
            eprintln!("mn-steam-host: bad header");
            break;
        }
        let mut msg = vec![0u8; hdr_size + h_len as usize];
        msg[..hdr_size].copy_from_slice(&h_bytes);
        if read_full(raw_fd, &mut msg[hdr_size..]).is_err() {
            break;
        }
        let wow64 = (h_index & MN_WOW64) != 0;
        if only32 && !wow64 {
            eprintln!("mn-steam-host: a 64-bit call from a 32-bit guest");
            break;
        }

        let mut slot_guard = if wow64 {
            if !has_wow64 {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "mn-steam-host: 32-bit calls can't run (unavailable): closing their connections"
                    );
                }
                break;
            }
            let Some(pool) = low_pool else {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "mn-steam-host: 32-bit calls can't run (unavailable): closing their connections"
                    );
                }
                break;
            };
            Some(pool.take())
        } else {
            None
        };

        let table = if wow64 { calls_wow64 } else { calls };
        let mut arena = HostArena::new(slot_guard.as_mut().map(|g| g.as_bytes_mut()));
        let unpacked = unpack_request(table, &msg, &mut arena);
        drop(msg);
        let (index, params) = match unpacked {
            Ok(v) => v,
            Err(r) => {
                eprintln!("mn-steam-host: malformed request ({r}), closing");
                break;
            }
        };

        if Some(index) == init_index {
            if wow64 {
                if let Some(pool) = low_pool {
                    if table[index as usize].params_size >= 4 {
                        // SAFETY: `params` has at least 4 bytes; `g_tmppath` is at offset 0 of `wow64_steamclient_init_params`.
                        unsafe {
                            let val = (pool.hdr_ptr() as usize as u32).to_ne_bytes();
                            ptr::copy_nonoverlapping(val.as_ptr(), params, 4);
                        }
                    }
                }
            } else if !tmppath.is_null() && table[index as usize].params_size >= 8 {
                // SAFETY: `params` has at least 8 bytes; `g_tmppath` is at offset 0 of `steamclient_init_params`.
                unsafe {
                    let val = (tmppath as usize as u64).to_ne_bytes();
                    ptr::copy_nonoverlapping(val.as_ptr(), params, 8);
                }
            }
        }

        let mut reg_log = RegLogGuard::default();
        set_reg_log(&mut reg_log.0);
        let status = dispatch(wow64, index, params);
        set_reg_log(ptr::null_mut());

        // SAFETY: `params` was produced by `unpack_request` and `reg_log.0` was populated on this thread.
        let pack_res = unsafe {
            pack_reply(
                &table[index as usize],
                status,
                params,
                Some(&reg_log.0),
                &mut rep,
            )
        };
        drop(reg_log);
        drop(arena);
        drop(slot_guard);
        if pack_res.is_err() || write_full(raw_fd, &rep).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use std::os::fd::FromRawFd;

    #[repr(C, packed)]
    struct StrParams {
        ret: i32,
        name: *const c_char,
    }

    #[repr(C, packed)]
    struct PropParams {
        iface: u64,
        ret: i8,
        def: i32,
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

    fn make_req(index: u32, params: &[u8], fields: &[&[u8]]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(params);
        for f in fields {
            body.extend_from_slice(f);
        }
        let mut msg = Vec::new();
        msg.extend_from_slice(&MN_MAGIC.to_ne_bytes());
        msg.extend_from_slice(&index.to_ne_bytes());
        msg.extend_from_slice(&(body.len() as u32).to_ne_bytes());
        msg.extend_from_slice(&body);
        msg
    }

    fn field_bytes_chunk(data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(data.len() as u32).to_ne_bytes());
        v.extend_from_slice(data);
        v
    }

    #[test]
    fn checksum_and_handshake_logic() {
        let str_fields = [MnField {
            offset: offset_of!(StrParams, name) as u16,
            kind: MN_STR_IN,
            flags: MN_IN_ONLY,
            ..Default::default()
        }];
        let descs = [MnCallDesc {
            name: c"str".as_ptr(),
            params_size: size_of::<StrParams>() as u32,
            nfields: 1,
            fields: str_fields.as_ptr(),
        }];
        let c1 = table_checksum(&descs);
        let mut changed = str_fields;
        changed[0].offset += 1;
        let descs2 = [MnCallDesc {
            name: c"str".as_ptr(),
            params_size: size_of::<StrParams>() as u32,
            nfields: 1,
            fields: changed.as_ptr(),
        }];
        assert_eq!(c1, table_checksum(&descs));
        assert_ne!(c1, table_checksum(&descs2));

        let full = 0x1234_abcd;
        let wow = 0x5e95_21af;
        assert_eq!(
            handshake_accept(handshake_value(full, wow, false), full, wow),
            Some(false)
        );
        assert_eq!(
            handshake_accept(handshake_value(full, wow, true), full, wow),
            Some(true)
        );
        assert_ne!(handshake_value(full, wow, true), full);
        assert_eq!(handshake_accept(full ^ 1, full, wow), None);
        assert_eq!(handshake_accept(wow, full, wow), None);
    }

    #[test]
    fn unpack_pack_64bit_all_shapes_and_truncated_count_ptr() {
        let str_fields = [MnField {
            offset: offset_of!(StrParams, name) as u16,
            kind: MN_STR_IN,
            flags: MN_IN_ONLY,
            ..Default::default()
        }];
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
                flags: 0,
                size: 4,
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
        let retbuf_fields = [MnField {
            offset: offset_of!(RetBufParams, ptr) as u16,
            kind: MN_RET_BUF,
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
                name: c"prop".as_ptr(),
                params_size: size_of::<PropParams>() as u32,
                nfields: 3,
                fields: prop_fields.as_ptr(),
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
                name: c"retbuf".as_ptr(),
                params_size: size_of::<RetBufParams>() as u32,
                nfields: 1,
                fields: retbuf_fields.as_ptr(),
            },
        ];

        // 1) MN_STR_IN
        {
            let p = StrParams {
                ret: 0,
                name: ptr::null(),
            };
            let pbytes = unsafe {
                std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<StrParams>())
            };
            let req = make_req(0, pbytes, &[&field_bytes_chunk(b"SteamClient017\0")]);
            let mut arena = HostArena::new(None);
            let (idx, hp) = unpack_request(&descs, &req, &mut arena).unwrap();
            assert_eq!(idx, 0);
            unsafe {
                let s = &mut *hp.cast::<StrParams>();
                let cstr = std::ffi::CStr::from_ptr(s.name);
                assert_eq!(cstr.to_bytes(), b"SteamClient017");
                s.ret = 14;
            }
            let mut rep = Vec::new();
            unsafe { pack_reply(&descs[0], 0, hp, None, &mut rep).unwrap() };
            assert_eq!(
                rep.len(),
                size_of::<MnRepHdr>() + size_of::<StrParams>() + 4
            );
            let body_len = u32::from_ne_bytes(rep[8..12].try_into().unwrap());
            assert_eq!(body_len as usize, size_of::<StrParams>() + 4);
        }

        // 2) MN_COUNT_PTR inflated count by callee -> reply only sends original request byte count (8), not 17!
        {
            let p = PropParams {
                iface: 0x1111,
                ret: 0,
                def: 7,
                name: ptr::null(),
                buf: ptr::null_mut(),
                size: ptr::null_mut(),
            };
            let pbytes = unsafe {
                std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<PropParams>())
            };
            let req = make_req(
                1,
                pbytes,
                &[
                    &field_bytes_chunk(b"prop\0"),
                    &field_bytes_chunk(&[0u8; 8]),
                    &field_bytes_chunk(&8u32.to_ne_bytes()),
                ],
            );
            let mut arena = HostArena::new(None);
            let (idx, hp) = unpack_request(&descs, &req, &mut arena).unwrap();
            assert_eq!(idx, 1);
            unsafe {
                let s = &mut *hp.cast::<PropParams>();
                let val = b"hello, inventory!";
                ptr::copy_nonoverlapping(val.as_ptr(), s.buf, 8);
                *s.size = 17; // callee says 17 needed, larger than 8-byte buffer
                s.ret = 0;
            }
            let mut rep = Vec::new();
            unsafe { pack_reply(&descs[1], 0, hp, None, &mut rep).unwrap() };
            let off = size_of::<MnRepHdr>() + size_of::<PropParams>();
            let buf_len = u32::from_ne_bytes(rep[off..off + 4].try_into().unwrap());
            assert_eq!(buf_len, 8);
            assert_eq!(&rep[off + 4..off + 12], b"hello, i");
            let sz_off = off + 12;
            assert_eq!(
                u32::from_ne_bytes(rep[sz_off..sz_off + 4].try_into().unwrap()),
                4
            );
            assert_eq!(
                u32::from_ne_bytes(rep[sz_off + 4..sz_off + 8].try_into().unwrap()),
                17
            );
        }

        // 3) MN_CAP inflated size by callee -> reply sends original capacity (16) bytes
        {
            let p = CapParams {
                ret: 0,
                callback: ptr::null_mut(),
                size: 16,
            };
            let pbytes = unsafe {
                std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<CapParams>())
            };
            let req = make_req(2, pbytes, &[&field_bytes_chunk(&[0u8; 16])]);
            let mut arena = HostArena::new(None);
            let (_, hp) = unpack_request(&descs, &req, &mut arena).unwrap();
            unsafe {
                let c = &mut *hp.cast::<CapParams>();
                c.size = 40;
                c.ret = 1;
            }
            let mut rep = Vec::new();
            unsafe { pack_reply(&descs[2], 0, hp, None, &mut rep).unwrap() };
            let off = size_of::<MnRepHdr>() + size_of::<CapParams>();
            let len = u32::from_ne_bytes(rep[off..off + 4].try_into().unwrap());
            assert_eq!(len, 16);
        }

        // 4) MN_INNER
        {
            let msg = CbMsg {
                user: 1,
                id: 0,
                pub_ptr: ptr::null_mut(),
                cub: 12,
            };
            let mbytes = unsafe {
                std::slice::from_raw_parts((&raw const msg).cast::<u8>(), size_of::<CbMsg>())
            };
            let p = CbParams {
                cookie: 42,
                msg: ptr::null_mut(),
            };
            let pbytes = unsafe {
                std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<CbParams>())
            };
            let req = make_req(
                3,
                pbytes,
                &[
                    &field_bytes_chunk(mbytes),
                    &field_bytes_chunk(&[0xabu8; 12]),
                ],
            );
            let mut arena = HostArena::new(None);
            let (_, hp) = unpack_request(&descs, &req, &mut arena).unwrap();
            unsafe {
                let cp = &mut *hp.cast::<CbParams>();
                let hm = &mut *cp.msg;
                hm.id = 703;
                ptr::write_bytes(hm.pub_ptr, 0xcf, 12);
            }
            let mut rep = Vec::new();
            unsafe { pack_reply(&descs[3], 0, hp, None, &mut rep).unwrap() };
            let off = size_of::<MnRepHdr>() + size_of::<CbParams>() + 4 + size_of::<CbMsg>();
            let inner_len = u32::from_ne_bytes(rep[off..off + 4].try_into().unwrap());
            assert_eq!(inner_len, 12);
            assert_eq!(&rep[off + 4..off + 16], &[0xcfu8; 12]);
        }

        // 5) MN_RET_BUF
        {
            let p = RetBufParams {
                iface: 1,
                ptr: 0,
                len: 0,
            };
            let pbytes = unsafe {
                std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<RetBufParams>())
            };
            let req = make_req(4, pbytes, &[]);
            let mut arena = HostArena::new(None);
            let (_, hp) = unpack_request(&descs, &req, &mut arena).unwrap();
            static PERSONA: &[u8] = b"Persona\0";
            unsafe {
                let rp = &mut *hp.cast::<RetBufParams>();
                rp.ptr = PERSONA.as_ptr() as usize as u64;
                rp.len = PERSONA.len() as u64;
            }
            let mut rep = Vec::new();
            unsafe { pack_reply(&descs[4], 0, hp, None, &mut rep).unwrap() };
            let off = size_of::<MnRepHdr>() + size_of::<RetBufParams>();
            let rlen = u32::from_ne_bytes(rep[off..off + 4].try_into().unwrap());
            assert_eq!(rlen, 8);
            assert_eq!(&rep[off + 4..off + 12], PERSONA);
        }
    }

    #[test]
    fn wow64_ptr32_and_low_arena_checks() {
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
        let descs = [MnCallDesc {
            name: c"w64".as_ptr(),
            params_size: size_of::<W64Params>() as u32,
            nfields: 3,
            fields: w64_fields.as_ptr(),
        }];
        let p = W64Params {
            str_ptr: 0,
            buf_ptr: 0,
            n: 16,
            out_ptr: 0,
        };
        let pbytes = unsafe {
            std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<W64Params>())
        };
        let req = make_req(
            MN_WOW64,
            pbytes,
            &[
                &field_bytes_chunk(b"abc\0"),
                &field_bytes_chunk(&[1u8; 16]),
                &field_bytes_chunk(&[2u8; 8]),
            ],
        );

        // No low arena -> MN_E_NOMEM
        let mut none_arena = HostArena::new(None);
        assert_eq!(
            unpack_request(&descs, &req, &mut none_arena).unwrap_err(),
            MN_E_NOMEM
        );

        // Tiny low arena -> MN_E_NOMEM
        let mut tiny = [0u8; 16];
        let mut tiny_arena = HostArena::new(Some(&mut tiny));
        assert_eq!(
            unpack_request(&descs, &req, &mut tiny_arena).unwrap_err(),
            MN_E_NOMEM
        );

        // Sufficient low arena: verifies 32-bit pointer offsets and reset_low()
        let mut low = [0u8; 4096];
        let base_lo = low.as_ptr() as usize as u32;
        let mut arena = HostArena::new(Some(&mut low));
        let (idx, hp) = unpack_request(&descs, &req, &mut arena).unwrap();
        assert_eq!(idx, 0);
        unsafe {
            let w = &*hp.cast::<W64Params>();
            let (str_ptr, buf_ptr, out_ptr, n) = (w.str_ptr, w.buf_ptr, w.out_ptr, w.n);
            assert_eq!(str_ptr, base_lo);
            assert!(buf_ptr > str_ptr);
            assert!(out_ptr > buf_ptr);
            assert_eq!(n, 16);
        }
        arena.reset_low();
        let (_, hp2) = unpack_request(&descs, &req, &mut arena).unwrap();
        unsafe {
            let str_ptr2 = (*hp2.cast::<W64Params>()).str_ptr;
            assert_eq!(str_ptr2, base_lo);
        }
    }

    #[test]
    fn bad_requests_and_truncations_rejected() {
        let str_fields = [MnField {
            offset: offset_of!(StrParams, name) as u16,
            kind: MN_STR_IN,
            flags: MN_IN_ONLY,
            ..Default::default()
        }];
        let bad_fields = [MnField {
            offset: 0,
            kind: MN_UNSUPPORTED,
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
                name: c"bad".as_ptr(),
                params_size: 8,
                nfields: 1,
                fields: bad_fields.as_ptr(),
            },
        ];

        let p = StrParams {
            ret: 0,
            name: ptr::null(),
        };
        let pbytes = unsafe {
            std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<StrParams>())
        };
        let valid = make_req(0, pbytes, &[&field_bytes_chunk(b"hello\0")]);
        for n in 0..valid.len() {
            let mut arena = HostArena::new(None);
            assert_eq!(
                unpack_request(&descs, &valid[..n], &mut arena).unwrap_err(),
                MN_E_FORMAT
            );
        }

        // Bad magic
        let mut bad_magic = valid.clone();
        bad_magic[0] ^= 1;
        assert_eq!(
            unpack_request(&descs, &bad_magic, &mut HostArena::new(None)).unwrap_err(),
            MN_E_FORMAT
        );

        // Out-of-range index
        let mut bad_idx = valid.clone();
        bad_idx[4..8].copy_from_slice(&99u32.to_ne_bytes());
        assert_eq!(
            unpack_request(&descs, &bad_idx, &mut HostArena::new(None)).unwrap_err(),
            MN_E_FORMAT
        );

        // Unterminated string
        let no_nul = make_req(0, pbytes, &[&field_bytes_chunk(b"hello")]);
        assert_eq!(
            unpack_request(&descs, &no_nul, &mut HostArena::new(None)).unwrap_err(),
            MN_E_FORMAT
        );

        // Unsupported call
        let unsup = make_req(1, &[0u8; 8], &[]);
        assert_eq!(
            unpack_request(&descs, &unsup, &mut HostArena::new(None)).unwrap_err(),
            MN_E_UNSUPPORTED
        );
    }

    #[test]
    fn socketpair_serve_connection_roundtrip() {
        let str_fields = [MnField {
            offset: offset_of!(StrParams, name) as u16,
            kind: MN_STR_IN,
            flags: MN_IN_ONLY,
            ..Default::default()
        }];
        let calls = [MnCallDesc {
            name: c"str".as_ptr(),
            params_size: size_of::<StrParams>() as u32,
            nfields: 1,
            fields: str_fields.as_ptr(),
        }];
        let calls_wow64 = calls;

        let mut fds = [-1i32; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        let client_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let server_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        let server = std::thread::spawn(move || {
            serve_connection(
                server_fd,
                &calls,
                &calls_wow64,
                None,
                false,
                None,
                ptr::null_mut(),
                |_wow64, index, params| {
                    assert_eq!(index, 0);
                    unsafe {
                        let s = &mut *params.cast::<StrParams>();
                        let len = std::ffi::CStr::from_ptr(s.name).to_bytes().len();
                        s.ret = len as i32;
                    }
                    0
                },
                |_log| {},
            );
        });

        let cfd = client_fd.as_raw_fd();
        let mine = tables_checksum(&calls, &calls_wow64);
        write_full(cfd, &mine.to_ne_bytes()).unwrap();
        let mut ack = [0u8; 4];
        read_full(cfd, &mut ack).unwrap();
        assert_eq!(u32::from_ne_bytes(ack), mine);

        let p = StrParams {
            ret: 0,
            name: ptr::null(),
        };
        let pbytes = unsafe {
            std::slice::from_raw_parts((&raw const p).cast::<u8>(), size_of::<StrParams>())
        };
        let req = make_req(0, pbytes, &[&field_bytes_chunk(b"Roundtrip\0")]);
        write_full(cfd, &req).unwrap();

        let mut rep_hdr = [0u8; size_of::<MnRepHdr>()];
        read_full(cfd, &mut rep_hdr).unwrap();
        assert_eq!(
            u32::from_ne_bytes(rep_hdr[0..4].try_into().unwrap()),
            MN_MAGIC
        );
        assert_eq!(u32::from_ne_bytes(rep_hdr[4..8].try_into().unwrap()), 0);
        let body_len = u32::from_ne_bytes(rep_hdr[8..12].try_into().unwrap()) as usize;
        let mut body = vec![0u8; body_len];
        read_full(cfd, &mut body).unwrap();
        let ret = i32::from_ne_bytes(body[0..4].try_into().unwrap());
        assert_eq!(ret, 9);
        let reg_count = u32::from_ne_bytes(
            body[size_of::<StrParams>()..size_of::<StrParams>() + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(reg_count, 0);

        drop(client_fd);
        server.join().unwrap();
    }
}
