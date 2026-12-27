//! C-ABI structs, constants, and `i686 -malign-double` layout fidelity for `mn-metal-guest`.
//!
//! Every `uint64_t`, `int64_t`, `double`, `mn_handle`, `obj_handle_t`, and `sm50_ptr64_t`
//! inside C-ABI structs uses [`AlignU64`], [`AlignI64`], or [`AlignF64`] (`align(8)`) so
//! `i686-unknown-linux-gnu` matches clang `-malign-double` and `i686-w64-mingw32`.

#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, align_of, offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64};

/// 8-byte aligned `u64` matching `-malign-double` on i686 and natural alignment on 64-bit.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlignU64(pub u64);

/// 8-byte aligned `i64` matching `-malign-double` on i686 and natural alignment on 64-bit.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlignI64(pub i64);

/// 8-byte aligned `f64` matching `-malign-double` on i686 and natural alignment on 64-bit.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AlignF64(pub f64);

/// Cache-line (`_Alignas(64)`) `u64`.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Align64U64(pub u64);

/// Cache-line (`_Alignas(64)`) `u32`.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Align64U32(pub u32);

/// Cache-line (`_Alignas(64)`) `AtomicU64`.
#[repr(C, align(64))]
#[derive(Debug, Default)]
pub struct Align64AtomicU64(pub AtomicU64);

/// Cache-line (`_Alignas(64)`) `AtomicU32`.
#[repr(C, align(64))]
#[derive(Debug, Default)]
pub struct Align64AtomicU32(pub AtomicU32);

/// Apple Silicon cache-line (`_Alignas(128)`) `AtomicU64`.
#[repr(C, align(128))]
#[derive(Debug, Default)]
pub struct Align128AtomicU64(pub AtomicU64);

/// Apple Silicon cache-line (`_Alignas(128)`) `AtomicU32`.
#[repr(C, align(128))]
#[derive(Debug, Default)]
pub struct Align128AtomicU32(pub AtomicU32);

/// C-ABI `struct WMTMemoryPointer` / `struct WMTConstMemoryPointer`.
///
/// On 64-bit targets: 8 bytes, align 8 (`void *ptr`).
/// On 32-bit targets: 8 bytes, align 4 (`void *ptr; uint32_t high_part;`).
#[cfg(target_pointer_width = "64")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtMemPtr {
    pub raw: AlignU64,
}

/// C-ABI `struct WMTMemoryPointer` / `struct WMTConstMemoryPointer` on 32-bit targets.
#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtMemPtr {
    pub lo: u32,
    pub hi: u32,
}

impl WmtMemPtr {
    pub const ZERO: Self = Self::from_u64(0);

    #[inline]
    pub const fn from_u64(v: u64) -> Self {
        #[cfg(target_pointer_width = "64")]
        {
            Self { raw: AlignU64(v) }
        }
        #[cfg(target_pointer_width = "32")]
        {
            Self {
                lo: v as u32,
                hi: (v >> 32) as u32,
            }
        }
    }

    #[inline]
    pub fn from_ptr(p: *mut c_void) -> Self {
        Self::from_u64(p as usize as u64)
    }

    #[inline]
    pub const fn as_u64(&self) -> u64 {
        #[cfg(target_pointer_width = "64")]
        {
            self.raw.0
        }
        #[cfg(target_pointer_width = "32")]
        {
            (self.lo as u64) | ((self.hi as u64) << 32)
        }
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        #[cfg(target_pointer_width = "64")]
        {
            self.raw.0 as usize as *mut c_void
        }
        #[cfg(target_pointer_width = "32")]
        {
            self.lo as usize as *mut c_void
        }
    }

    #[inline]
    pub fn as_const_ptr(&self) -> *const c_void {
        self.as_ptr().cast_const()
    }

    #[inline]
    pub fn set_ptr(&mut self, p: *mut c_void) {
        #[cfg(target_pointer_width = "64")]
        {
            self.raw = AlignU64(p as usize as u64);
        }
        #[cfg(target_pointer_width = "32")]
        {
            self.lo = p as usize as u32;
            self.hi = 0;
        }
    }

    #[inline]
    pub fn set_const_ptr(&mut self, p: *const c_void) {
        self.set_ptr(p.cast_mut());
    }
}

// ---- proto.h & ring.h ----

pub const MN_CAPSET_DXMT: u32 = 24;
pub const MN_PAGE: usize = 16384;

pub const MN_RING_BYTES: usize = 1 << 20;
pub const MN_REPLY_BYTES: usize = 64 << 10;
pub const MN_RING_DATA: usize = 4096;
pub const MN_RING_REPLY: usize = MN_RING_DATA + MN_RING_BYTES;
pub const MN_RING_BLOB_BYTES: usize = (MN_RING_REPLY + MN_REPLY_BYTES).div_ceil(MN_PAGE) * MN_PAGE;
pub const MN_REC_MAX: u32 = (MN_RING_BYTES / 4) as u32;
pub const MN_MAX_RINGS: usize = 256;
pub const MN_ATTACHED: u32 = 0x4154_5441;

pub const MN_REC_SYNC: u32 = 0x8000_0000;
pub const MN_REC_SUBMIT: u32 = 0x4000_0000;
pub const MN_TRAP_BLOB_ID: u64 = 1u64 << 63;

pub const MN_CTRL_RING_ATTACH: u32 = 1;
pub const MN_CTRL_RING_DETACH: u32 = 2;
pub const MN_CTRL_WAKE: u32 = 3;
pub const MN_CTRL_WAIT: u32 = 4;
pub const MN_CTRL_PEEK: u32 = 5;
pub const MN_CTRL_NOTIFY_WAIT: u32 = 6;

pub const MN_OP_WRAP: u32 = 0;
pub const MN_OP_NOP: u32 = 1;
pub const MN_OP_BLOB_RELEASE: u32 = 2;
pub const MN_OP_TEST_ECHO: u32 = 0x100;
pub const MN_OP_TEST_SET: u32 = 0x101;
pub const MN_OP_TEST_GET: u32 = 0x102;
pub const MN_OP_TEST_FILL: u32 = 0x103;
pub const MN_OP_TEST_SUM: u32 = 0x104;
pub const MN_OP_TEST_DELAY: u32 = 0x105;
pub const MN_OP_TEST_ERRORS: u32 = 0x106;
pub const MN_OP_TEST_HOLD: u32 = 0x107;

pub const MN_E2BIG: i32 = -7;
pub const MN_EINVAL: i32 = -22;
pub const MN_ENOSYS: i32 = -38;

pub const MN_PROBE_MAGIC: u64 = 0x4d4e_4458_4d54_0001;

#[repr(C, align(128))]
pub struct MnRing {
    pub head: Align128AtomicU64,
    pub tail: Align128AtomicU64,
    pub done_seq: Align128AtomicU64,
    pub parked: Align128AtomicU32,
    pub reply_len: AtomicU32,
    pub reply_status: AtomicI32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnRec {
    pub op: u32,
    pub len: u32,
    pub seq: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnCtrl {
    pub msg_type: u32,
    pub reserved: u32,
    pub ring_blob: AlignU64,
    pub arg: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnTestFill {
    pub blob_id: AlignU64,
    pub offset: AlignU64,
    pub len: AlignU64,
    pub byte: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnTestSum {
    pub blob_id: AlignU64,
    pub offset: AlignU64,
    pub len: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnTestHold {
    pub blob_id: AlignU64,
    pub ns: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnBlob {
    pub gem: u32,
    pub blob_id: AlignU64,
    pub size: AlignU64,
    pub ptr: *mut c_void,
    pub low: u8,
}

impl Default for MnBlob {
    fn default() -> Self {
        Self {
            gem: 0,
            blob_id: AlignU64(0),
            size: AlignU64(0),
            ptr: ptr::null_mut(),
            low: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnRingView {
    pub hdr: *mut MnRing,
    pub data: *mut u8,
    pub reply: *mut u8,
    pub seen: AlignU64,
    pub pending: u32,
    pub cur: MnRec,
    pub payload: *const u8,
    pub broken: c_int,
}

// ---- galloc.h ----

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnRegion {
    pub id: AlignU64,
    pub ptr: *mut c_void,
    pub len: AlignU64,
}

impl Default for MnRegion {
    fn default() -> Self {
        Self {
            id: AlignU64(0),
            ptr: ptr::null_mut(),
            len: AlignU64(0),
        }
    }
}

// ---- notify.h ----

pub const MN_NOTIFY_SLOTS: usize = 4096;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnNotifyRec {
    pub msg_type: u32,
    pub reserved: u32,
    pub value: AlignU64,
}

#[repr(C, align(64))]
pub struct MnNotify {
    pub head: Align64AtomicU64,
    pub tail: Align64AtomicU64,
    pub recs: [MnNotifyRec; MN_NOTIFY_SLOTS],
}

pub const MN_NOTIFY_BYTES: usize = size_of::<MnNotify>().div_ceil(MN_PAGE) * MN_PAGE;

pub const MN_NOTIFY_REGION_FREE: u32 = 1;
pub const MN_NOTIFY_EVENT: u32 = 2;
pub const MN_NOTIFY_STOP: u32 = 3;
pub const MN_NOTIFY_SET: u32 = 4;

#[inline]
pub const fn mn_region(blob_id: u64, page: u32) -> u64 {
    (blob_id << 32) | (page as u64)
}

pub const MN_WM_NOTIFY_ATTACH: u32 = 0x801;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnWmNotifyAttach {
    pub blob_id: AlignU64,
    pub listener: AlignU64,
}

// ---- handles.h ----

pub type MnHandle = u64;

#[inline]
pub const fn mn_h_index(h: MnHandle) -> u32 {
    h as u32
}

#[inline]
pub const fn mn_h_gen(h: MnHandle) -> u32 {
    (h >> 32) as u32
}

pub const MN_H_MAX: u32 = 1 << 20;
pub const MN_H_QUARANTINE: u32 = 65536;
pub const MN_H_WAIT_MS: u64 = 5000;

pub const MN_HK_ANY: u32 = 0;
pub const MN_HK_OBJC: u32 = 1;
pub const MN_HK_SM50_SHADER: u32 = 2;
pub const MN_HK_SM50_BITCODE: u32 = 3;
pub const MN_HK_SM50_ERROR: u32 = 4;
pub const MN_HK_LISTENER: u32 = 5;
pub const MN_HK_HEAP_EMU: u32 = 6;
pub const MN_HK_POOL: u32 = 7;
pub const MN_HK_ANY_OBJC: u32 = 8;
pub const MN_HK_VIEW: u32 = 9;
pub const MN_HK_ATTACHED_VIEW: u32 = 10;
pub const MN_HK_D3D: u32 = 11;

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnOwn(pub u32);

pub const MN_OWN_PLUS1: MnOwn = MnOwn(0);
pub const MN_OWN_AUTORELEASED: MnOwn = MnOwn(1);
pub const MN_OWN_BORROWED: MnOwn = MnOwn(2);

pub const MN_GH_REGION: u64 = 1u64 << 62;
pub const MN_GH_FORMAT: u64 = 2u64 << 62;
pub const MN_GH_PTR: u64 = 3u64 << 62;
pub const MN_GH_TAG_MASK: u64 = 3u64 << 62;

#[inline]
pub const fn mn_gh_tag(v: u64) -> u64 {
    v & MN_GH_TAG_MASK
}

#[inline]
pub const fn mn_gh_value(v: u64) -> u64 {
    v & !MN_GH_TAG_MASK
}

// ---- calls.h ----

pub const MN_WM_SLOTS: usize = 168;
pub const MN_WM_D3D: usize = 155;
pub const MN_WM_STATS: u32 = 0x800;
pub const MN_OP_WM: u32 = 0x1000;

pub type NtStatus = u32;

pub const MN_STATUS_UNSUCCESSFUL: NtStatus = 0xC000_0001;
pub const MN_STATUS_NOT_IMPLEMENTED: NtStatus = 0xC000_0002;
pub const MN_STATUS_INVALID_HANDLE: NtStatus = 0xC000_0008;
pub const MN_STATUS_INVALID_PARAMETER: NtStatus = 0xC000_000D;
pub const MN_STATUS_NO_MEMORY: NtStatus = 0xC000_0017;
pub const MN_STATUS_BUFFER_TOO_SMALL: NtStatus = 0xC000_0023;
pub const MN_STATUS_NOT_SUPPORTED: NtStatus = 0xC000_00BB;

pub const WMF_HANDLE_IN: u8 = 1;
pub const WMF_HANDLE_OUT: u8 = 2;
pub const WMF_IN: u8 = 3;
pub const WMF_OUT: u8 = 4;
pub const WMF_INOUT: u8 = 5;
pub const WMF_STR_IN: u8 = 6;
pub const WMF_VALUE_HANDLE: u8 = 7;
pub const WMF_BLOB_PTR: u8 = 8;
pub const WMF_WSTR_IN: u8 = 9;
pub const WMF_UNION: u8 = 10;

#[cfg(feature = "d3d-loopback")]
pub const MN_WM_GUEST_WCHAR: usize = 4;
#[cfg(not(feature = "d3d-loopback"))]
pub const MN_WM_GUEST_WCHAR: usize = 2;

pub const WMF_ARRAY: u8 = 1;
pub const WMF_DEREF: u8 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmField {
    pub offset: u16,
    pub kind: u8,
    pub hkind: u8,
    pub own: u8,
    pub flags: u8,
    pub size: u32,
    pub count_offset: u16,
    pub count_width: u8,
    pub nested: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmNested {
    pub nfields: u16,
    pub fields: *const MnWmField,
}

// SAFETY: `MnWmNested` holds immutable static descriptor pointers.
unsafe impl Sync for MnWmNested {}
// SAFETY: `MnWmNested` holds immutable static descriptor pointers.
unsafe impl Send for MnWmNested {}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmUnion {
    pub nvalues: u16,
    pub values: *const u32,
    pub nested: *const u8,
}

// SAFETY: `MnWmUnion` holds immutable static descriptor pointers.
unsafe impl Sync for MnWmUnion {}
// SAFETY: `MnWmUnion` holds immutable static descriptor pointers.
unsafe impl Send for MnWmUnion {}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmTables {
    pub nested: *const MnWmNested,
    pub unions: *const MnWmUnion,
}

// SAFETY: `MnWmTables` holds immutable static descriptor pointers.
unsafe impl Sync for MnWmTables {}
// SAFETY: `MnWmTables` holds immutable static descriptor pointers.
unsafe impl Send for MnWmTables {}

pub const MN_WM_QUEUED: u8 = 0;
pub const MN_WM_SYNC: u8 = 1;
pub const MN_WM_REFUSED: u8 = 2;
pub const MN_WM_LOCAL: u8 = 3;
pub const MN_WM_SUBMIT: u8 = 4;

pub const MN_SP_NONE: u8 = 0;
pub const MN_SP_RETAIN: u8 = 1;
pub const MN_SP_RELEASE: u8 = 2;
pub const MN_SP_BUFFER: u8 = 3;
pub const MN_SP_ENCODE: u8 = 4;
pub const MN_SP_REGION: u8 = 5;
pub const MN_SP_UPDATE: u8 = 6;
pub const MN_SP_HEAP: u8 = 7;
pub const MN_SP_RESIDENCY: u8 = 8;
pub const MN_SP_LISTENER: u8 = 9;
pub const MN_SP_PATH: u8 = 10;
pub const MN_SP_SM50: u8 = 11;
pub const MN_SP_ENUMERATE: u8 = 12;
pub const MN_SP_CONSTANTS: u8 = 13;
pub const MN_SP_PRESENT: u8 = 14;
pub const MN_SP_LAYER: u8 = 15;
pub const MN_SP_VIEW: u8 = 16;
pub const MN_SP_D3D: u8 = 17;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmCall {
    pub name: *const c_char,
    pub params_size: u32,
    pub mode: u8,
    pub special: u8,
    pub nfields: u16,
    pub refuse_status: u32,
    pub fields: *const MnWmField,
    pub tables: *const MnWmTables,
}

// SAFETY: `MnWmCall` holds immutable static call-descriptor metadata pointers.
unsafe impl Sync for MnWmCall {}
// SAFETY: `MnWmCall` holds immutable static call-descriptor metadata pointers.
unsafe impl Send for MnWmCall {}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnWmStats {
    pub live: AlignU64,
    pub deferred: AlignU64,
    pub failures: AlignU64,
}

// ---- cmdlist.h ----

pub const MN_WM_MAX_NODES: u32 = 65536;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmNode {
    pub size: u16,
    pub nhandles: u8,
    pub handles: [u8; 4],
    pub payload: u8,
    pub count: u8,
    pub count_width: u8,
    pub elem: u8,
}

// ---- marshal.h ----

pub const MN_RH_NONE: u32 = 0;
pub const MN_RH_INLINE: u32 = 1;
pub const MN_RH_SCRATCH: u32 = 2;
pub const MN_RH_BLOB: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MnWmRhdr {
    pub len: u32,
    pub how: u32,
}

pub const MN_WM_SCRATCH_IN: u64 = (MN_REC_MAX / 2) as u64;
pub const MN_WM_SCRATCH_OUT: u64 = (MN_REPLY_BYTES / 4) as u64;
pub const MN_WM_MAX_OUTS: usize = 4;
pub const MN_WM_MAX_REGIONS: usize = 64;
pub const MN_WM_MAX_HOLDS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnWmRegion {
    pub ptr: *mut c_void,
    pub scratch: *const c_void,
    pub len: u32,
    pub kind: u8,
}

impl Default for MnWmRegion {
    fn default() -> Self {
        Self {
            ptr: ptr::null_mut(),
            scratch: ptr::null(),
            len: 0,
            kind: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MnWmOut {
    pub buf: *mut u8,
    pub cap: u32,
    pub len: u32,
    pub sync: c_int,
    pub nouts: u32,
    pub outs: [MaybeUninit<AlignU64>; MN_WM_MAX_OUTS],
    pub nregions: u32,
    pub regions: [MaybeUninit<MnWmRegion>; MN_WM_MAX_REGIONS],
    pub nholds: u32,
    pub holds: [MaybeUninit<AlignU64>; MN_WM_MAX_HOLDS],
    pub fix: *mut c_void,
    pub fix_value: AlignU64,
    pub out_at: [MaybeUninit<*mut c_void>; MN_WM_MAX_OUTS],
}

impl MnWmOut {
    /// Initializes only the record buffer and header counters, leaving `outs`,
    /// `regions`, `holds`, and `out_at` uninitialized until populated up to
    /// `nouts`, `nregions`, and `nholds`.
    #[inline]
    pub const fn new(buf: *mut u8, cap: u32) -> Self {
        Self {
            buf,
            cap,
            len: 0,
            sync: 0,
            nouts: 0,
            outs: [const { MaybeUninit::uninit() }; MN_WM_MAX_OUTS],
            nregions: 0,
            regions: [const { MaybeUninit::uninit() }; MN_WM_MAX_REGIONS],
            nholds: 0,
            holds: [const { MaybeUninit::uninit() }; MN_WM_MAX_HOLDS],
            fix: ptr::null_mut(),
            fix_value: AlignU64(0),
            out_at: [const { MaybeUninit::uninit() }; MN_WM_MAX_OUTS],
        }
    }
}

impl core::fmt::Debug for MnWmOut {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MnWmOut")
            .field("buf", &self.buf)
            .field("cap", &self.cap)
            .field("len", &self.len)
            .field("sync", &self.sync)
            .field("nouts", &self.nouts)
            .field("nregions", &self.nregions)
            .field("nholds", &self.nholds)
            .finish()
    }
}

// ---- winemetal.h & winemetal_thunks.h ----

pub type ObjHandle = AlignU64;
pub type WmUnixFn = unsafe extern "C" fn(params: *mut c_void) -> NtStatus;

pub const WMT_STORAGE_PRIVATE: u64 = 32;
pub const WMT_STORAGE_MEMORYLESS: u64 = 48;

pub const WMT_DATA_TYPE_FLOAT: u16 = 3;
pub const WMT_DATA_TYPE_HALF: u16 = 16;
pub const WMT_DATA_TYPE_INT: u16 = 29;
pub const WMT_DATA_TYPE_UINT: u16 = 33;
pub const WMT_DATA_TYPE_SHORT: u16 = 37;
pub const WMT_DATA_TYPE_USHORT: u16 = 41;
pub const WMT_DATA_TYPE_CHAR: u16 = 45;
pub const WMT_DATA_TYPE_UCHAR: u16 = 49;
pub const WMT_DATA_TYPE_BOOL: u16 = 53;

pub const WMT_VIEW_SYNC_FLAG_FORCE_REFRESH: u32 = 1 << 0;
pub const WMT_VIEW_SYNC_FLAG_SOURCE_EXTENT: u32 = 1 << 2;

pub const WMT_VIEW_POLL_FLAG_CLIENT_SURFACE_DIRTY: u32 = 1 << 4;
pub const WMT_VIEW_POLL_FLAG_CURSOR_KICK: u32 = 1 << 5;
pub const WMT_VIEW_POLL_FLAG_COLORSPACE_CHANGED: u32 = 1 << 6;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjRet {
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjNoret {
    pub handle: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjUint64Ret {
    pub handle: ObjHandle,
    pub ret: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjUint64Noret {
    pub handle: ObjHandle,
    pub arg: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjPtrNoret {
    pub handle: ObjHandle,
    pub arg: WmtMemPtr,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallGenericObjCmdNoret {
    pub encoder: ObjHandle,
    pub cmd_head: WmtMemPtr,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewBuffer {
    pub device: ObjHandle,
    pub info: WmtMemPtr,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlDeviceNewHeap {
    pub device: ObjHandle,
    pub info: WmtMemPtr,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlHeapNewBuffer {
    pub heap: ObjHandle,
    pub info: WmtMemPtr,
    pub offset: AlignU64,
    pub ret: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtSize {
    pub width: AlignU64,
    pub height: AlignU64,
    pub depth: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtOrigin {
    pub x: AlignU64,
    pub y: AlignU64,
    pub z: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlTextureReplaceRegion {
    pub texture: ObjHandle,
    pub origin: WmtOrigin,
    pub size: WmtSize,
    pub level: AlignU64,
    pub slice: AlignU64,
    pub data: WmtMemPtr,
    pub bytes_per_row: AlignU64,
    pub bytes_per_image: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallEnumerate {
    pub enumerable: ObjHandle,
    pub start: AlignU64,
    pub buffer_size: AlignU64,
    pub buffer: WmtMemPtr,
    pub ret_read: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallMtlLibraryNewFunctionWithConstants {
    pub library: ObjHandle,
    pub name: WmtMemPtr,
    pub constants: WmtMemPtr,
    pub num_constants: AlignU64,
    pub ret: ObjHandle,
    pub ret_error: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallWmtMemory {
    pub length: AlignU64,
    pub ptr: WmtMemPtr,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct WmtViewPollOut {
    pub drawable_width: u32,
    pub drawable_height: u32,
    pub backing_scale: u32,
    pub edr_current: f32,
    pub edr_potential: f32,
    pub panel_max_hz: u32,
    pub flags: u32,
    pub reserved: u32,
    pub screen_sizes: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UnixcallWmtViewSyncAndPoll {
    pub view: ObjHandle,
    pub layer: ObjHandle,
    pub out: WmtMemPtr,
    pub flags: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtBufferInfo {
    pub length: AlignU64,
    pub options: AlignU64,
    pub memory: WmtMemPtr,
    pub gpu_address: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtHeapInfo {
    pub size: AlignU64,
    pub options: AlignU64,
    pub heap_type: u32,
    pub sparse_page_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtLayerProps {
    pub device: ObjHandle,
    pub contents_scale: AlignF64,
    pub drawable_width: AlignF64,
    pub drawable_height: AlignF64,
    pub opaque: bool,
    pub display_sync_enabled: bool,
    pub framebuffer_only: bool,
    pub pixel_format: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtFunctionConstant {
    pub data: WmtMemPtr,
    pub data_type: u16,
    pub index: u16,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WmtViewport {
    pub origin_x: AlignF64,
    pub origin_y: AlignF64,
    pub width: AlignF64,
    pub height: AlignF64,
    pub znear: AlignF64,
    pub zfar: AlignF64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmtScissorRect {
    pub x: AlignU64,
    pub y: AlignU64,
    pub width: AlignU64,
    pub height: AlignU64,
}

// ---- Command list node structs (winemetal.h) ----

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBase {
    pub cmd_type: u16,
    pub reserved: [u16; 3],
    pub next: WmtMemPtr,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyFromBufferToBuffer {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub src_offset: AlignU64,
    pub dst: ObjHandle,
    pub dst_offset: AlignU64,
    pub copy_length: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyFromBufferToTexture {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub src_offset: AlignU64,
    pub bytes_per_row: u32,
    pub bytes_per_image: u32,
    pub size: WmtSize,
    pub dst: ObjHandle,
    pub slice: u32,
    pub level: u32,
    pub origin: WmtOrigin,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyFromBufferToTextureWithBlitOption {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub src_offset: AlignU64,
    pub bytes_per_row: u32,
    pub bytes_per_image: u32,
    pub size: WmtSize,
    pub dst: ObjHandle,
    pub slice: u32,
    pub level: u16,
    pub options: u16,
    pub origin: WmtOrigin,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyFromTextureToTexture {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub src_slice: u32,
    pub src_level: u32,
    pub src_origin: WmtOrigin,
    pub src_size: WmtSize,
    pub dst: ObjHandle,
    pub dst_slice: u32,
    pub dst_level: u32,
    pub dst_origin: WmtOrigin,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyFromTextureToBuffer {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub slice: u32,
    pub level: u32,
    pub origin: WmtOrigin,
    pub size: WmtSize,
    pub dst: ObjHandle,
    pub offset: AlignU64,
    pub bytes_per_row: u32,
    pub bytes_per_image: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyFromTextureToBufferWithBlitOption {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub slice: u32,
    pub level: u16,
    pub options: u16,
    pub origin: WmtOrigin,
    pub size: WmtSize,
    pub dst: ObjHandle,
    pub offset: AlignU64,
    pub bytes_per_row: u32,
    pub bytes_per_image: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitGenerateMipmaps {
    pub h: WmtcmdBase,
    pub texture: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitFenceOp {
    pub h: WmtcmdBase,
    pub fence: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitFillbuffer {
    pub h: WmtcmdBase,
    pub buffer: ObjHandle,
    pub offset: AlignU64,
    pub length: AlignU64,
    pub value: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitResolvecounters {
    pub h: WmtcmdBase,
    pub sample_buffer: ObjHandle,
    pub start: u32,
    pub len: u32,
    pub dst_buffer: ObjHandle,
    pub dst_offset: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitResetcommands {
    pub h: WmtcmdBase,
    pub indirect_command_buffer: ObjHandle,
    pub location: u32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdBlitCopyTexture {
    pub h: WmtcmdBase,
    pub src: ObjHandle,
    pub dst: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeDispatch {
    pub h: WmtcmdBase,
    pub size: WmtSize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeDispatchIndirect {
    pub h: WmtcmdBase,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeSetpso {
    pub h: WmtcmdBase,
    pub pso: ObjHandle,
    pub threadgroup_size: WmtSize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeSetbuffer {
    pub h: WmtcmdBase,
    pub buffer: ObjHandle,
    pub offset: AlignU64,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeSetbufferoffset {
    pub h: WmtcmdBase,
    pub offset: AlignU64,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeUseresource {
    pub h: WmtcmdBase,
    pub resource: ObjHandle,
    pub usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeSetbytes {
    pub h: WmtcmdBase,
    pub bytes: WmtMemPtr,
    pub length: AlignU64,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeSettexture {
    pub h: WmtcmdBase,
    pub texture: ObjHandle,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeFenceOp {
    pub h: WmtcmdBase,
    pub fence: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeMemoryBarrier {
    pub h: WmtcmdBase,
    pub scope: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeExecutecommands {
    pub h: WmtcmdBase,
    pub indirect_command_buffer: ObjHandle,
    pub location: u32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdComputeExecutecommandsIndirect {
    pub h: WmtcmdBase,
    pub indirect_command_buffer: ObjHandle,
    pub indirect_range_buffer: ObjHandle,
    pub indirect_range_offset: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderUseresource {
    pub h: WmtcmdBase,
    pub resource: ObjHandle,
    pub usage: u32,
    pub stages: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetbuffer {
    pub h: WmtcmdBase,
    pub buffer: ObjHandle,
    pub offset: AlignU64,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetbytes {
    pub h: WmtcmdBase,
    pub bytes: WmtMemPtr,
    pub length: AlignU64,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSettexture {
    pub h: WmtcmdBase,
    pub texture: ObjHandle,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetbufferoffset {
    pub h: WmtcmdBase,
    pub offset: AlignU64,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetrasterizerstate {
    pub h: WmtcmdBase,
    pub fill_mode: u8,
    pub cull_mode: u8,
    pub depth_clip_mode: u8,
    pub winding: u8,
    pub depth_bias: f32,
    pub scole_scale: f32,
    pub depth_bias_clamp: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetpso {
    pub h: WmtcmdBase,
    pub pso: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetvisibilitymode {
    pub h: WmtcmdBase,
    pub offset: AlignU64,
    pub mode: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDraw {
    pub h: WmtcmdBase,
    pub primitive_type: u8,
    pub vertex_start: AlignU64,
    pub vertex_count: AlignU64,
    pub instance_count: u32,
    pub base_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDrawIndirect {
    pub h: WmtcmdBase,
    pub primitive_type: u8,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDrawIndexed {
    pub h: WmtcmdBase,
    pub primitive_type: u8,
    pub index_type: u8,
    pub index_count: AlignU64,
    pub index_buffer: ObjHandle,
    pub index_buffer_offset: AlignU64,
    pub instance_count: u32,
    pub base_vertex: i32,
    pub base_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDrawIndexedIndirect {
    pub h: WmtcmdBase,
    pub primitive_type: u8,
    pub index_type: u8,
    pub index_buffer: ObjHandle,
    pub index_buffer_offset: AlignU64,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDrawMeshthreadgroups {
    pub h: WmtcmdBase,
    pub threadgroup_per_grid: WmtSize,
    pub object_threadgroup_size: WmtSize,
    pub mesh_threadgroup_size: WmtSize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDrawMeshthreadgroupsIndirect {
    pub h: WmtcmdBase,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
    pub object_threadgroup_size: WmtSize,
    pub mesh_threadgroup_size: WmtSize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderMemoryBarrier {
    pub h: WmtcmdBase,
    pub scope: u8,
    pub stages_before: u8,
    pub stages_after: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetviewports {
    pub h: WmtcmdBase,
    pub viewports: WmtMemPtr,
    pub viewport_count: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetviewport {
    pub h: WmtcmdBase,
    pub viewport: WmtViewport,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetscissorrects {
    pub h: WmtcmdBase,
    pub scissor_rects: WmtMemPtr,
    pub rect_count: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetscissorrect {
    pub h: WmtcmdBase,
    pub scissor_rect: WmtScissorRect,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetdsso {
    pub h: WmtcmdBase,
    pub dsso: ObjHandle,
    pub stencil_ref: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetdepthstencilstate {
    pub h: WmtcmdBase,
    pub depth_stencil_state: ObjHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetsampler {
    pub h: WmtcmdBase,
    pub sampler: ObjHandle,
    pub index: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetblendcolor {
    pub h: WmtcmdBase,
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
    pub stencil_ref: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderSetstencilref {
    pub h: WmtcmdBase,
    pub stencil_ref: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtGeometryDraw {
    pub h: WmtcmdBase,
    pub draw_arguments_offset: AlignU64,
    pub warp_count: u32,
    pub instance_count: u32,
    pub vertex_per_warp: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtGeometryDrawIndexed {
    pub h: WmtcmdBase,
    pub draw_arguments_offset: AlignU64,
    pub index_buffer: ObjHandle,
    pub index_buffer_offset: AlignU64,
    pub warp_count: u32,
    pub instance_count: u32,
    pub vertex_per_warp: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtGeometryDrawIndirect {
    pub h: WmtcmdBase,
    pub imm_draw_arguments: ObjHandle,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
    pub dispatch_args_buffer: ObjHandle,
    pub dispatch_args_offset: AlignU64,
    pub vertex_per_warp: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtGeometryDrawIndexedIndirect {
    pub h: WmtcmdBase,
    pub index_buffer: ObjHandle,
    pub index_buffer_offset: AlignU64,
    pub imm_draw_arguments: ObjHandle,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
    pub dispatch_args_buffer: ObjHandle,
    pub dispatch_args_offset: AlignU64,
    pub vertex_per_warp: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderFenceOp {
    pub h: WmtcmdBase,
    pub fence: ObjHandle,
    pub stages: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtTessellationMeshDraw {
    pub h: WmtcmdBase,
    pub draw_arguments_offset: AlignU64,
    pub instance_count: u32,
    pub threads_per_patch: u32,
    pub patch_per_group: u32,
    pub patch_per_mesh_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtTessellationMeshDrawIndexed {
    pub h: WmtcmdBase,
    pub draw_arguments_offset: AlignU64,
    pub index_buffer: ObjHandle,
    pub index_buffer_offset: AlignU64,
    pub instance_count: u32,
    pub threads_per_patch: u32,
    pub patch_per_group: u32,
    pub patch_per_mesh_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtTessellationMeshDrawIndirect {
    pub h: WmtcmdBase,
    pub imm_draw_arguments: ObjHandle,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
    pub dispatch_args_buffer: ObjHandle,
    pub dispatch_args_offset: AlignU64,
    pub threads_per_patch: u32,
    pub patch_per_group: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect {
    pub h: WmtcmdBase,
    pub imm_draw_arguments: ObjHandle,
    pub indirect_args_buffer: ObjHandle,
    pub indirect_args_offset: AlignU64,
    pub dispatch_args_buffer: ObjHandle,
    pub dispatch_args_offset: AlignU64,
    pub index_buffer: ObjHandle,
    pub index_buffer_offset: AlignU64,
    pub threads_per_patch: u32,
    pub patch_per_group: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderDispatchThreadsPerTile {
    pub h: WmtcmdBase,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderExecutecommands {
    pub h: WmtcmdBase,
    pub indirect_command_buffer: ObjHandle,
    pub location: u32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmtcmdRenderExecutecommandsIndirect {
    pub h: WmtcmdBase,
    pub indirect_command_buffer: ObjHandle,
    pub indirect_range_buffer: ObjHandle,
    pub indirect_range_offset: AlignU64,
}

// ---- airconv_public.h, airconv_thunks.h, sm50-wire.h, sm50-args32.h ----

pub const UNIX_SM50_INITIALIZE: usize = 74;
pub const UNIX_SM50_DESTROY: usize = 75;
pub const UNIX_SM50_COMPILE: usize = 76;
pub const UNIX_SM50_GET_COMPILED_BITCODE: usize = 77;
pub const UNIX_SM50_DESTROY_BITCODE: usize = 78;
pub const UNIX_SM50_GET_ERROR_MESSAGE: usize = 79;
pub const UNIX_SM50_FREE_ERROR: usize = 80;
pub const UNIX_SM50_COMPILE_GEOMETRY_PIPELINE_VERTEX: usize = 81;
pub const UNIX_SM50_COMPILE_GEOMETRY_PIPELINE_GEOMETRY: usize = 82;
pub const UNIX_SM50_COMPILE_TESSELLATION_VERTEX: usize = 83;
pub const UNIX_SM50_COMPILE_TESSELLATION_HULL: usize = 84;
pub const UNIX_SM50_COMPILE_TESSELLATION_DOMAIN: usize = 85;
pub const UNIX_SM50_GET_ARGUMENTS_INFO: usize = 88;

pub const SM50_SHADER_EMULATE_VERTEX_STREAM_OUTPUT: u32 = 1;
pub const SM50_SHADER_COMMON: u32 = 2;
pub const SM50_SHADER_PSO_PIXEL_SHADER: u32 = 3;
pub const SM50_SHADER_IA_INPUT_LAYOUT: u32 = 4;
pub const SM50_SHADER_GS_PASS_THROUGH: u32 = 5;
pub const SM50_SHADER_PSO_GEOMETRY_SHADER: u32 = 6;
pub const SM50_SHADER_PSO_TESSELLATOR: u32 = 7;
pub const SM50_SHADER_ROOT_SIGNATURE: u32 = 8;
pub const SM50_SHADER_ROOT_SIGNATURE2: u32 = 9;
pub const SM50_SHADER_D3D9: u32 = 10;
pub const SM50_SHADER_PSO_VERTEX_SHADER: u32 = 11;

pub const MN_SM50_D3D9_VS: usize = 6;
pub const MN_SM50_D3D9_PS: usize = 24;
pub const MN_WM_SM50_ARGS_MAX: i32 = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MtlSm50ShaderArgument {
    pub arg_type: u32,
    pub sm50_binding_slot: u32,
    pub flags: u32,
    pub structure_ptr_offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MtlShaderReflection {
    pub constant_buffer_table_bind_index: u32,
    pub argument_buffer_bind_index: u32,
    pub num_constant_buffers: u32,
    pub num_arguments: u32,
    pub stage_union: [u32; 3],
    pub constant_buffer_slot_mask: u16,
    pub sampler_slot_mask: u16,
    pub uav_slot_mask: AlignU64,
    pub srv_slot_mask_hi: AlignU64,
    pub srv_slot_mask_lo: AlignU64,
    pub num_output_element: u32,
    pub threads_per_patch: u32,
    pub argument_table_qwords: u32,
    pub writes_uav: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompiledBitcode {
    pub data: AlignU64,
    pub size: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50StreamOutputElement {
    pub reg_id: u32,
    pub component: u32,
    pub output_slot: u32,
    pub offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50IaInputElement {
    pub reg: u32,
    pub slot: u32,
    pub aligned_byte_offset: u32,
    pub format: u32,
    pub step_packed: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Initialize {
    pub bytecode: AlignU64,
    pub bytecode_size: AlignU64,
    pub shader: AlignU64,
    pub reflection: AlignU64,
    pub error: AlignU64,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Compile {
    pub shader: AlignU64,
    pub args: AlignU64,
    pub func_name: AlignU64,
    pub bitcode: AlignU64,
    pub error: AlignU64,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Compile2 {
    pub shaders: [AlignU64; 2],
    pub args: AlignU64,
    pub func_name: AlignU64,
    pub bitcode: AlignU64,
    pub error: AlignU64,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50GetCompiledBitcode {
    pub bitcode: AlignU64,
    pub data_out: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50GetErrorMessage {
    pub error: AlignU64,
    pub buffer: AlignU64,
    pub buffer_size: AlignU64,
    pub ret_size: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50GetArgumentsInfo {
    pub shader: AlignU64,
    pub constant_buffers: AlignU64,
    pub arguments: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Arg {
    pub next: AlignU64,
    pub arg_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50StreamOutput {
    pub next: AlignU64,
    pub arg_type: u32,
    pub num_output_slots: u32,
    pub num_elements: u32,
    pub strides: [u32; 4],
    pub elements: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Common {
    pub next: AlignU64,
    pub arg_type: u32,
    pub metal_version: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Pixel {
    pub next: AlignU64,
    pub arg_type: u32,
    pub sample_mask: u32,
    pub dual_source_blending: bool,
    pub disable_depth_output: bool,
    pub unorm_output_reg_mask: u32,
    pub pixel_formats: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50InputLayout {
    pub next: AlignU64,
    pub arg_type: u32,
    pub index_buffer_format: u32,
    pub slot_mask: u32,
    pub num_elements: u32,
    pub elements: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50GsPassThrough {
    pub next: AlignU64,
    pub arg_type: u32,
    pub data_encoded: u32,
    pub rasterization_disabled: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Geometry {
    pub next: AlignU64,
    pub arg_type: u32,
    pub strip_topology: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Tessellator {
    pub next: AlignU64,
    pub arg_type: u32,
    pub max_potential_tess_factor: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50RootSignature {
    pub next: AlignU64,
    pub arg_type: u32,
    pub bytecode: AlignU64,
    pub bytecode_length: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50D3d9 {
    pub next: AlignU64,
    pub arg_type: u32,
    pub stage: u32,
    pub vs: [u8; MN_SM50_D3D9_VS],
    pub ps: [u8; MN_SM50_D3D9_PS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Vertex {
    pub next: AlignU64,
    pub arg_type: u32,
    pub live_output_scalars: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50InitializeParams32 {
    pub bytecode: u32,
    pub bytecode_size: u32,
    pub shader: u32,
    pub reflection: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompileParams32 {
    pub shader: AlignU64,
    pub args: u32,
    pub func_name: u32,
    pub bitcode: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50GetCompiledBitcodeParams32 {
    pub bitcode: AlignU64,
    pub data_out: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50GetErrorMessageParams32 {
    pub error: AlignU64,
    pub buffer: u32,
    pub buffer_size: u32,
    pub ret_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompileGeometryPipelineVertexParams32 {
    pub vertex: AlignU64,
    pub geometry: AlignU64,
    pub vertex_args: u32,
    pub func_name: u32,
    pub bitcode: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompileGeometryPipelineGeometryParams32 {
    pub vertex: AlignU64,
    pub geometry: AlignU64,
    pub geometry_args: u32,
    pub func_name: u32,
    pub bitcode: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompileTessellationPipelineVertexParams32 {
    pub vertex: AlignU64,
    pub hull: AlignU64,
    pub vertex_args: u32,
    pub func_name: u32,
    pub bitcode: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompileTessellationPipelineHullParams32 {
    pub vertex: AlignU64,
    pub hull: AlignU64,
    pub hull_args: u32,
    pub func_name: u32,
    pub bitcode: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50CompileTessellationPipelineDomainParams32 {
    pub hull: AlignU64,
    pub domain: AlignU64,
    pub domain_args: u32,
    pub func_name: u32,
    pub bitcode: u32,
    pub error: u32,
    pub ret: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sm50GetArgumentsInfoParams32 {
    pub shader: AlignU64,
    pub constant_buffers: u32,
    pub arguments: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Arg32 {
    pub next: u32,
    pub arg_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50StreamOutput32 {
    pub h: MnSm50Arg32,
    pub num_output_slots: u32,
    pub num_elements: u32,
    pub strides: [u32; 4],
    pub elements: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Common32 {
    pub h: MnSm50Arg32,
    pub metal_version: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Pixel32 {
    pub h: MnSm50Arg32,
    pub sample_mask: u32,
    pub dual_source_blending: bool,
    pub disable_depth_output: bool,
    pub unorm_output_reg_mask: u32,
    pub pixel_formats: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50InputLayout32 {
    pub h: MnSm50Arg32,
    pub index_buffer_format: u32,
    pub slot_mask: u32,
    pub num_elements: u32,
    pub elements: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50GsPassThrough32 {
    pub h: MnSm50Arg32,
    pub data_encoded: u32,
    pub rasterization_disabled: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Geometry32 {
    pub h: MnSm50Arg32,
    pub strip_topology: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Tessellator32 {
    pub h: MnSm50Arg32,
    pub max_potential_tess_factor: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50RootSignature32 {
    pub h: MnSm50Arg32,
    pub bytecode: u32,
    pub bytecode_length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50D3d932 {
    pub h: MnSm50Arg32,
    pub stage: u32,
    pub vs: [u8; MN_SM50_D3D9_VS],
    pub ps: [u8; MN_SM50_D3D9_PS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnSm50Vertex32 {
    pub h: MnSm50Arg32,
    pub live_output_scalars: [u32; 4],
}

// ---- drm.h & virtgpu_drm.h ----

pub const DRM_IOCTL_GEM_CLOSE: libc::c_ulong = 0x4008_6409;
pub const DRM_IOCTL_VIRTGPU_MAP: libc::c_ulong = 0xc010_6441;
pub const DRM_IOCTL_VIRTGPU_EXECBUFFER: libc::c_ulong = 0xc040_6442;
pub const DRM_IOCTL_VIRTGPU_RESOURCE_CREATE_BLOB: libc::c_ulong = 0xc038_644a;
pub const DRM_IOCTL_VIRTGPU_CONTEXT_INIT: libc::c_ulong = 0xc010_644b;

pub const VIRTGPU_EXECBUF_FENCE_FD_OUT: u32 = 0x02;
pub const VIRTGPU_EXECBUF_RING_IDX: u32 = 0x04;

pub const VIRTGPU_BLOB_MEM_HOST3D: u32 = 0x0002;
pub const VIRTGPU_BLOB_FLAG_USE_MAPPABLE: u32 = 0x0001;

pub const VIRTGPU_CONTEXT_PARAM_CAPSET_ID: u64 = 0x0001;
pub const VIRTGPU_CONTEXT_PARAM_NUM_RINGS: u64 = 0x0002;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmGemClose {
    pub handle: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmVirtgpuMap {
    pub offset: AlignU64,
    pub handle: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmVirtgpuExecbuffer {
    pub flags: u32,
    pub size: u32,
    pub command: AlignU64,
    pub bo_handles: AlignU64,
    pub num_bo_handles: u32,
    pub fence_fd: i32,
    pub ring_idx: u32,
    pub syncobj_stride: u32,
    pub num_in_syncobjs: u32,
    pub num_out_syncobjs: u32,
    pub in_syncobjs: AlignU64,
    pub out_syncobjs: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmVirtgpuResourceCreateBlob {
    pub blob_mem: u32,
    pub blob_flags: u32,
    pub bo_handle: u32,
    pub res_handle: u32,
    pub size: AlignU64,
    pub pad: u32,
    pub cmd_size: u32,
    pub cmd: AlignU64,
    pub blob_id: AlignU64,
    pub blob_hints: u32,
    pub pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmVirtgpuContextSetParam {
    pub param: AlignU64,
    pub value: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmVirtgpuContextInit {
    pub num_params: u32,
    pub pad: u32,
    pub ctx_set_params: AlignU64,
}

// ---- mn_d3d.h, convert32.h, win32_native_event.h ----

pub const MN_OP_D3D: u32 = 0x10000;
pub const MN_D3D_FIRST: u32 = 16;

pub const MN_D3D_OP_RELEASE: u32 = 0;
pub const MN_D3D_OP_ARENA: u32 = 1;
pub const MN_D3D_OP_NOTIFY: u32 = 2;
pub const MN_D3D_OP_TRACE: u32 = 3;
pub const MN_D3D_OP_QUERY: u32 = 4;
pub const MN_D3D_OP_BLOB: u32 = 5;
pub const MN_D3D_OP_LISTEN: u32 = 6;
pub const MN_D3D_OP_WINDOW: u32 = 7;
pub const MN_D3D_OP_DISPLAYS: u32 = 8;
pub const MN_D3D_OP_ACTIONS: u32 = 9;
pub const MN_D3D_OP_DRAWABLES: u32 = 10;
pub const MN_D3D_OP_SHOWN: u32 = 11;

pub const MN_D3D_NEED_ARENA: i32 = 0x2000_0001;
pub const MN_D3D_ARENA_BYTES: u64 = 64u64 << 20;

pub const MN_D3D_PROXY_MAGIC: u32 = 0x4433_444e;
pub const MN_D3D_MASK_WORDS: usize = 4;
pub const MN_D3D_ARG_HANDOFF: u32 = 1;
pub const MN_D3D_ARG_SYNC: u32 = 2;
pub const MN_D3D_ARG_ASYNC: u32 = 4;

pub const MN_D3D_E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
pub const MN_D3D_E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dQuery {
    pub handle: AlignU64,
    pub iid: [u8; 16],
    pub out: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dWindow {
    pub hwnd: AlignU64,
    pub monitor: AlignU64,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
    pub x: i32,
    pub y: i32,
    pub monitor_width: u32,
    pub monitor_height: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dSub {
    pub offset: u32,
    pub pitch: u32,
    pub slice: u32,
    pub size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dAction {
    pub kind: u32,
    pub arg: u32,
    pub hwnd: AlignU64,
    pub monitor: AlignU64,
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub bits_per_pixel: u32,
    pub interlaced: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dActionsArgs {
    pub data: AlignU64,
    pub cap: u32,
    pub len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dDisplay {
    pub monitor: AlignU64,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub name: [u16; 32],
    pub modes: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dMode {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dDisplaysArgs {
    pub data: AlignU64,
    pub len: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dBlob {
    pub handle: AlignU64,
    pub offset: AlignU64,
    pub len: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dNotify {
    pub queue_blob: AlignU64,
    pub mirror_blob: AlignU64,
    pub mirror_len: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dArena {
    pub blob_id: AlignU64,
    pub offset: AlignU64,
    pub len: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnD3dProxyHdr {
    pub vtbl: *const c_void,
    pub magic: u32,
    pub iface: i32,
    pub handle: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dQueryReply {
    pub hr: i32,
    pub pad: i32,
    pub ifaces: [AlignU64; 2 * MN_D3D_MASK_WORDS + 1],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dArgs {
    pub id: u32,
    pub flags: u32,
    pub params: AlignU64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dPiece {
    pub id: AlignU64,
    pub blob: AlignU64,
    pub offset: AlignU64,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dQueryArgs {
    pub handle: AlignU64,
    pub iid: [u8; 16],
    pub out: AlignU64,
    pub hr: i32,
    pub pad: i32,
    pub ifaces: [AlignU64; 2 * MN_D3D_MASK_WORDS + 1],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MnD3dBlobArgs {
    pub handle: AlignU64,
    pub dst: AlignU64,
    pub cap: AlignU64,
    pub size: AlignU64,
}

pub const MN_C32_IN: u8 = 1;
pub const MN_C32_OUT: u8 = 2;
pub const MN_C32_STRUCT: u8 = 1;
pub const MN_C32_WORDS: u8 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnC32Member {
    pub offset: u16,
    pub kind: u8,
    pub dir: u8,
    pub size64: u32,
    pub size32: u32,
    pub in_fn: Option<unsafe extern "C" fn(s32: *const u8, d64: *mut u8)>,
    pub out_fn: Option<unsafe extern "C" fn(s64: *const u8, d32: *mut u8)>,
    pub count_offset: i32,
    pub count_width: u8,
    pub count_deref: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnC32Call {
    pub refuse: u8,
    pub n: u16,
    pub members: *const MnC32Member,
}

// SAFETY: `MnC32Call` holds immutable generated descriptor pointers.
unsafe impl Sync for MnC32Call {}
// SAFETY: `MnC32Call` holds immutable generated descriptor pointers.
unsafe impl Send for MnC32Call {}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MnC32Struct {
    pub name: *const c_char,
    pub size32: u32,
    pub size64: u32,
    pub fields32: u32,
    pub in_fn: Option<unsafe extern "C" fn(s32: *const u8, d64: *mut u8)>,
    pub out_fn: Option<unsafe extern "C" fn(s64: *const u8, d32: *mut u8)>,
}

pub const MN_WIN32_EVENT: u32 = 0x6e65_7665;
pub const MN_WIN32_SEMAPHORE: u32 = 0x6d65_7373;
pub const MN_WIN32_FILE: u32 = 0x656c_6966;
pub const MN_WIN32_THREAD: u32 = 0x6472_6874;
pub const MN_WIN32_RELAY: u32 = 0x7961_6c72;

#[repr(C)]
pub struct MnWin32Handle {
    pub kind: u32,
    pub refs: AtomicI32,
    pub m: libc::pthread_mutex_t,
    pub c: libc::pthread_cond_t,
    pub count: i32,
    pub max: i32,
    pub manual: c_int,
    pub fd: c_int,
    pub tid: AlignU64,
    pub relay: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    pub relay_end: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    pub relay_ctx: *mut c_void,
}

// ---- Compile-time ABI layout checks ----

const _: () = {
    // proto.h / ring.h
    assert!(size_of::<MnRec>() == 16);
    assert!(offset_of!(MnRec, seq) == 8);
    assert!(size_of::<MnCtrl>() == 24);
    assert!(offset_of!(MnCtrl, ring_blob) == 8);
    assert!(offset_of!(MnCtrl, arg) == 16);
    assert!(offset_of!(MnRing, head) == 0);
    assert!(offset_of!(MnRing, tail) == 128);
    assert!(offset_of!(MnRing, done_seq) == 256);
    assert!(offset_of!(MnRing, parked) == 384);
    assert!(offset_of!(MnRing, reply_len) == 512);
    assert!(offset_of!(MnRing, reply_status) == 516);
    assert!(size_of::<MnRing>() == 640);
    assert!(size_of::<MnRing>() <= MN_RING_DATA);
    assert!(size_of::<MnTestFill>() == 32);
    assert!(size_of::<MnTestSum>() == 24);
    assert!(size_of::<MnTestHold>() == 16);

    // notify.h
    assert!(size_of::<MnNotifyRec>() == 16);
    assert!(size_of::<MnNotify>() == 65664);
    assert!(align_of::<MnNotify>() == 64);
    assert!(offset_of!(MnNotify, head) == 0);
    assert!(offset_of!(MnNotify, tail) == 64);
    assert!(offset_of!(MnNotify, recs) == 128);
    assert!(size_of::<MnWmNotifyAttach>() == 16);

    // calls.h / cmdlist.h / marshal.h
    assert!(size_of::<MnWmField>() == 16);
    assert!(size_of::<MnWmStats>() == 24);
    assert!(size_of::<MnWmNode>() == 12);
    assert!(size_of::<MnWmRhdr>() == 8);

    // winemetal.h / winemetal_thunks.h
    assert!(size_of::<WmtMemPtr>() == 8);
    assert!(size_of::<WmtBufferInfo>() == 32);
    assert!(size_of::<WmtHeapInfo>() == 24);
    assert!(size_of::<WmtLayerProps>() == 40);
    assert!(offset_of!(WmtLayerProps, contents_scale) == 8);
    assert!(offset_of!(WmtLayerProps, pixel_format) == 36);
    assert!(size_of::<WmtFunctionConstant>() == 16);
    assert!(size_of::<WmtViewport>() == 48);
    assert!(size_of::<WmtScissorRect>() == 32);
    assert!(size_of::<WmtViewPollOut>() == 40);
    assert!(offset_of!(WmtViewPollOut, screen_sizes) == 32);
    assert!(size_of::<UnixcallWmtViewSyncAndPoll>() == 32);
    assert!(size_of::<UnixcallWmtMemory>() == 16);
    assert!(size_of::<UnixcallMtlTextureReplaceRegion>() == 96);
    assert!(size_of::<WmtcmdBase>() == 16);
    assert!(offset_of!(WmtcmdBase, next) == 8);
    assert!(size_of::<WmtcmdBlitCopyFromBufferToBuffer>() == 56);
    assert!(size_of::<WmtcmdBlitCopyFromBufferToTexture>() == 104);
    assert!(size_of::<WmtcmdBlitCopyFromBufferToTextureWithBlitOption>() == 104);
    assert!(size_of::<WmtcmdBlitCopyFromTextureToTexture>() == 120);
    assert!(size_of::<WmtcmdBlitCopyFromTextureToBuffer>() == 104);
    assert!(size_of::<WmtcmdBlitCopyFromTextureToBufferWithBlitOption>() == 104);
    assert!(size_of::<WmtcmdBlitGenerateMipmaps>() == 24);
    assert!(size_of::<WmtcmdBlitFenceOp>() == 24);
    assert!(size_of::<WmtcmdBlitFillbuffer>() == 48);
    assert!(size_of::<WmtcmdBlitResolvecounters>() == 48);
    assert!(size_of::<WmtcmdBlitResetcommands>() == 32);
    assert!(size_of::<WmtcmdBlitCopyTexture>() == 32);
    assert!(size_of::<WmtcmdComputeDispatch>() == 40);
    assert!(size_of::<WmtcmdComputeDispatchIndirect>() == 32);
    assert!(size_of::<WmtcmdComputeSetpso>() == 48);
    assert!(size_of::<WmtcmdComputeSetbuffer>() == 40);
    assert!(size_of::<WmtcmdComputeSetbufferoffset>() == 32);
    assert!(size_of::<WmtcmdComputeUseresource>() == 32);
    assert!(size_of::<WmtcmdComputeSetbytes>() == 40);
    assert!(size_of::<WmtcmdComputeSettexture>() == 32);
    assert!(size_of::<WmtcmdComputeFenceOp>() == 24);
    assert!(size_of::<WmtcmdComputeExecutecommands>() == 32);
    assert!(size_of::<WmtcmdComputeExecutecommandsIndirect>() == 40);
    assert!(
        offset_of!(
            WmtcmdComputeExecutecommandsIndirect,
            indirect_command_buffer
        ) == 16
    );
    assert!(offset_of!(WmtcmdComputeExecutecommandsIndirect, indirect_range_buffer) == 24);
    assert!(offset_of!(WmtcmdComputeExecutecommandsIndirect, indirect_range_offset) == 32);
    assert!(size_of::<WmtcmdRenderUseresource>() == 32);
    assert!(size_of::<WmtcmdRenderSetbuffer>() == 40);
    assert!(size_of::<WmtcmdRenderSetbytes>() == 40);
    assert!(size_of::<WmtcmdRenderSettexture>() == 32);
    assert!(size_of::<WmtcmdRenderSetbufferoffset>() == 32);
    assert!(size_of::<WmtcmdRenderSetrasterizerstate>() == 32);
    assert!(size_of::<WmtcmdRenderSetpso>() == 24);
    assert!(size_of::<WmtcmdRenderSetvisibilitymode>() == 32);
    assert!(size_of::<WmtcmdRenderDraw>() == 48);
    assert!(size_of::<WmtcmdRenderDrawIndirect>() == 40);
    assert!(size_of::<WmtcmdRenderDrawIndexed>() == 64);
    assert!(size_of::<WmtcmdRenderDrawIndexedIndirect>() == 56);
    assert!(size_of::<WmtcmdRenderDrawMeshthreadgroups>() == 88);
    assert!(size_of::<WmtcmdRenderDrawMeshthreadgroupsIndirect>() == 80);
    assert!(size_of::<WmtcmdRenderSetviewport>() == 64);
    assert!(size_of::<WmtcmdRenderSetscissorrect>() == 48);
    assert!(size_of::<WmtcmdRenderSetdsso>() == 32);
    assert!(size_of::<WmtcmdRenderSetdepthstencilstate>() == 24);
    assert!(size_of::<WmtcmdRenderSetsampler>() == 32);
    assert!(size_of::<WmtcmdRenderDxmtGeometryDraw>() == 40);
    assert!(size_of::<WmtcmdRenderDxmtGeometryDrawIndexed>() == 56);
    assert!(size_of::<WmtcmdRenderDxmtGeometryDrawIndirect>() == 64);
    assert!(size_of::<WmtcmdRenderDxmtGeometryDrawIndexedIndirect>() == 80);
    assert!(size_of::<WmtcmdRenderFenceOp>() == 32);
    assert!(size_of::<WmtcmdRenderDxmtTessellationMeshDraw>() == 40);
    assert!(size_of::<WmtcmdRenderDxmtTessellationMeshDrawIndexed>() == 56);
    assert!(size_of::<WmtcmdRenderDxmtTessellationMeshDrawIndirect>() == 64);
    assert!(size_of::<WmtcmdRenderDxmtTessellationMeshDrawIndexedIndirect>() == 80);
    assert!(size_of::<WmtcmdRenderDispatchThreadsPerTile>() == 24);
    assert!(size_of::<WmtcmdRenderExecutecommands>() == 32);
    assert!(size_of::<WmtcmdRenderExecutecommandsIndirect>() == 40);
    assert!(offset_of!(WmtcmdRenderExecutecommandsIndirect, indirect_command_buffer) == 16);
    assert!(offset_of!(WmtcmdRenderExecutecommandsIndirect, indirect_range_buffer) == 24);
    assert!(offset_of!(WmtcmdRenderExecutecommandsIndirect, indirect_range_offset) == 32);

    // sm50-wire.h
    assert!(size_of::<MnSm50Initialize>() == 48);
    assert!(offset_of!(MnSm50Initialize, bytecode_size) == 8);
    assert!(offset_of!(MnSm50Initialize, ret) == 40);
    assert!(size_of::<MnSm50Compile>() == 48);
    assert!(offset_of!(MnSm50Compile, ret) == 40);
    assert!(size_of::<MnSm50Compile2>() == 56);
    assert!(offset_of!(MnSm50Compile2, args) == 16);
    assert!(offset_of!(MnSm50Compile2, ret) == 48);
    assert!(size_of::<MnSm50GetCompiledBitcode>() == 16);
    assert!(size_of::<MnSm50GetErrorMessage>() == 32);
    assert!(size_of::<MnSm50GetArgumentsInfo>() == 24);
    assert!(size_of::<MnSm50Arg>() == 16);
    assert!(offset_of!(MnSm50Arg, arg_type) == 8);
    assert!(size_of::<MnSm50StreamOutput>() == 48);
    assert!(offset_of!(MnSm50StreamOutput, elements) == 40);
    assert!(size_of::<MnSm50Common>() == 24);
    assert!(size_of::<MnSm50Pixel>() == 56);
    assert!(size_of::<MnSm50InputLayout>() == 32);
    assert!(size_of::<MnSm50GsPassThrough>() == 24);
    assert!(size_of::<MnSm50Geometry>() == 16);
    assert!(size_of::<MnSm50Tessellator>() == 16);
    assert!(size_of::<MnSm50RootSignature>() == 32);
    assert!(size_of::<MnSm50D3d9>() == 48);
    assert!(size_of::<MnSm50Vertex>() == 32);
    assert!(offset_of!(MnSm50Vertex, live_output_scalars) == 12);
    assert!(size_of::<Sm50CompiledBitcode>() == 16);
    assert!(size_of::<MtlShaderReflection>() == 72);
    assert!(size_of::<MtlSm50ShaderArgument>() == 16);

    // sm50-args32.h & airconv_thunks.h (*32)
    assert!(size_of::<Sm50InitializeParams32>() == 24);
    assert!(size_of::<Sm50CompileParams32>() == 32);
    assert!(size_of::<Sm50GetCompiledBitcodeParams32>() == 16);
    assert!(size_of::<Sm50GetErrorMessageParams32>() == 24);
    assert!(size_of::<Sm50CompileGeometryPipelineVertexParams32>() == 40);
    assert!(size_of::<Sm50CompileGeometryPipelineGeometryParams32>() == 40);
    assert!(size_of::<Sm50CompileTessellationPipelineVertexParams32>() == 40);
    assert!(size_of::<Sm50CompileTessellationPipelineHullParams32>() == 40);
    assert!(size_of::<Sm50CompileTessellationPipelineDomainParams32>() == 40);
    assert!(size_of::<Sm50GetArgumentsInfoParams32>() == 16);

    assert!(size_of::<MnSm50Arg32>() == 8);
    assert!(size_of::<MnSm50StreamOutput32>() == 36);
    assert!(offset_of!(MnSm50StreamOutput32, elements) == 32);
    assert!(size_of::<MnSm50Common32>() == 16);
    assert!(size_of::<MnSm50Pixel32>() == 52);
    assert!(offset_of!(MnSm50Pixel32, disable_depth_output) == 13);
    assert!(offset_of!(MnSm50Pixel32, unorm_output_reg_mask) == 16);
    assert!(size_of::<MnSm50InputLayout32>() == 24);
    assert!(offset_of!(MnSm50InputLayout32, elements) == 20);
    assert!(size_of::<MnSm50GsPassThrough32>() == 16);
    assert!(offset_of!(MnSm50GsPassThrough32, rasterization_disabled) == 12);
    assert!(size_of::<MnSm50Geometry32>() == 12);
    assert!(size_of::<MnSm50Tessellator32>() == 12);
    assert!(size_of::<MnSm50RootSignature32>() == 16);
    assert!(size_of::<MnSm50D3d932>() == 44);
    assert!(offset_of!(MnSm50D3d932, stage) == 8);
    assert!(offset_of!(MnSm50D3d932, vs) == 12);
    assert!(offset_of!(MnSm50D3d932, ps) == 18);
    assert!(size_of::<MnSm50Vertex32>() == 24);
    assert!(offset_of!(MnSm50Vertex32, live_output_scalars) == 8);

    // virtgpu_drm.h
    assert!(size_of::<DrmGemClose>() == 8);
    assert!(size_of::<DrmVirtgpuMap>() == 16);
    assert!(size_of::<DrmVirtgpuExecbuffer>() == 64);
    assert!(size_of::<DrmVirtgpuResourceCreateBlob>() == 56);
    assert!(size_of::<DrmVirtgpuContextSetParam>() == 16);
    assert!(size_of::<DrmVirtgpuContextInit>() == 16);

    // mn_d3d.h
    assert!(size_of::<MnD3dQuery>() == 32);
    assert!(size_of::<MnD3dWindow>() == 48);
    assert!(size_of::<MnD3dSub>() == 16);
    assert!(size_of::<MnD3dAction>() == 48);
    assert!(size_of::<MnD3dActionsArgs>() == 16);
    assert!(size_of::<MnD3dDisplay>() == 96);
    assert!(size_of::<MnD3dMode>() == 16);
    assert!(size_of::<MnD3dDisplaysArgs>() == 16);
    assert!(size_of::<MnD3dBlob>() == 24);
    assert!(size_of::<MnD3dNotify>() == 24);
    assert!(size_of::<MnD3dArena>() == 24);
    assert!(size_of::<MnD3dProxyHdr>() == 24);
    assert!(offset_of!(MnD3dProxyHdr, handle) == 16);
    assert!(size_of::<MnD3dQueryReply>() == 80);
    assert!(size_of::<MnD3dArgs>() == 16);
    assert!(size_of::<MnD3dPiece>() == 32);
    assert!(offset_of!(MnD3dPiece, blob) == 8);
    assert!(offset_of!(MnD3dPiece, offset) == 16);
    assert!(size_of::<MnD3dQueryArgs>() == 112);
    assert!(size_of::<MnD3dBlobArgs>() == 32);

    // MnWin32Handle
    assert!(offset_of!(MnWin32Handle, kind) == 0);
    assert!(offset_of!(MnWin32Handle, refs) == 4);
};

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(align_of::<WmtMemPtr>() == 8);
    assert!(size_of::<MnBlob>() == 40);
    assert!(offset_of!(MnBlob, blob_id) == 8);
    assert!(offset_of!(MnBlob, ptr) == 24);
    assert!(offset_of!(MnBlob, low) == 32);
    assert!(size_of::<MnRegion>() == 24);
    assert!(size_of::<MnRingView>() == 72);
    assert!(size_of::<MnWmNested>() == 16);
    assert!(size_of::<MnWmUnion>() == 24);
    assert!(size_of::<MnWmTables>() == 16);
    assert!(size_of::<MnWmCall>() == 40);
    assert!(size_of::<MnWmRegion>() == 24);
    assert!(size_of::<MnWmOut>() == 1688);
    assert!(size_of::<MnC32Member>() == 40);
    assert!(size_of::<MnC32Call>() == 16);
    assert!(size_of::<MnC32Struct>() == 40);
    assert!(size_of::<WmtcmdComputeMemoryBarrier>() == 24);
    assert!(size_of::<WmtcmdRenderMemoryBarrier>() == 24);
    assert!(size_of::<WmtcmdRenderSetviewports>() == 32);
    assert!(size_of::<WmtcmdRenderSetscissorrects>() == 32);
    assert!(size_of::<WmtcmdRenderSetblendcolor>() == 40);
    assert!(size_of::<WmtcmdRenderSetstencilref>() == 24);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(align_of::<WmtMemPtr>() == 4);
    assert!(size_of::<MnBlob>() == 32);
    assert!(offset_of!(MnBlob, blob_id) == 8);
    assert!(offset_of!(MnBlob, ptr) == 24);
    assert!(offset_of!(MnBlob, low) == 28);
    assert!(size_of::<MnRegion>() == 24);
    assert!(size_of::<MnRingView>() == 56);
    assert!(size_of::<MnWmNested>() == 8);
    assert!(size_of::<MnWmUnion>() == 12);
    assert!(size_of::<MnWmTables>() == 8);
    assert!(size_of::<MnWmCall>() == 24);
    assert!(size_of::<MnWmRegion>() == 16);
    assert!(size_of::<MnWmOut>() == 1152);
    assert!(size_of::<MnC32Member>() == 28);
    assert!(size_of::<MnC32Call>() == 8);
    assert!(size_of::<MnC32Struct>() == 24);
    assert!(size_of::<WmtcmdComputeMemoryBarrier>() == 20);
    assert!(size_of::<WmtcmdRenderMemoryBarrier>() == 20);
    assert!(size_of::<WmtcmdRenderSetviewports>() == 28);
    assert!(size_of::<WmtcmdRenderSetscissorrects>() == 28);
    assert!(size_of::<WmtcmdRenderSetblendcolor>() == 36);
    assert!(size_of::<WmtcmdRenderSetstencilref>() == 20);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_ptr_roundtrip() {
        let mut val: u32 = 42;
        let ptr = (&raw mut val).cast::<c_void>();
        let mut mp = WmtMemPtr::from_ptr(ptr);
        assert_eq!(mp.as_ptr(), ptr);
        assert_eq!(mp.as_u64(), ptr as usize as u64);
        mp.set_ptr(ptr::null_mut());
        assert!(mp.as_ptr().is_null());
        assert_eq!(mp.as_u64(), 0);
    }

    #[test]
    fn align_wrappers_have_8_byte_alignment() {
        assert_eq!(align_of::<AlignU64>(), 8);
        assert_eq!(align_of::<AlignI64>(), 8);
        assert_eq!(align_of::<AlignF64>(), 8);
        assert_eq!(align_of::<Align64AtomicU64>(), 64);
        assert_eq!(align_of::<Align64AtomicU32>(), 64);
    }
}
