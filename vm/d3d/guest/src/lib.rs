//! Guest-side Direct3D format sizing and Win32 WSI helpers (`vm/d3d/guest`).

pub mod formats;
#[cfg(any(test, feature = "proxy"))]
pub mod proxy;
pub mod wsi;

/// MSVC CRT symbols referenced by `std` on `*-pc-windows-msvc` when linked with `llvm-mingw`.
#[cfg(all(
    windows,
    target_env = "msvc",
    any(target_arch = "x86", target_arch = "x86_64")
))]
#[unsafe(export_name = "_fltused")]
pub static FLTUSED: i32 = 0;

/// Dummy `type_info` vtable referenced by `std::panicking` (`__rust_panic_type_info`) on `-msvc`
/// when linked against `llvm-mingw`'s CRT; `panic = "abort"` never dispatches through it.
#[cfg(all(
    windows,
    target_env = "msvc",
    any(target_arch = "x86", target_arch = "x86_64")
))]
#[unsafe(export_name = "??_7type_info@@6B@")]
pub static TYPE_INFO_VFTABLE: [usize; 1] = [0];

#[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
core::arch::global_asm!(".globl __chkstk", "__chkstk:", "jmp ___chkstk_ms");

#[cfg(all(windows, target_env = "msvc", target_arch = "x86"))]
core::arch::global_asm!(
    ".globl __chkstk",
    "__chkstk:",
    "jmp ___chkstk",
    ".globl __tls_array",
    ".set __tls_array, 0x2c",
);

/// Ensures the linker retains all C ABI symbols exported by `mn-d3d-guest`.
pub fn keep_ffi_exports() {
    let format_exports: [*const (); 6] = [
        formats::mn_format_of_c as *const (),
        formats::mn_res_of_c as *const (),
        formats::mn_described_ok_c as *const (),
        formats::mn_subresources_c as *const (),
        formats::mn_subresource_bytes_c as *const (),
        formats::mn_data_fits_c as *const (),
    ];
    core::hint::black_box(format_exports);

    #[cfg(windows)]
    {
        let wsi_exports: [*const (); 21] = [
            wsi::mn_wsi_get_default_monitor as *const (),
            wsi::mn_wsi_enum_monitors as *const (),
            wsi::mn_wsi_get_display_name as *const (),
            wsi::mn_wsi_get_desktop_coordinates as *const (),
            wsi::mn_wsi_get_display_mode as *const (),
            wsi::mn_wsi_get_current_display_mode as *const (),
            wsi::mn_wsi_get_desktop_display_mode as *const (),
            wsi::mn_wsi_get_window_size as *const (),
            wsi::mn_wsi_resize_window as *const (),
            wsi::mn_wsi_set_window_mode as *const (),
            wsi::mn_wsi_save_window_state as *const (),
            wsi::mn_wsi_enter_fullscreen_mode as *const (),
            wsi::mn_wsi_leave_fullscreen_mode as *const (),
            wsi::mn_wsi_restore_display_mode as *const (),
            wsi::mn_wsi_get_window_monitor as *const (),
            wsi::mn_wsi_is_window as *const (),
            wsi::mn_wsi_update_fullscreen_window as *const (),
            wsi::mn_wsi_is_foreground as *const (),
            wsi::mn_wsi_is_minimized as *const (),
            wsi::mn_wsi_is_process_foreground as *const (),
            wsi::mn_wsi_minimize_window as *const (),
        ];
        core::hint::black_box(wsi_exports);
    }

    #[cfg(feature = "proxy")]
    proxy::keep_ffi_exports();
}
