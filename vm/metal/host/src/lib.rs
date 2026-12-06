pub mod executor;
pub mod ring;
pub mod testops;
pub mod wm;

#[cfg(not(test))]
fn keep_wm_ffi_exports() {
    let wm_exports: [*const (); 28] = [
        wm::htable::mn_ht_new as *const (),
        wm::htable::mn_ht_free as *const (),
        wm::htable::mn_ht_bind as *const (),
        wm::htable::mn_ht_bind_encoder as *const (),
        wm::htable::mn_ht_get as *const (),
        wm::htable::mn_ht_retain as *const (),
        wm::htable::mn_ht_release as *const (),
        wm::htable::mn_ht_sweep as *const (),
        wm::htable::mn_ht_pool_push as *const (),
        wm::htable::mn_ht_pool_pop as *const (),
        wm::htable::mn_ht_ring_end as *const (),
        wm::htable::mn_ht_set_encoder_closer as *const (),
        wm::htable::mn_ht_mark_encoder as *const (),
        wm::htable::mn_ht_try_close_encoder as *const (),
        wm::htable::mn_ht_live as *const (),
        wm::htable::mn_ht_deferred as *const (),
        wm::loader::mn_wm_load as *const (),
        wm::loader::mn_wm_set_event_hook as *const (),
        core::ptr::from_ref(&wm::loader::mn_wm_funcs).cast(),
        core::ptr::from_ref(&wm::loader::mn_wm_is_real).cast(),
        wm::invoke::mn_wm_autorelease_push as *const (),
        wm::invoke::mn_wm_autorelease_pop as *const (),
        wm::invoke::mn_wm_invoke as *const (),
        wm::invoke::mn_wm_end_encoder as *const (),
        core::ptr::from_ref(&wm::invoke::mn_wm_d3d_release).cast(),
        wm::invoke::mn_wm_release_object as *const (),
        wm::events::mn_wm_listener_release as *const (),
        wm::events::mn_wm_listener_special as *const (),
    ];
    let present_exports: [*const (); 6] = [
        wm::present::mn_wm_present_native as *const (),
        wm::present::mn_wm_present_count as *const (),
        wm::present::mn_wm_present_probe as *const (),
        wm::present::mn_desired_max_drawables as *const (),
        wm::present::mn_wm_on_shown as *const (),
        wm::present::mn_wm_present_special as *const (),
    ];
    let c2_exports: [*const (); 27] = [
        wm::dispatch::mn_wm_context as *const (),
        wm::dispatch::mn_wm_dispatch as *const (),
        wm::dispatch::mn_wm_dispatch_test as *const (),
        wm::dispatch::mn_wm_present_probe_of as *const (),
        core::ptr::from_ref(&wm::dispatch::mn_wm_hooks).cast(),
        wm::marshal::mn_wm_host_call as *const (),
        wm::marshal::mn_wm_host_call_table as *const (),
        wm::marshal::mn_wm_alloc as *const (),
        wm::marshal::mn_wm_take as *const (),
        wm::marshal::mn_wm_bind_out as *const (),
        wm::marshal::mn_wm_ring_end as *const (),
        wm::marshal::mn_wm_in_batch_pool as *const (),
        wm::marshal::mn_wm_batch_pool_push as *const (),
        wm::marshal::mn_wm_batch_pool_pop as *const (),
        wm::memory::mn_wm_special as *const (),
        wm::memory::mn_wm_drop_hold as *const (),
        wm::memory::mn_wm_notify_attach as *const (),
        wm::memory::mn_wm_ctx_end as *const (),
        wm::memory::mn_wm_will_release as *const (),
        wm::memory::mn_notifyq_new as *const (),
        wm::memory::mn_notifyq_post as *const (),
        wm::memory::mn_notifyq_put as *const (),
        wm::cmdlist::mn_wm_encode as *const (),
        wm::slots::mn_wm_sm50 as *const (),
        wm::slots::mn_wm_enumerate as *const (),
        wm::slots::mn_wm_constants as *const (),
        wm::slots::mn_wm_paths as *const (),
    ];
    let sm50_rel = wm::slots::mn_wm_sm50_release as *const ();
    std::hint::black_box((wm_exports, present_exports, c2_exports, sm50_rel));
    #[cfg(any(feature = "wm-guest-core", feature = "wm-guest-winemetal"))]
    mn_metal_guest::keep_ffi_exports();
}

/// Ensures the linker retains all C ABI symbols exported by `mn-metal-host` when linked as an rlib.
#[cfg(feature = "executor")]
pub fn keep_ffi_exports() {
    #[cfg(not(test))]
    {
        let exports: [*const (); 11] = [
            executor::mn_executor_start as *const (),
            executor::mn_executor_spin_ns as *const (),
            executor::mn_executor_snapshot as *const (),
            executor::mn_executor_passed as *const (),
            executor::mn_executor_blob as *const (),
            executor::mn_executor_blob_hold as *const (),
            executor::mn_executor_blob_release as *const (),
            executor::mn_executor_trap as *const (),
            executor::mn_executor_notified as *const (),
            executor::mn_executor_async_failures as *const (),
            testops::mn_testops as *const (),
        ];
        std::hint::black_box(exports);
        keep_wm_ffi_exports();
    }
}

/// Ensures the linker retains `mn_testops` and `wm` symbols when built without the `executor` feature.
#[cfg(not(feature = "executor"))]
pub fn keep_ffi_exports() {
    #[cfg(not(test))]
    {
        let exports: [*const (); 1] = [testops::mn_testops as *const ()];
        std::hint::black_box(exports);
        keep_wm_ffi_exports();
    }
}
