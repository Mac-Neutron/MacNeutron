//! Host-side Direct3D forwarding (`vm/d3d/host/{dispatch,memory,events,window}.c`).

pub mod dispatch;
pub mod events;
pub mod memory;
pub mod native;
#[cfg(all(not(test), has_stubs))]
#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code
)]
pub mod stubs {
    include!(env!("MN_D3D_STUBS_RS"));
}
pub mod types;
pub mod window;

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ensures the linker retains all C ABI symbols exported by `mn-d3d-host` and `mn-metal-host`.
pub fn keep_ffi_exports() {
    #[cfg(not(test))]
    {
        let exports: [*const (); 51] = [
            memory::mn_d3d_arena_add as *const (),
            memory::mn_d3d_memory_hooks as *const (),
            memory::mn_d3d_memory_begin as *const (),
            memory::mn_d3d_memory_end as *const (),
            memory::mn_d3d_memory_largest as *const (),
            memory::mn_d3d_memory_want as *const (),
            memory::mn_d3d_arena_fits as *const (),
            memory::mn_d3d_arena_of as *const (),
            memory::mn_d3d_arenas_end as *const (),
            memory::mn_d3d_arena_free as *const (),
            events::mn_d3d_events_attach as *const (),
            events::mn_d3d_events_end as *const (),
            events::mn_d3d_events_live as *const (),
            events::mn_d3d_drawable as *const (),
            events::mn_d3d_shown_event as *const (),
            events::mn_d3d_mirror_raise as *const (),
            events::mn_d3d_fence_new as *const (),
            events::mn_d3d_fence_gone as *const (),
            events::mn_d3d_fence_raise as *const (),
            events::mn_d3d_fence_set as *const (),
            events::mn_d3d_event_relay_multi as *const (),
            events::mn_d3d_event_relay_fence as *const (),
            events::mn_d3d_event_relay as *const (),
            events::mn_d3d_fence_relay as *const (),
            events::mn_d3d_relay_done as *const (),
            window::mn_d3d_window_set as *const (),
            window::mn_d3d_window_of as *const (),
            window::mn_d3d_displays_set as *const (),
            window::mn_d3d_actions_take as *const (),
            window::mn_d3d_windows_end as *const (),
            window::mn_d3d_wsi_hooks as *const (),
            dispatch::mn_vm_dispatch as *const (),
            dispatch::mn_vm_dispatch_test as *const (),
            dispatch::mn_d3d_set_dir as *const (),
            dispatch::mn_d3d_load as *const (),
            dispatch::mn_d3d_set_trace as *const (),
            dispatch::mn_d3d_trace_flush as *const (),
            dispatch::mn_d3d_result as *const (),
            dispatch::mn_d3d_not_in_dxmt as *const (),
            dispatch::mn_d3d_current_ctx as *const (),
            core::ptr::from_ref(&dispatch::mn_vm_hooks).cast(),
            core::ptr::from_ref(&dispatch::mn_not_impl).cast(),
            native::mn_d3d_native_release as *const (),
            native::mn_d3d_native_query as *const (),
            native::mn_d3d_native_blob as *const (),
            native::mn_d3d_identity_of as *const (),
            native::mn_d3d_identity_add as *const (),
            native::mn_d3d_identity_drop as *const (),
            native::mn_d3d_answers as *const (),
            native::mn_d3d_objects_out as *const (),
            native::mn_d3d_fence_completed as *const (),
        ];
        std::hint::black_box(exports);
        mn_d3d_guest::keep_ffi_exports();
        mn_metal_host::keep_ffi_exports();
        #[cfg(feature = "d3d-loopback")]
        mn_metal_guest::keep_ffi_exports();
    }
}
