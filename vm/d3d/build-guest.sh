#!/bin/sh
# Direct3D forwarding's guest DLLs (M2 Task 11): mnd3d.dll (the proxies: guest/proxies.cpp and proxy.cpp; it reaches
# the guest winemetal.so's slot MN_WM_D3D through winemetal.dll's WMTForward, DXMT 0079) and its stand-ins d3d12.dll,
# dxgi.dll, d3d11.dll and d3d10core.dll (M4), whose exports jump to its: plain x86-64 PE DLLs, built on the Mac with MacNeutron's llvm-mingw
# against the headers DXMT's PE build takes (llvm-mingw's, as the native set copies them), into
# build/vm-work/d3d-guest/x86_64-windows, and the same for i686 into i386-windows (32-bit processes, M4b of the
# 32-bit games' spec: the generated proxies as they are; guest/unix.c converts their data). Needs vm/dxmt/build.sh
# (winemetal.dll's import libraries).
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
D3D=$ROOT/vm/d3d
W=${BUILD_DIR:-$ROOT/build}/vm-work
G=$W/d3d-gen
O=$W/d3d-guest
I=${BUILD_DIR:-$ROOT/build}/dxmt-native/install/include-native
DXMT_ROOT=${BUILD_DIR:-$ROOT/build}/wine-arm64-src/dxmt
DXMT=$DXMT_ROOT/src
. "$ROOT/dxmt/pins"
TOOLCHAIN_BIN=${MN_LLVM_MINGW:+${MN_LLVM_MINGW%/}/bin}
PATH="${TOOLCHAIN_BIN:-$(sh "$ROOT/dxmt/toolchain.sh")}:$(sh "$ROOT/dxmt/mtld3d-tools.sh"):$PATH"
for l in "$W/dxmt-guest-build/src/winemetal/winemetal.dll.a" "$W/dxmt-guest-build32/src/winemetal/winemetal.dll.a"; do
  [ -f "$l" ] || { echo "d3d-guest: no winemetal.dll import library $l: run vm/dxmt/build.sh" >&2; exit 1; }
done
python3 -I "$D3D/gen.py" --headers "$I" --rules "$D3D/rules.txt" --out "$G" calls
rm -rf "$O"; mkdir -p "$O/x86_64-windows" "$O/i386-windows"
# A 32-bit process's (M4b): gen.py's i386 layouts against llvm-mingw's i686 headers, and its converters' roundtrip.
i686-w64-mingw32-clang++ -std=c++17 -fsyntax-only "$G/layout32.cpp"
cc -O1 -Wall -I"$D3D/guest" -I"$G" -o "$O/convert32-test" "$D3D/tests/convert32-test.c" "$G/convert32.c"
"$O/convert32-test" > /dev/null || { "$O/convert32-test"; exit 1; }
CXF="-std=c++17 -O2 -Wall -Werror -Wno-extern-c-compat -DWIDL_EXPLICIT_AGGREGATE_RETURNS -I$I/d3d12 -I$DXMT/d3d12 -I$DXMT/util -I$G -I$D3D
  -I$D3D/guest -I$D3D/guest/wsi"
# <arch dir> <compiler prefix> <rust target> <rust cpu> <winemetal.dll's import library> <DllMain's symbol>
for a in "x86_64-windows x86_64-w64-mingw32 x86_64-pc-windows-msvc x86-64-v2 $W/dxmt-guest-build DllMain" \
         "i386-windows i686-w64-mingw32 i686-pc-windows-msvc pentium4 $W/dxmt-guest-build32 DllMain@12"; do
  set -- $a
  dir=$1 cc=$2 rust_target=$3 rust_cpu=$4 WMLIB=$5/src/winemetal/winemetal.dll.a entry=$6 obj=$O/obj-$1
  mkdir -p "$obj"
  # shellcheck disable=SC2086  # the flags, one word each
  for f in "$G/proxies.cpp" "$D3D/guest/proxy.cpp"; do
    "$cc-clang++" $CXF -c -o "$obj/$(basename "$f").o" "$f"
  done
  "$cc-clang" -O2 -Wall -Werror -I"$G" -c -o "$obj/ifaces.o" "$G/ifaces.c"
  cargo "+$MTLD3D_RUST" rustc --offline --locked --release --manifest-path "$ROOT/Cargo.toml" \
    --target "$rust_target" --target-dir "$W/cargo-target-d3d-guest-win" -p mn-d3d-guest \
    --features proxy --crate-type staticlib \
    --config "target.'cfg(all())'.rustflags=[\"--remap-path-prefix=$HOME=~\"]" \
    -- -C lto=fat -C target-feature=-crt-static -C "target-cpu=$rust_cpu"
  GUESTLIB="$W/cargo-target-d3d-guest-win/$rust_target/release/mn_d3d_guest.lib"
  WINE_NTDLL=
  [ "$dir" != i386-windows ] || [ ! -f "$W/guest-wine-sdk/lib/wine/i386-windows/libntdll.a" ] || \
    WINE_NTDLL="$W/guest-wine-sdk/lib/wine/i386-windows/libntdll.a"
  # Stripped: the static CRT's and libc++'s debug info names this Mac's llvm-mingw build folder (release.sh refuses it)
  "$cc-clang++" -shared -static -s -o "$O/$dir/mnd3d.dll" "$obj"/*.o "$D3D/guest/mnd3d.def" "$GUESTLIB" "$WMLIB" \
    ${WINE_NTDLL:+"$WINE_NTDLL"} -lgdi32 -luser32 -lntdll -lsynchronization \
    -Wl,--no-insert-timestamp -Wl,--out-implib,"$obj/mnd3d.dll.a"
  echo 'int __stdcall DllMain(void *h, unsigned r, void *p) { (void)h, (void)r, (void)p; return 1; }' > "$O/forward.c"
  # Each export is code, a jump through the import of mnd3d's, not a forwarder: NVIDIA Streamline's sl.interposer.dll
  # reads dxgi.dll's export table itself and called a forwarder's string (3DMark's slinfo.exe died on it).
  for n in d3d12 dxgi d3d11 d3d10core; do
    "$cc-clang" -shared -nostdlib -s -Wl,--entry,"$entry" -o "$O/$dir/$n.dll" "$O/forward.c" "$D3D/guest/$n.def" \
      "$obj/mnd3d.dll.a" -Wl,--no-insert-timestamp
  done
done
# Zero-EROFS guest nvapi64.dll: plain x86-64 PE DLL (no winebuild --builtin) built from DXMT's nvapi crate in an
# isolated cargo target dir so Wine's nvapi64=n,b loads it from system32 instead of wine.erofs.
if [ -f "$DXMT/nvapi/Cargo.toml" ] && [ -f "$DXMT/nvapi/nvapi64.def" ]; then
  sh "$DXMT_ROOT/tools/cargo-staticlib.sh" "$MTLD3D_RUST" x86_64-pc-windows-msvc nvapi \
    "$O/nvapi-target" "$O/nvapi-x86_64-pc-windows-msvc.lib"
  : > "$O/nvapi-empty.c"
  x86_64-w64-mingw32-clang -shared -static -s -Wl,--file-alignment=4096 -Wl,--no-insert-timestamp \
    -o "$O/x86_64-windows/nvapi64.dll" "$O/nvapi-empty.c" "$DXMT/nvapi/nvapi64.def" \
    "$O/nvapi-x86_64-pc-windows-msvc.lib" "$W/dxmt-guest-build/src/winemetal/winemetal.dll.a" \
    -ldxgi -luser32 -lntdll -lsynchronization
  if [ -n "${MACNEUTRON_SIGN_IDENTITY:-}" ] && [ -x "$W/authenticode-sign" ]; then
    "$W/authenticode-sign" "$MACNEUTRON_SIGN_IDENTITY" "$O/x86_64-windows/nvapi64.dll"
  fi
fi
if [ -d "$W/share/bin" ]; then
  rm -rf "$W/share/bin/mn-d3d.new"
  mkdir -p "$W/share/bin/mn-d3d.new"
  cp -R "$O/x86_64-windows" "$O/i386-windows" "$W/share/bin/mn-d3d.new/"
  cp "$D3D/guest/prefix.sh" "$W/share/bin/mn-d3d.new/prefix.sh"
  rm -rf "$W/share/bin/mn-d3d"
  mv "$W/share/bin/mn-d3d.new" "$W/share/bin/mn-d3d"
fi
echo "d3d-guest: $O/x86_64-windows, $O/i386-windows"
