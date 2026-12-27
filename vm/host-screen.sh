#!/bin/sh
# Prints the guest's X screen size (MN_SCREEN) for the dev play scripts: the caller's MN_SCREEN if it is a valid
# "WxH" (each side 1..=16384, as MicroVM::is_screen_size), else the Mac's main display pixel size via CoreGraphics
# (the same calls as MicroVM::main_display, crates/macneutron-core/src/micro_vm.rs). Empty output (exit 0) if neither
# works, so the caller falls back to its own default (smite2-render.sh's 1920x1080). The launcher path sets MN_SCREEN
# itself (launcher.rs); this brings the dev scripts (play-smite2.sh, play-jungle.sh) to parity without rebuilding
# macneutron-vm. python3 -I is already required by bench-smite2.sh / present-gate.sh / vm/d3d/gen.py.
set -eu
valid_size() {
  case "${1:-}" in
    *[!0-9x]*|""|*x*x*) return 1 ;;
    *x*)
      w=${1%x*} h=${1#*x}
      [ -n "$w" ] && [ -n "$h" ] && [ "$w" -ge 1 ] && [ "$w" -le 16384 ] && [ "$h" -ge 1 ] && [ "$h" -le 16384 ] ;;
    *) return 1 ;;
  esac
}
if valid_size "${MN_SCREEN:-}"; then
  printf '%s\n' "$MN_SCREEN"
  exit 0
fi
detected=$(python3 -I -c '
import ctypes
cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
cg.CGMainDisplayID.restype = ctypes.c_uint32
cg.CGDisplayCopyDisplayMode.argtypes = [ctypes.c_uint32]
cg.CGDisplayCopyDisplayMode.restype = ctypes.c_void_p
cg.CGDisplayModeGetPixelWidth.argtypes = [ctypes.c_void_p]
cg.CGDisplayModeGetPixelWidth.restype = ctypes.c_size_t
cg.CGDisplayModeGetPixelHeight.argtypes = [ctypes.c_void_p]
cg.CGDisplayModeGetPixelHeight.restype = ctypes.c_size_t
cg.CGDisplayModeRelease.argtypes = [ctypes.c_void_p]
m = cg.CGDisplayCopyDisplayMode(cg.CGMainDisplayID())
if m:
    w, h = cg.CGDisplayModeGetPixelWidth(m), cg.CGDisplayModeGetPixelHeight(m)
    cg.CGDisplayModeRelease(m)
    if 1 <= w <= 16384 and 1 <= h <= 16384:
        print(f"{w}x{h}")
' 2>/dev/null || true)
if [ -n "$detected" ]; then printf '%s\n' "$detected"; fi
exit 0