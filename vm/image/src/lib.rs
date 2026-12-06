#![allow(clippy::missing_safety_doc)]

#[cfg(any(test, feature = "clock-sync"))]
pub mod clock_sync;
#[cfg(any(test, feature = "pad"))]
pub mod pad;
#[cfg(any(test, feature = "tso-litmus"))]
pub mod tso_litmus;

#[cfg(all(
    not(test),
    feature = "clock-sync",
    not(feature = "pad"),
    not(feature = "tso-litmus")
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(
    _argc: core::ffi::c_int,
    _argv: *mut *mut core::ffi::c_char,
) -> core::ffi::c_int {
    clock_sync::mn_clock_sync_main()
}

#[cfg(all(
    not(test),
    feature = "pad",
    not(feature = "clock-sync"),
    not(feature = "tso-litmus")
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(
    argc: core::ffi::c_int,
    argv: *mut *mut core::ffi::c_char,
) -> core::ffi::c_int {
    // SAFETY: Caller passes valid C `argc` and `argv` from the C runtime entrypoint.
    unsafe { pad::mn_pad_main(argc, argv) }
}

#[cfg(all(
    not(test),
    feature = "tso-litmus",
    not(feature = "clock-sync"),
    not(feature = "pad")
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(
    argc: core::ffi::c_int,
    argv: *mut *mut core::ffi::c_char,
) -> core::ffi::c_int {
    // SAFETY: Caller passes valid C `argc` and `argv` from the C runtime entrypoint.
    unsafe { tso_litmus::mn_tso_litmus_main(argc, argv) }
}
