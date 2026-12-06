#![allow(clippy::missing_safety_doc)]

#[cfg(any(test, feature = "alsa"))]
pub mod alsa;
#[cfg(any(test, feature = "input"))]
pub mod input;

#[cfg(all(not(test), feature = "input", not(feature = "alsa")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(
    argc: core::ffi::c_int,
    argv: *mut *mut core::ffi::c_char,
) -> core::ffi::c_int {
    // SAFETY: Caller passes valid C `argc` and `argv` from the C runtime entrypoint.
    unsafe { input::mn_input_main(argc, argv) }
}
