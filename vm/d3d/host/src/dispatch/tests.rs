use super::*;
use core::sync::atomic::AtomicU64;
use mn_metal_host::wm::types::{
    MnWmField, MnWmNested, NtStatus, WmUnixFn, MN_SP_D3D, MN_SP_NONE, MN_WM_QUEUED, MN_WM_SLOTS,
    MN_WM_SYNC, WMF_IN,
};
use tables::DispatchTables;

#[unsafe(no_mangle)]
static mn_wm_calls: [MnWmCall; MN_WM_SLOTS] = [empty_call(); MN_WM_SLOTS];

#[unsafe(no_mangle)]
static mn_wm_nested: MnWmNested = MnWmNested {
    nfields: 0,
    fields: ptr::null(),
};

#[unsafe(no_mangle)]
unsafe extern "C" fn mn_objc_try_call(
    fn_ptr: WmUnixFn,
    params: *mut c_void,
    _slot: u32,
    _err_status: NtStatus,
    _log_err: c_int,
) -> NtStatus {
    // SAFETY: Test stub delegates directly to `fn_ptr`.
    unsafe { fn_ptr(params) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mn_wm_format_block(
    _format: u32,
    _bytes: *mut u32,
    _w: *mut u32,
    _h: *mut u32,
) -> c_int {
    -1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mn_wm_region_extent(
    _format: u32,
    _width: u64,
    _height: u64,
    _depth: u64,
    _bytes_per_row: u64,
    _bytes_per_image: u64,
) -> u64 {
    u64::MAX
}

const MOCK_N: usize = 25;

static MOCK_FIELDS_D3D_IN: [MnWmField; 2] = [
    MnWmField {
        offset: 0,
        kind: WMF_HANDLE_IN,
        hkind: MN_HK_D3D.0 as u8,
        own: 0,
        flags: 0,
        size: 0,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    },
    MnWmField {
        offset: 16,
        kind: WMF_HANDLE_IN,
        hkind: MN_HK_D3D.0 as u8,
        own: 0,
        flags: 0,
        size: 0,
        count_offset: 0,
        count_width: 0,
        nested: 0,
    },
];

static MOCK_FIELDS_HANDLE_OUT: [MnWmField; 1] = [MnWmField {
    offset: 16,
    kind: WMF_HANDLE_OUT,
    hkind: MN_HK_D3D.0 as u8,
    own: 0,
    flags: 0,
    size: 0,
    count_offset: 0,
    count_width: 0,
    nested: 0,
}];

static MOCK_FIELDS_DATA_IN: [MnWmField; 1] = [MnWmField {
    offset: 16,
    kind: WMF_IN,
    hkind: 0,
    own: 0,
    flags: 0,
    size: 16,
    count_offset: 0,
    count_width: 0,
    nested: 0,
}];

const fn empty_call() -> MnWmCall {
    MnWmCall {
        name: ptr::null(),
        params_size: 0,
        mode: MN_WM_QUEUED,
        special: MN_SP_NONE,
        nfields: 0,
        refuse_status: 0,
        fields: ptr::null(),
        tables: ptr::null(),
    }
}

static MOCK_CALLS: [MnWmCall; MOCK_N] = {
    let mut c = [empty_call(); MOCK_N];
    // 16: eligible fast_d3d call (2 WMF_HANDLE_IN, params_size 32, queued)
    c[16] = MnWmCall {
        name: c"ID3D12GraphicsCommandList::DrawInstanced".as_ptr(),
        params_size: 32,
        mode: MN_WM_QUEUED,
        special: MN_SP_NONE,
        nfields: 2,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 17: queue op + no_drain_others (ID3D12CommandQueue::Signal)
    c[17] = MnWmCall {
        name: c"ID3D12CommandQueue::Signal".as_ptr(),
        params_size: 24,
        mode: MN_WM_SYNC,
        special: MN_SP_NONE,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 18: queue op + drains others (ID3D12CommandQueue::ExecuteCommandLists)
    c[18] = MnWmCall {
        name: c"ID3D12CommandQueue::ExecuteCommandLists".as_ptr(),
        params_size: 32,
        mode: MN_WM_QUEUED,
        special: MN_SP_NONE,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_DATA_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 19: IDXGISwapChain::Present -> excluded from fast_d3d, is queue op
    c[19] = MnWmCall {
        name: c"IDXGISwapChain::Present".as_ptr(),
        params_size: 24,
        mode: MN_WM_SYNC,
        special: MN_SP_NONE,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 20: has_handle_out -> excluded from fast_d3d
    c[20] = MnWmCall {
        name: c"ID3D12Device::CreateFence".as_ptr(),
        params_size: 32,
        mode: MN_WM_SYNC,
        special: MN_SP_NONE,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_HANDLE_OUT.as_ptr(),
        tables: ptr::null(),
    };
    // 21: arena method -> arena_create, excluded from fast_d3d
    c[21] = MnWmCall {
        name: c"ID3D12Device::CreateHeap".as_ptr(),
        params_size: 32,
        mode: MN_WM_SYNC,
        special: MN_SP_NONE,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 22: special -> excluded from fast_d3d
    c[22] = MnWmCall {
        name: c"IDXGIAdapter::GetDesc".as_ptr(),
        params_size: 24,
        mode: MN_WM_SYNC,
        special: MN_SP_D3D,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 23: params_size > 64 -> excluded from fast_d3d
    c[23] = MnWmCall {
        name: c"ID3D12Device::BigCall".as_ptr(),
        params_size: 72,
        mode: MN_WM_SYNC,
        special: MN_SP_NONE,
        nfields: 1,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    // 24: `::Export` entry -> excluded from fast_d3d even when fields are all WMF_HANDLE_IN
    c[24] = MnWmCall {
        name: c"::TestExport".as_ptr(),
        params_size: 32,
        mode: MN_WM_SYNC,
        special: MN_SP_NONE,
        nfields: 2,
        refuse_status: 0,
        fields: MOCK_FIELDS_D3D_IN.as_ptr(),
        tables: ptr::null(),
    };
    c
};

static MOCK_ARENA_CALLS: [u8; MOCK_N] = [0; MOCK_N];
static mut MOCK_STUBS: [Option<mn_metal_host::wm::marshal::TableInvokeFn>; MOCK_N] = [None; MOCK_N];

pub(super) fn mock_calls_slice() -> &'static [MnWmCall] {
    &MOCK_CALLS
}

pub(super) fn mock_arena_calls_slice() -> &'static [u8] {
    &MOCK_ARENA_CALLS
}

pub(super) fn mock_stubs_ptr() -> *mut Option<mn_metal_host::wm::marshal::TableInvokeFn> {
    (&raw mut MOCK_STUBS).cast()
}

#[test]
fn fast_d3d_and_queue_op_classification() {
    let _g = crate::test_lock();
    let t = DispatchTables::build(&MOCK_CALLS, &MOCK_ARENA_CALLS);

    // 16 is eligible for fast_d3d.
    assert!(t.fast_d3d[16].ok);
    assert_eq!(t.fast_d3d[16].nfields, 2);
    assert_eq!(t.fast_d3d[16].offs[..2], [0, 16]);

    // 17 is both fast_d3d eligible AND a queue_op + no_drain_others.
    assert!(t.fast_d3d[17].ok);
    assert!(t.queue_op_table[17]);
    assert!(t.no_drain_others[17]);

    // 18 has WMF_IN -> not fast_d3d, is queue_op, drains others.
    assert!(!t.fast_d3d[18].ok);
    assert!(t.queue_op_table[18]);
    assert!(!t.no_drain_others[18]);

    // 19 is Present -> excluded from fast_d3d, is queue_op, present_ids[0] == 19.
    assert_eq!(t.present_ids[0], 19);
    assert!(!t.fast_d3d[19].ok);
    assert!(t.queue_op_table[19]);

    // 20 (WMF_HANDLE_OUT), 21 (arena method), 22 (MN_SP_D3D), 23 (> 64 bytes), 24 (::Export) -> excluded from fast_d3d.
    assert!(!t.fast_d3d[20].ok && t.has_handle_out[20]);
    assert!(!t.fast_d3d[21].ok && t.arena_create[21]);
    assert!(!t.fast_d3d[22].ok);
    assert!(!t.fast_d3d[23].ok);
    assert!(!t.fast_d3d[24].ok);

    // Verify hooks expose queue_op & needs_drain_others consistently.
    // SAFETY: `mn_vm_hooks.is_queue_op` and `needs_drain_others` accept any op u32.
    unsafe {
        let is_q = mn_vm_hooks.is_queue_op.unwrap();
        let drain = mn_vm_hooks.needs_drain_others.unwrap();
        assert_eq!(is_q(0x1000), 1); // < MN_OP_D3D
        assert_eq!(is_q(MN_OP_D3D + 16), 0);
        assert_eq!(is_q(MN_OP_D3D + 17), 1);
        assert_eq!(is_q(MN_OP_D3D + 9999), 1); // out-of-range defaults to 1
        assert_eq!(drain(MN_OP_D3D + 17), 0); // Signal: no_drain_others
        assert_eq!(drain(MN_OP_D3D + 18), 1); // ExecuteCommandLists: drains others
    }
}

#[test]
fn family_ops_bounds_and_dispatch_validation() {
    let _g = crate::test_lock();
    let mut ring = [0u64; 8];
    let mut reply = [0u8; 128];
    let mut reply_len = 0u32;

    // Unknown method id >= calls.len() returns MN_EINVAL.
    // SAFETY: Valid ring_state and reply_len pointers.
    assert_eq!(
        unsafe {
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + 999,
                ptr::null(),
                0,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            )
        },
        MN_EINVAL
    );

    // Record shorter than params_size returns MN_EINVAL.
    // SAFETY: Valid ring_state and reply_len pointers.
    assert_eq!(
        unsafe {
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + 16,
                reply.as_ptr().cast(),
                8,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            )
        },
        MN_EINVAL
    );

    // Family op bounds checks: short release, short query, bad handle query, short notify/arena/blob/shown, null actions reply, guest-only op -> ENOSYS.
    let small = [0u8; 4];
    // SAFETY: Valid pointers for each boundary check.
    unsafe {
        assert_eq!(
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + MN_D3D_OP_RELEASE,
                small.as_ptr().cast(),
                4,
                ptr::null_mut(),
                0,
                &raw mut reply_len,
            ),
            MN_EINVAL
        );
        assert_eq!(
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + MN_D3D_OP_QUERY,
                small.as_ptr().cast(),
                4,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            ),
            MN_EINVAL
        );
        let bad_q = MnD3dQuery {
            handle: 0xdead,
            iid: [0; 16],
            out: 1,
        };
        assert_eq!(
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + MN_D3D_OP_QUERY,
                (&raw const bad_q).cast(),
                size_of::<MnD3dQuery>() as u32,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            ),
            MN_STATUS_INVALID_HANDLE as i32
        );
        let bad_b = MnD3dBlob {
            handle: 0xdead,
            offset: 0,
            len: 8,
        };
        assert_eq!(
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + MN_D3D_OP_BLOB,
                (&raw const bad_b).cast(),
                size_of::<MnD3dBlob>() as u32,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                &raw mut reply_len,
            ),
            MN_STATUS_INVALID_HANDLE as i32
        );
        assert_eq!(
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + MN_D3D_OP_ACTIONS,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                &raw mut reply_len,
            ),
            MN_EINVAL
        );
        assert_eq!(
            mn_vm_dispatch(
                42,
                ring.as_mut_ptr().cast(),
                MN_OP_D3D + crate::types::MN_D3D_OP_TRACE,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                &raw mut reply_len,
            ),
            MN_ENOSYS
        );
    }

    // Cleanup test context.
    // SAFETY: `ring` and `42` are valid.
    unsafe {
        mn_vm_hooks.ring_end.unwrap()(42, ring.as_mut_ptr().cast());
        mn_vm_hooks.context_end.unwrap()(42);
    }
}

#[test]
fn result_device_removed_and_not_in_dxmt() {
    let _g = crate::test_lock();

    let mut ctx = MnWmCtx {
        ctx_id: 99,
        ht: ptr::null_mut(),
        failures: AtomicU64::new(0),
        presented: AtomicU64::new(0),
        notify: core::sync::atomic::AtomicPtr::new(ptr::null_mut()),
        d3d_removed: AtomicU32::new(0),
        refused_said: AtomicU32::new(0),
        nil_present_logs: AtomicU32::new(0),
    };
    let outer = CUR.get();
    // Non-negative HRESULT returns before touching CUR.call.
    CUR.set(CurCall {
        c: &raw mut ctx,
        call: ptr::null(),
        id: 16,
        sync: false,
    });
    mn_d3d_result(0);
    mn_d3d_result(1);

    CUR.set(CurCall {
        c: &raw mut ctx,
        call: &raw const MOCK_CALLS[16],
        id: 16,
        sync: true,
    });
    mn_d3d_result(MN_D3D_E_FAIL);
    assert_eq!(ctx.d3d_removed.load(Ordering::SeqCst), 0);

    mn_d3d_result(MN_D3D_DEVICE_REMOVED);
    assert_eq!(
        ctx.d3d_removed.load(Ordering::SeqCst),
        MN_D3D_DEVICE_REMOVED as u32
    );
    // Subsequent removal codes keep the first one.
    mn_d3d_result(DXGI_ERROR_DEVICE_HUNG as i32);
    assert_eq!(
        ctx.d3d_removed.load(Ordering::SeqCst),
        MN_D3D_DEVICE_REMOVED as u32
    );
    CUR.set(outer);

    let mut ret = 0u64;
    // SAFETY: `ret` is writable.
    assert_eq!(unsafe { mn_d3d_not_in_dxmt(16, &raw mut ret) }, 0);
    assert_eq!(ret, u64::from(MN_D3D_E_NOTIMPL as u32));
}

#[test]
fn fast_path_null_self_handle_returns_invalid_handle() {
    let _g = crate::test_lock();
    static STUB_CALLS: AtomicU64 = AtomicU64::new(0);
    unsafe extern "C" fn count_stub(_params: *mut c_void) -> u32 {
        STUB_CALLS.fetch_add(1, Ordering::Relaxed);
        0
    }
    STUB_CALLS.store(0, Ordering::Relaxed);
    unsafe {
        mn_d3d_set_dir(c"/tmp".as_ptr());
        MOCK_STUBS[16] = Some(count_stub);
    }

    let mut ring = [0u64; 8];
    let mut params = [0u64; 4]; // `self_` at offset 0 is 0
    params[2] = 0x1234; // second handle non-zero
    let mut reply_len = 0u32;

    let rc = unsafe {
        mn_vm_dispatch(
            43,
            ring.as_mut_ptr().cast(),
            MN_OP_D3D + 16,
            params.as_ptr().cast(),
            size_of::<[u64; 4]>() as u32,
            ptr::null_mut(),
            0,
            &raw mut reply_len,
        )
    };
    assert_eq!(rc, MN_STATUS_INVALID_HANDLE as i32);
    assert_eq!(STUB_CALLS.load(Ordering::Relaxed), 0);

    unsafe {
        MOCK_STUBS[16] = None;
        mn_vm_hooks.ring_end.unwrap()(43, ring.as_mut_ptr().cast());
        mn_vm_hooks.context_end.unwrap()(43);
    }
}

#[test]
fn untracked_dispatch_leaves_memory_call_baseline() {
    let _g = crate::test_lock();
    static STUB_CALLS: AtomicU64 = AtomicU64::new(0);
    unsafe extern "C" fn count_stub(_params: *mut c_void) -> u32 {
        STUB_CALLS.fetch_add(1, Ordering::Relaxed);
        0
    }
    STUB_CALLS.store(0, Ordering::Relaxed);
    // Baseline: no pending memory-tracking state on this thread.
    assert_eq!(mn_d3d_memory_end(), 0);
    assert_eq!(crate::memory::mn_d3d_memory_largest(), 0);

    let mut ring = [0u64; 8];
    // Method 24 (`::TestExport`) is not fast-path eligible and skips the self-handle check;
    // zero handles need no translation, so the stub runs on both async and sync dispatches.
    let params = [0u64; 4];
    let mut reply = [0u8; 32]; // sync replies must fit `params_size` (32 B)
    let mut reply_len = 0u32;
    unsafe {
        mn_d3d_set_dir(c"/tmp".as_ptr());
        MOCK_STUBS[24] = Some(count_stub);
    }

    // H8: non-arena methods skip `mn_d3d_memory_begin`/`_end` entirely (async: no reply;
    // sync: not arena-backed). Both must return the stub status, never MN_D3D_NEED_ARENA,
    // and leave the TLS `CALL` state at its baseline.
    let rc_async = unsafe {
        mn_vm_dispatch(
            44,
            ring.as_mut_ptr().cast(),
            MN_OP_D3D + 24,
            params.as_ptr().cast(),
            size_of::<[u64; 4]>() as u32,
            ptr::null_mut(),
            0,
            &raw mut reply_len,
        )
    };
    let rc_sync = unsafe {
        mn_vm_dispatch(
            44,
            ring.as_mut_ptr().cast(),
            MN_OP_D3D + 24,
            params.as_ptr().cast(),
            size_of::<[u64; 4]>() as u32,
            reply.as_mut_ptr().cast(),
            reply.len() as u32,
            &raw mut reply_len,
        )
    };
    assert_eq!(rc_async, 0);
    assert_eq!(rc_sync, 0);
    assert_eq!(STUB_CALLS.load(Ordering::Relaxed), 2);
    assert_eq!(mn_d3d_memory_end(), 0);
    assert_eq!(crate::memory::mn_d3d_memory_largest(), 0);

    unsafe {
        MOCK_STUBS[24] = None;
        mn_vm_hooks.ring_end.unwrap()(44, ring.as_mut_ptr().cast());
        mn_vm_hooks.context_end.unwrap()(44);
    }
}

#[test]
fn shown_handler_cache_identity_and_eviction() {
    let _g = crate::test_lock();
    unsafe extern "C" fn noop(_ctx: *mut c_void) {}
    let ctx = ptr::without_provenance_mut::<c_void>(7);
    // H2: the same ctx_id reuses one cached block (clone = refcount bump, no allocation).
    let h1 = shown_handler_for(77, noop, ctx);
    let h2 = shown_handler_for(77, noop, ctx);
    assert_eq!(h1.block_ptr(), h2.block_ptr());
    // A different ctx_id gets its own block.
    let h3 = shown_handler_for(78, noop, ctx);
    assert_ne!(h1.block_ptr(), h3.block_ptr());
    // Eviction (wired into `context_end`) drops the cache entry; the next lookup allocates.
    evict_shown_handler(77);
    let h4 = shown_handler_for(77, noop, ctx);
    assert_ne!(h1.block_ptr(), h4.block_ptr());
    evict_shown_handler(78);
    evict_shown_handler(77);
}
