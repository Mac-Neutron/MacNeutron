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
#include <cstdint>

extern "C" {
struct mn_wsi_rect {
  int32_t left;
  int32_t top;
  int32_t right;
  int32_t bottom;
};

struct mn_wsi_mode {
  uint32_t width;
  uint32_t height;
  uint32_t refresh_num;
  uint32_t refresh_den;
  uint32_t bits_per_pixel;
  uint8_t interlaced;
};

void *mn_wsi_get_default_monitor(void);
void *mn_wsi_enum_monitors(uint32_t index);
uint8_t mn_wsi_get_display_name(void *monitor, uint16_t *name);
uint8_t mn_wsi_get_desktop_coordinates(void *monitor, mn_wsi_rect *rect);
uint8_t mn_wsi_get_display_mode(void *monitor, uint32_t mode_number, mn_wsi_mode *mode);
uint8_t mn_wsi_get_current_display_mode(void *monitor, mn_wsi_mode *mode);
uint8_t mn_wsi_get_desktop_display_mode(void *monitor, mn_wsi_mode *mode);
}

static_assert(sizeof(RECT) == sizeof(mn_wsi_rect) && alignof(RECT) == alignof(mn_wsi_rect),
              "RECT ABI must match mn_wsi_rect");
static_assert(sizeof(mn_wsi_mode) == 24, "mn_wsi_mode ABI size must match Rust WsiModeC");
static_assert(sizeof(WCHAR) == sizeof(uint16_t), "WCHAR must be 16-bit UTF-16");

namespace dxmt::wsi {

/**
 * \brief Rational number. Eg. 2/3
 */
struct WsiRational {
  uint32_t numerator;
  uint32_t denominator;
};

/**
 * \brief Display mode
 */
struct WsiMode {
  uint32_t width;
  uint32_t height;
  WsiRational refreshRate;
  uint32_t bitsPerPixel;
  bool interlaced;
};

/**
 * \brief Default monitor
 *
 * \returns The monitor of given index
 */
inline HMONITOR getDefaultMonitor() {
  return reinterpret_cast<HMONITOR>(mn_wsi_get_default_monitor());
}

/**
 * \brief Enumerators monitors on the system
 *
 * \returns The monitor of given index
 */
inline HMONITOR enumMonitors(uint32_t index) {
  return reinterpret_cast<HMONITOR>(mn_wsi_enum_monitors(index));
}

/**
 * \brief Get the GDI name of a HMONITOR
 *
 * Get the GDI Device Name of a HMONITOR to
 * return to the end user.
 *
 * This typically looks like \.\\DISPLAY1
 * and has a maximum length of 32 chars.
 *
 * \param [in] hMonitor The monitor
 * \param [out] Name The GDI display name
 * \returns \c true on success, \c false if an error occured
 */
inline bool getDisplayName(HMONITOR hMonitor, WCHAR (&Name)[32]) {
  return mn_wsi_get_display_name(hMonitor, reinterpret_cast<uint16_t *>(Name)) != 0;
}

/**
 * \brief Get the encompassing coords of a monitor
 */
inline bool getDesktopCoordinates(HMONITOR hMonitor, RECT *pRect) {
  return mn_wsi_get_desktop_coordinates(hMonitor, reinterpret_cast<mn_wsi_rect *>(pRect)) != 0;
}

/**
 * \brief Get the nth display mode
 *
 * \param [in] hMonitor The monitor
 * \param [in] modeNumber The nth mode
 * \param [out] pMode The resultant mode
 * \returns \c true on success, \c false if the mode could not be found
 */
inline bool getDisplayMode(HMONITOR hMonitor, uint32_t modeNumber, WsiMode *pMode) {
  mn_wsi_mode m = {};
  if (!mn_wsi_get_display_mode(hMonitor, modeNumber, &m))
    return false;
  if (pMode) {
    pMode->width = m.width;
    pMode->height = m.height;
    pMode->refreshRate = {m.refresh_num, m.refresh_den};
    pMode->bitsPerPixel = m.bits_per_pixel;
    pMode->interlaced = m.interlaced != 0;
  }
  return true;
}

/**
 * \brief Get the current display mode
 *
 * This is the display mode right now.
 *
 * \param [in] hMonitor The monitor
 * \param [out] pMode The resultant mode
 * \returns \c true on success, \c false on failure
 */
inline bool getCurrentDisplayMode(HMONITOR hMonitor, WsiMode *pMode) {
  mn_wsi_mode m = {};
  if (!mn_wsi_get_current_display_mode(hMonitor, &m))
    return false;
  if (pMode) {
    pMode->width = m.width;
    pMode->height = m.height;
    pMode->refreshRate = {m.refresh_num, m.refresh_den};
    pMode->bitsPerPixel = m.bits_per_pixel;
    pMode->interlaced = m.interlaced != 0;
  }
  return true;
}

/**
 * \brief Get the current display mode
 *
 * This is the display mode of the user's
 * default desktop.
 *
 * \param [in] hMonitor The monitor
 * \param [out] pMode The resultant mode
 * \returns \c true on success, \c false on failure
 */
inline bool getDesktopDisplayMode(HMONITOR hMonitor, WsiMode *pMode) {
  mn_wsi_mode m = {};
  if (!mn_wsi_get_desktop_display_mode(hMonitor, &m))
    return false;
  if (pMode) {
    pMode->width = m.width;
    pMode->height = m.height;
    pMode->refreshRate = {m.refresh_num, m.refresh_den};
    pMode->bitsPerPixel = m.bits_per_pixel;
    pMode->interlaced = m.interlaced != 0;
  }
  return true;
}

/**
 * \brief Get the size of a monitor
 *
 * Helper function to grab the size of a monitor
 * using getDesktopCoordinates to mirror the window code.
 */
inline void getMonitorClientSize(HMONITOR hMonitor, UINT *pWidth,
                                 UINT *pHeight) {
  RECT rect = {};
  getDesktopCoordinates(hMonitor, &rect);

  if (pWidth)
    *pWidth = rect.right - rect.left;

  if (pHeight)
    *pHeight = rect.bottom - rect.top;
}

} // namespace dxmt::wsi
