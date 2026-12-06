//! Guest-side Metal and Direct3D forwarding runtime (`mn-metal-guest`).

pub mod types;

#[cfg(feature = "ring")]
pub mod ring;

#[cfg(all(target_os = "linux", feature = "transport"))]
pub mod transport;

#[cfg(feature = "sm50-args32")]
pub mod sm50_args32;

#[cfg(feature = "wm-core")]
pub mod ghandles;

#[cfg(feature = "wm-core")]
pub mod galloc;

#[cfg(feature = "wm-core")]
pub mod cmdlist;

#[cfg(feature = "wm-core")]
pub mod marshal;

#[cfg(feature = "wm-core")]
pub mod slots;

#[cfg(feature = "winemetal")]
pub mod winemetal;

#[cfg(feature = "wow64")]
pub mod wow64;

#[cfg(feature = "d3d-unix")]
pub mod d3d_unix;

#[cfg(all(target_os = "linux", feature = "stub-ntdll"))]
pub mod stub_ntdll;

/// Ensures the linker retains every `#[unsafe(no_mangle)]` fn/static enabled by Cargo features
/// when linked as a staticlib/rlib.
pub fn keep_ffi_exports() {
    #[cfg(not(test))]
    {
        #[cfg(feature = "ring")]
        {
            let ring_exports: [*const (); 6] = [
                ring::mn_ring_view_init as *const (),
                ring::mn_ring_reserve as *const (),
                ring::mn_ring_publish as *const (),
                ring::mn_ring_next as *const (),
                ring::mn_ring_done as *const (),
                ring::mn_ring_try_park as *const (),
            ];
            let unpark = ring::mn_ring_unpark as *const ();
            std::hint::black_box((ring_exports, unpark));
        }

        #[cfg(all(target_os = "linux", feature = "transport"))]
        {
            let tr_exports: [*const (); 16] = [
                transport::mn_open as *const (),
                transport::mn_blob_alloc as *const (),
                transport::mn_blob_alloc_low as *const (),
                transport::mn_blob_free as *const (),
                transport::mn_send as *const (),
                transport::mn_call as *const (),
                transport::mn_drained as *const (),
                transport::mn_queue as *const (),
                transport::mn_flush as *const (),
                transport::mn_call_flush as *const (),
                transport::mn_notify_wait as *const (),
                transport::mn_forget as *const (),
                transport::mn_ring_stats as *const (),
                transport::mn_ring_fenced as *const (),
                transport::mn_ring_header as *const (),
                transport::mn_set_spin_us as *const (),
            ];
            std::hint::black_box(tr_exports);
        }

        #[cfg(feature = "sm50-args32")]
        {
            let sm50_32: [*const (); 2] = [
                sm50_args32::mn_wm_sm50_args32 as *const (),
                sm50_args32::mn_wm_sm50_args_free as *const (),
            ];
            std::hint::black_box(sm50_32);
        }

        #[cfg(feature = "wm-core")]
        {
            let gh_exports: [*const (); 9] = [
                core::ptr::from_ref(&ghandles::mn_gh_on_free).cast(),
                ghandles::mn_gh_alloc as *const (),
                ghandles::mn_gh_attach as *const (),
                ghandles::mn_gh_attached as *const (),
                ghandles::mn_gh_retain as *const (),
                ghandles::mn_gh_release as *const (),
                ghandles::mn_gh_drop as *const (),
                ghandles::mn_gh_pool_push as *const (),
                ghandles::mn_gh_pool_pop as *const (),
            ];
            let ga_exports: [*const (); 10] = [
                core::ptr::from_ref(&galloc::mn_wm_wow64).cast(),
                galloc::mn_galloc as *const (),
                galloc::mn_gfree as *const (),
                galloc::mn_ghold as *const (),
                galloc::mn_gunhold as *const (),
                galloc::mn_glookup as *const (),
                galloc::mn_gptr as *const (),
                galloc::mn_gholders as *const (),
                galloc::mn_gdrain as *const (),
                galloc::mn_galloc_forget as *const (),
            ];
            let wm_exports: [*const (); 22] = [
                cmdlist::mn_wm_nodes as *const (),
                cmdlist::mn_wm_node_payload as *const (),
                core::ptr::from_ref(&marshal::mn_wm_texture_format).cast(),
                core::ptr::from_ref(&marshal::mn_wm_guest_handle).cast(),
                marshal::mn_wm_listener_queue as *const (),
                marshal::mn_wm_forget as *const (),
                marshal::mn_wm_scratch_done as *const (),
                marshal::mn_wm_emit as *const (),
                marshal::mn_wm_emit_none as *const (),
                marshal::mn_wm_emit_data as *const (),
                marshal::mn_wm_unwind as *const (),
                marshal::mn_wm_pack as *const (),
                marshal::mn_wm_pack_call as *const (),
                marshal::mn_wm_copy_back as *const (),
                marshal::mn_wm_unpack_call as *const (),
                marshal::mn_wm_unpack as *const (),
                slots::mn_wm_sm50_pack as *const (),
                slots::mn_wm_sm50_unpack as *const (),
                slots::mn_wm_enumerate_pack as *const (),
                slots::mn_wm_enumerate_unwind as *const (),
                slots::mn_wm_enumerate_unpack as *const (),
                slots::mn_wm_constants_emit as *const (),
            ];
            std::hint::black_box((gh_exports, ga_exports, wm_exports));
        }

        #[cfg(feature = "winemetal")]
        {
            #[cfg(not(target_arch = "x86"))]
            let tbl: *const () = core::ptr::from_ref(&winemetal::__wine_unix_call_funcs).cast();
            #[cfg(target_arch = "x86")]
            let tbl: *const () = core::ptr::from_ref(&winemetal::mn_wm_table64).cast();
            std::hint::black_box((tbl, winemetal::mn_wm_stats as *const ()));
        }

        #[cfg(feature = "wow64")]
        {
            #[cfg(target_arch = "x86")]
            let tbl32: *const () = core::ptr::from_ref(&wow64::__wine_unix_call_funcs).cast();
            #[cfg(not(target_arch = "x86"))]
            let tbl32: *const () = core::ptr::from_ref(&wow64::__wine_unix_call_wow64_funcs).cast();
            std::hint::black_box(tbl32);
        }

        #[cfg(feature = "d3d-unix")]
        {
            let d3d_exports: [*const (); 2] = [
                d3d_unix::mn_d3d_unix_call as *const (),
                d3d_unix::mn_d3d_unix_call32 as *const (),
            ];
            std::hint::black_box(d3d_exports);
        }

        #[cfg(all(target_os = "linux", feature = "stub-ntdll"))]
        {
            let stub_exports: [*const (); 4] = [
                stub_ntdll::NtSetEvent as *const (),
                stub_ntdll::NtClose as *const (),
                stub_ntdll::mn_stub_signalled as *const (),
                stub_ntdll::NtAllocateVirtualMemory as *const (),
            ];
            std::hint::black_box(stub_exports);
        }
    }
}
