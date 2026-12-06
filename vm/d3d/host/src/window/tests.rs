use super::*;

static CAPTURED_HOOKS: Mutex<Option<WmtWsiHooks>> = Mutex::new(None);

unsafe extern "C" fn capture_wsi_hooks(ptr: *const c_void) {
    // SAFETY: `mn_d3d_wsi_hooks` passes `&WSI_HOOKS`.
    let hooks = unsafe { *ptr.cast::<WmtWsiHooks>() };
    *CAPTURED_HOOKS.lock().unwrap_or_else(|e| e.into_inner()) = Some(hooks);
}

fn push_display_bytes(buf: &mut Vec<u8>, d: &MnD3dDisplay, modes: &[MnD3dMode]) {
    // SAFETY: `MnD3dDisplay` is `#[repr(C)]` POD.
    let d_bytes =
        unsafe { slice::from_raw_parts((&raw const *d).cast::<u8>(), size_of::<MnD3dDisplay>()) };
    buf.extend_from_slice(d_bytes);
    for m in modes {
        // SAFETY: `MnD3dMode` is `#[repr(C)]` POD.
        let m_bytes =
            unsafe { slice::from_raw_parts((&raw const *m).cast::<u8>(), size_of::<MnD3dMode>()) };
        buf.extend_from_slice(m_bytes);
    }
}

#[test]
fn window_set_of_and_sequence_order() {
    let _g = crate::test_lock();

    let w1 = MnD3dWindow {
        hwnd: 0x100,
        monitor: 0x10,
        width: 1280,
        height: 720,
        flags: 4,
        x: 10,
        y: 20,
        monitor_width: 1920,
        monitor_height: 1080,
        pad: 0,
    };
    let w2 = MnD3dWindow {
        hwnd: 0x200,
        monitor: 0x20,
        width: 1920,
        height: 1080,
        flags: 2,
        ..Default::default()
    };
    // SAFETY: Valid pointers.
    unsafe {
        assert_eq!(mn_d3d_window_set(1, &raw const w1), 0);
        assert_eq!(mn_d3d_window_set(2, &raw const w2), 0);
    }

    let mut out = MnD3dWindow::default();
    // SAFETY: `out` is writable.
    unsafe {
        assert_eq!(mn_d3d_window_of(1, 0x100, &raw mut out), 1);
        assert_eq!(out.width, 1280);
        // ctx_id 0 returns latest across all contexts (w2).
        assert_eq!(mn_d3d_window_of(0, 0, &raw mut out), 1);
        assert_eq!(out.hwnd, 0x200);
        // hwnd 0 returns ctx's latest window.
        assert_eq!(mn_d3d_window_of(1, 0, &raw mut out), 1);
        assert_eq!(out.hwnd, 0x100);
    }

    mn_d3d_windows_end(1);
    mn_d3d_windows_end(2);
    // SAFETY: `out` is writable.
    assert_eq!(unsafe { mn_d3d_window_of(0, 0, &raw mut out) }, 0);
}

#[test]
fn displays_validation_and_wsi_hooks() {
    let _g = crate::test_lock();

    // Rejects malformed payloads: < 8 bytes, 0 modes, truncated modes.
    let short = [0u8; 4];
    // SAFETY: `short` has 4 bytes.
    assert_eq!(
        unsafe { mn_d3d_displays_set(1, short.as_ptr().cast(), 4) },
        -1
    );

    let mut bad_zero_modes = vec![0u8; 8];
    bad_zero_modes[0..4].copy_from_slice(&1u32.to_ne_bytes());
    let mut disp = MnD3dDisplay {
        monitor: 0xAA,
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
        name: [0; 32],
        modes: 0,
        pad: 0,
    };
    push_display_bytes(&mut bad_zero_modes, &disp, &[]);
    // SAFETY: Valid slice.
    assert_eq!(
        unsafe {
            mn_d3d_displays_set(
                1,
                bad_zero_modes.as_ptr().cast(),
                bad_zero_modes.len() as u32,
            )
        },
        -1
    );

    // Valid displays payload with 2 modes.
    disp.modes = 2;
    disp.name[0] = u16::from(b'D');
    let m0 = MnD3dMode {
        width: 1920,
        height: 1080,
        refresh_num: 60,
        refresh_den: 1,
    };
    let m1 = MnD3dMode {
        width: 1280,
        height: 720,
        refresh_num: 120,
        refresh_den: 1,
    };
    let mut payload = vec![0u8; 8];
    payload[0..4].copy_from_slice(&1u32.to_ne_bytes());
    push_display_bytes(&mut payload, &disp, &[m0, m1]);

    // SAFETY: Valid payload slice.
    assert_eq!(
        unsafe { mn_d3d_displays_set(5, payload.as_ptr().cast(), payload.len() as u32) },
        0
    );

    let w = MnD3dWindow {
        hwnd: 0x555,
        monitor: 0xAA,
        width: 800,
        height: 600,
        flags: 4,
        ..Default::default()
    };
    // SAFETY: `w` is valid.
    assert_eq!(unsafe { mn_d3d_window_set(5, &raw const w) }, 0);

    // SAFETY: `capture_wsi_hooks` matches `mn_d3d_wsi_hooks` callback signature.
    unsafe { mn_d3d_wsi_hooks(Some(capture_wsi_hooks)) };
    let hooks = CAPTURED_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap();

    let mut ww = WmtWsiWindow::default();
    // SAFETY: Calling captured `hook_window`.
    assert_eq!(unsafe { hooks.window.unwrap()(0x555, &raw mut ww) }, 1);
    assert_eq!((ww.monitor, ww.width, ww.height), (0xAA, 800, 600));

    let mut wd = WmtWsiDisplay::default();
    // SAFETY: Calling captured `hook_display`.
    assert_eq!(unsafe { hooks.display.unwrap()(0, &raw mut wd) }, 1);
    assert_eq!(
        (wd.monitor, wd.right, wd.name[0]),
        (0xAA, 1920, u16::from(b'D'))
    );
    // SAFETY: Index out of range returns 0.
    assert_eq!(unsafe { hooks.display.unwrap()(1, &raw mut wd) }, 0);

    let mut wm = WmtWsiMode::default();
    // SAFETY: Calling captured `hook_mode`.
    assert_eq!(unsafe { hooks.mode.unwrap()(0xAA, 1, &raw mut wm) }, 1);
    assert_eq!((wm.width, wm.height, wm.refresh_num), (1280, 720, 120));
    // SAFETY: Mode index out of range returns 0.
    assert_eq!(unsafe { hooks.mode.unwrap()(0xAA, 2, &raw mut wm) }, 0);

    // Off-call hook_action (cur ctx == 0) is ignored; on-call records actions and actions_take drains.
    let act = MnD3dAction {
        kind: 2,
        arg: 1,
        hwnd: 0x555,
        monitor: 0xAA,
        width: 1280,
        height: 720,
        refresh_num: 120,
        refresh_den: 1,
        bits_per_pixel: 32,
        interlaced: 0,
    };
    // SAFETY: `act` is valid.
    unsafe { hooks.action.unwrap()(&raw const act) };
    let mut out_act = [MnD3dAction::default(); 2];
    // SAFETY: `out_act` is writable.
    assert_eq!(
        unsafe {
            mn_d3d_actions_take(
                5,
                out_act.as_mut_ptr().cast(),
                (2 * size_of::<MnD3dAction>()) as u32,
            )
        },
        0
    );

    crate::dispatch::with_test_ctx(5, || {
        // SAFETY: `act` is valid.
        unsafe {
            hooks.action.unwrap()(&raw const act);
            hooks.action.unwrap()(&raw const act);
        }
    });
    // Cap for 1 action takes 1 and clears the rest.
    // SAFETY: `out_act` has room for 2 actions; `cap` limits copy to 1.
    let taken = unsafe {
        mn_d3d_actions_take(
            5,
            out_act.as_mut_ptr().cast(),
            size_of::<MnD3dAction>() as u32,
        )
    };
    assert_eq!(taken, size_of::<MnD3dAction>() as u32);
    assert_eq!(out_act[0].kind, 2);
    assert_eq!(out_act[0].width, 1280);
    // Second take is empty.
    // SAFETY: `out_act` is writable.
    assert_eq!(
        unsafe {
            mn_d3d_actions_take(
                5,
                out_act.as_mut_ptr().cast(),
                size_of::<MnD3dAction>() as u32,
            )
        },
        0
    );

    mn_d3d_windows_end(5);
}
