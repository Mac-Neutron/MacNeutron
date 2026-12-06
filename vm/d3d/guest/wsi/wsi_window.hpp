/*
 * This file is part of DXMT, Copyright (c) 2023 Feifan He
 *
 * Derived from a part of DXVK (originally under zlib License),
 * Copyright (c) 2017 Philip Rebohle
 * Copyright (c) 2019 Joshua Ashton
 *
 * See <https://github.com/doitsujin/dxvk/blob/master/LICENSE>
 */

#pragma once

#include <windows.h>

#include "wsi_monitor.hpp"
#include "wsi_platform_win32.hpp"

extern "C" {
void mn_wsi_get_window_size(void *window, uint32_t *width, uint32_t *height);
void mn_wsi_resize_window(void *window, void *state, uint32_t width, uint32_t height);
uint8_t mn_wsi_set_window_mode(void *monitor, void *window, const mn_wsi_mode *mode);
void mn_wsi_save_window_state(void *window, void *state);
uint8_t mn_wsi_enter_fullscreen_mode(void *monitor, void *window, const void *state, uint8_t mode_switch);
uint8_t mn_wsi_leave_fullscreen_mode(void *window, const void *state, uint8_t restore_coordinates);
uint8_t mn_wsi_restore_display_mode(void *monitor);
void *mn_wsi_get_window_monitor(void *window);
uint8_t mn_wsi_is_window(void *window);
void mn_wsi_update_fullscreen_window(void *monitor, void *window, uint8_t force_topmost);
uint8_t mn_wsi_is_foreground(void *window);
uint8_t mn_wsi_is_minimized(void *window);
uint8_t mn_wsi_is_process_foreground(void);
void mn_wsi_minimize_window(void *window);
}

static_assert(sizeof(dxmt::wsi::DXMTWindowState) == 24,
              "DXMTWindowState ABI size must match Rust DxmtWindowState");

namespace dxmt::wsi {

/**
 * \brief The size of the window
 *
 * \param [in] hWindow The window
 * \param [out] pWidth The width (optional)
 * \param [out] pHeight The height (optional)
 */
inline void getWindowSize(HWND hWindow, uint32_t *pWidth, uint32_t *pHeight) {
  mn_wsi_get_window_size(hWindow, pWidth, pHeight);
}

/**
 * \brief Resize a window
 *
 * \param [in] hWindow The window
 * \param [in] pState The swapchain's window state
 * \param [in] width The new width
 * \param [in] height The new height
 */
inline void resizeWindow(HWND hWindow, DXMTWindowState *pState, uint32_t width,
                         uint32_t height) {
  mn_wsi_resize_window(hWindow, pState, width, height);
}

/**
 * \brief Sets the display mode for a window/monitor
 *
 * \param [in] hMonitor The monitor
 * \param [in] hWindow The window (may be unused on some platforms)
 * \param [in] mode The mode
 * \returns \c true on success, \c false on failure
 */
inline bool setWindowMode(HMONITOR hMonitor, HWND hWindow, const WsiMode &mode) {
  mn_wsi_mode c_mode = {
      mode.width,
      mode.height,
      mode.refreshRate.numerator,
      mode.refreshRate.denominator,
      mode.bitsPerPixel,
      mode.interlaced ? uint8_t{1} : uint8_t{0},
  };
  return mn_wsi_set_window_mode(hMonitor, hWindow, &c_mode) != 0;
}

/**
 * \brief Saves a window's rect and styles, to be restored when it leaves fullscreen
 *
 * MacNeutron: called before the display mode changes, as the window may be
 * moved or resized in response to the mode change (WM_DISPLAYCHANGE).
 *
 * \param [in] hWindow The window
 * \param [out] pState The swapchain's window state
 */
inline void saveWindowState(HWND hWindow, DXMTWindowState *pState) {
  mn_wsi_save_window_state(hWindow, pState);
}

/**
 * \brief Enter fullscreen mode for a window & monitor
 *
 * \param [in] hMonitor The monitor
 * \param [in] hWindow The window (may be unused on some platforms)
 * \param [in] pState The swapchain's window state
 * \param [in] modeSwitch Whether mode switching is allowed
 * \returns \c true on success, \c false on failure
 */
inline bool enterFullscreenMode(HMONITOR hMonitor, HWND hWindow,
                                DXMTWindowState *pState,
                                [[maybe_unused]] bool modeSwitch) {
  return mn_wsi_enter_fullscreen_mode(hMonitor, hWindow, pState, modeSwitch ? uint8_t{1} : uint8_t{0}) != 0;
}

/**
 * \brief Exit fullscreen mode for a window
 *
 * \param [in] hWindow The window
 * \param [in] pState The swapchain's window state
 * \returns \c true on success, \c false on failure
 */
inline bool leaveFullscreenMode(HWND hWindow, DXMTWindowState *pState,
                                bool restoreCoordinates) {
  return mn_wsi_leave_fullscreen_mode(hWindow, pState, restoreCoordinates ? uint8_t{1} : uint8_t{0}) != 0;
}

/**
 * \brief Restores the display mode if necessary
 *
 * \returns \c true on success, \c false on failure
 */
inline bool restoreDisplayMode(HMONITOR hMonitor) {
  return mn_wsi_restore_display_mode(hMonitor) != 0;
}

/**
 * \brief The monitor a window is on
 *
 * \param [in] hWindow The window
 * \returns The monitor the window is on
 */
inline HMONITOR getWindowMonitor(HWND hWindow) {
  return reinterpret_cast<HMONITOR>(mn_wsi_get_window_monitor(hWindow));
}

/**
 * \brief Is a HWND a window?
 *
 * \param [in] hWindow The window
 * \returns Is it a window?
 */
inline bool isWindow(HWND hWindow) {
  return mn_wsi_is_window(hWindow) != 0;
}

/**
 * \brief Update a fullscreen window's position/size
 *
 * \param [in] hMonitor The monitor
 * \param [in] hWindow The window
 * \param [in] forceTopmost Whether to force the window to become topmost again
 * (D3D9 behaviour)
 */
inline void updateFullscreenWindow(HMONITOR hMonitor, HWND hWindow, bool forceTopmost) {
  mn_wsi_update_fullscreen_window(hMonitor, hWindow, forceTopmost ? uint8_t{1} : uint8_t{0});
}

inline bool isForeground(HWND hWindow) {
  return mn_wsi_is_foreground(hWindow) != 0;
}

inline bool isMinimized(HWND hWindow) {
  return mn_wsi_is_minimized(hWindow) != 0;
}

/**
 * \brief Is a window of this process in front?
 *
 * A game's own popups (a dialog, an overlay) count as the game; another
 * process's window, or none (another Mac app active), doesn't.
 * \returns Whether the foreground window belongs to this process
 */
inline bool isProcessForeground() {
  return mn_wsi_is_process_foreground() != 0;
}

/**
 * \brief Minimizes a window without waiting for its thread
 *
 * \param [in] hWindow The window
 */
inline void minimizeWindow(HWND hWindow) {
  mn_wsi_minimize_window(hWindow);
}

} // namespace dxmt::wsi
