#!/bin/sh
# stage.sh: what wine.erofs takes of our DXMT (image/build.sh's wine_image installs it over Wine's own D3D): DXMT's
# eight DLLs (build.sh: its five, its signed nvapi64 and nvngx for DLSS, and Direct3D 9's d3d9), its six
# i386 ones (32-bit games), and the guest winemetal.so (metal/build-guest.sh) with its i686 build for old WoW64's
# 32-bit Unix side (i386-unix), staged in build/vm-work/dxmt-guest-stage and synced to the builder's ~/mn-dxmt-guest.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
W=${BUILD_DIR:-$ROOT/build}/vm-work
G=$W/dxmt-guest-stage
sh "$ROOT/vm/dxmt/check-build.sh" > /dev/null
rm -rf "$G"; mkdir -p "$G/x86_64-windows" "$G/i386-windows" "$G/x86_64-unix" "$G/i386-unix"
for n in d3d10core d3d11 d3d12 dxgi winemetal nvapi64 nvngx d3d9 amd_fidelityfx_dx12 amd_fidelityfx_upscaler_dx12; do
  cp "$W/dxmt-guest/x86_64-windows/$n.dll" "$G/x86_64-windows/"
done
for n in d3d10core d3d11 d3d12 dxgi winemetal d3d9; do
  cp "$W/dxmt-guest/i386-windows/$n.dll" "$G/i386-windows/"
done
cp "$W/share/bin/wm/winemetal.so" "$G/x86_64-unix/"
cp "$W/share/bin/wm/i386/winemetal.so" "$G/i386-unix/"
[ ! -f "$W/dxmt-guest/.mn-source" ] || cp "$W/dxmt-guest/.mn-source" "$G/.mn-source"  # guest-stages.sh's stamp
sh "$ROOT/vm/builder.sh" sync "$G" mn-dxmt-guest
