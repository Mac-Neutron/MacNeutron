#!/bin/sh
# Builds the Metal transport's guest programs for x86-64 Linux, on the Mac through the builder (vm/sysroot's
# compiler), into the VM share's bin/: 4a's probe and transport test, and 4b's guest winemetal.so (linked against the
# builder's x86-64 Wine build, $WINEBUILD), the stub ntdll.so the test programs load in its place, and metal-wm-test;
# and for old WoW64's 32-bit Unix side (i686, on the builder's i386 Wine build, $WINEBUILD32) bin/wm/i386's winemetal.so
# and stub ntdll.so, metal-wm-test32 and metal-probe32.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
B="$ROOT/vm/builder.sh"
OUT=${BUILD_DIR:-$ROOT/build}/vm-work/share/bin
WINEBUILD=${WINEBUILD:-'$HOME/wine-build64'}  # the builder's, expanded there (BUILDER_HOME)
WINEBUILD32=${WINEBUILD32:-'$HOME/wine-build32'}
DXMT=${BUILD_DIR:-$ROOT/build}/wine-arm64-src/dxmt/src
CARGO=$(command -v cargo || true)
if [ -z "$CARGO" ] && r=$(command -v rustup 2>/dev/null); then
  CARGO="$(dirname "$(readlink -f "$r")")/cargo"
fi
[ -n "$CARGO" ] || { echo "cargo not found" >&2; exit 1; }
W=${BUILD_DIR:-$ROOT/build}/vm-work
LIBS=$W/metal-guest-libs
CARGO_TARGET=$W/cargo-target-metal-guest
mkdir -p "$LIBS"
build_rust() {  # <target> <features> <output-name>
  RUSTFLAGS="-C relocation-model=pic --remap-path-prefix=$ROOT=. --remap-path-prefix=$HOME=~" \
    "$CARGO" build --offline --locked --release --manifest-path "$ROOT/Cargo.toml" \
    --target "$1" --target-dir "$CARGO_TARGET" -p mn-metal-guest --no-default-features --features "$2"
  cp "$CARGO_TARGET/$1/release/libmn_metal_guest.a" "$LIBS/$3"
}
build_rust x86_64-unknown-linux-gnu ring,transport libmn_metal_guest_transport_x86_64.a
build_rust x86_64-unknown-linux-gnu ring,transport,wm-core,winemetal,wow64,d3d-unix libmn_metal_guest_wm_x86_64.a
build_rust x86_64-unknown-linux-gnu stub-ntdll libmn_metal_guest_stub_x86_64.a
build_rust x86_64-unknown-linux-gnu sm50-args32 libmn_metal_guest_sm50_x86_64.a
build_rust i686-unknown-linux-gnu ring,transport,wm-core,winemetal,wow64 libmn_metal_guest_wm_i686.a
build_rust i686-unknown-linux-gnu stub-ntdll libmn_metal_guest_stub_i686.a
build_rust i686-unknown-linux-gnu sm50-args32 libmn_metal_guest_sm50_i686.a
# DXMT's winemetal headers (the tree MacNeutron builds), for the call table's structs.
HDR=${BUILD_DIR:-$ROOT/build}/vm-work/metal-dxmt-headers
mkdir -p "$HDR"
cp "$DXMT/winemetal/winemetal.h" "$DXMT/winemetal/winemetal_thunks.h" "$DXMT/winemetal/airconv_thunks.h" \
  "$DXMT/airconv/airconv_public.h" "$HDR/"
"$B" sync "$ROOT/vm/metal" mn-metal
"$B" sync "$HDR" mn-metal-dxmt
"$B" sync "$LIBS" mn-metal-libs
# Direct3D forwarding's unix side (M2), slot MN_WM_D3D of winemetal.so, and its generated tables (vm/d3d/gen.py).
G=${BUILD_DIR:-$ROOT/build}/vm-work/d3d-gen
python3 -I "$ROOT/vm/d3d/gen.py" --headers "${BUILD_DIR:-$ROOT/build}/dxmt-native/install/include-native" \
  --rules "$ROOT/vm/d3d/rules.txt" --out "$G" calls
"$B" sync "$ROOT/vm/d3d" mn-d3d
"$B" sync "$G" mn-d3d-gen
mkdir -p "$OUT/wm"
CC="sh ~/mn-sysroot/cc-x86_64.sh -O2 -g -Wall -Wextra -DDXMT_GUEST_VM -I . -I ../mn-metal-dxmt -I wm -I ../mn-d3d-gen -I ../mn-d3d/guest"
build() {  # <output under bin/> <compiler arguments...>
  out=$1; shift
  "$B" ssh "cd ~/mn-metal && $CC -o /tmp/metal-out $* && cat /tmp/metal-out" > "$OUT/$out.tmp"
  mv "$OUT/$out.tmp" "$OUT/$out"; chmod +x "$OUT/$out"
}
build metal-probe -std=gnu11 tests/probe.c -lpthread
build metal-transport-test -std=gnu11 tests/transport-test.c ../mn-metal-libs/libmn_metal_guest_transport_x86_64.a -lpthread -ldl -lm
build wm/winemetal.so -std=gnu2x -DMN_WM_GUEST -fPIC -shared wm/calls.c ../mn-d3d-gen/calls.c ../mn-d3d-gen/ifaces.c ../mn-d3d-gen/convert32.c \
  ../mn-metal-libs/libmn_metal_guest_wm_x86_64.a $WINEBUILD/dlls/ntdll/ntdll.so \
  -Wl,-u,MN_WM_INIT_ENTRY -Wl,-u,MN_D3D_TRACE_END_ENTRY -Wl,-u,__wine_unix_call_funcs -Wl,-u,__wine_unix_call_wow64_funcs -Wl,-u,mn_wm_stats \
  -lpthread -ldl -lm
build wm/ntdll.so -std=gnu2x -fPIC -shared -Wl,-soname,ntdll.so ../mn-metal-libs/libmn_metal_guest_stub_x86_64.a \
  -Wl,-u,NtSetEvent -Wl,-u,NtClose -Wl,-u,mn_stub_signalled -Wl,-u,NtAllocateVirtualMemory -lpthread -ldl -lm
build metal-wm-test -std=gnu2x wm/tests/guest-test.c wm/tests/sequence.c wm/tests/galloc-cases.c -ldl -lpthread
build metal-sm50-args32-test -std=gnu2x wm/tests/sm50-args32-test.c ../mn-metal-libs/libmn_metal_guest_sm50_x86_64.a -lpthread -ldl -lm
# i686: -malign-double lays DXMT's structs out as its i386 PE side does and the wire's as the x86-64 build's
# (layout32-check.sh, which fails the build otherwise); none of these files hands libc a struct the flag changes (no
# stat, no flock). Its table is the WoW64 one; Direct3D forwarding's Unix side stays out, as 32-bit
# forwarding is new WoW64's (vm/d3d/guest/prefix.sh).
I686=-malign-double
sh "$ROOT/vm/metal/layout32-check.sh" $I686 >&2
CC="sh ~/mn-sysroot/cc-i686.sh $I686 -O2 -g -Wall -Wextra -DDXMT_GUEST_VM -I . -I ../mn-metal-dxmt -I wm"
mkdir -p "$OUT/wm/i386"
build wm/i386/winemetal.so -std=gnu2x -DMN_WM_GUEST -fPIC -shared wm/calls.c ../mn-metal-libs/libmn_metal_guest_wm_i686.a \
  $WINEBUILD32/dlls/ntdll/ntdll.so -Wl,-u,MN_WM_INIT_ENTRY -Wl,-u,__wine_unix_call_funcs -Wl,-u,mn_wm_stats -lpthread -ldl -lm
build wm/i386/ntdll.so -std=gnu2x -fPIC -shared -Wl,-soname,ntdll.so ../mn-metal-libs/libmn_metal_guest_stub_i686.a \
  -Wl,-u,NtSetEvent -Wl,-u,NtClose -Wl,-u,mn_stub_signalled -Wl,-u,NtAllocateVirtualMemory -lpthread -ldl -lm
build metal-wm-test32 -std=gnu2x wm/tests/guest-test.c wm/tests/sequence.c wm/tests/galloc-cases.c -ldl -lpthread
build metal-sm50-args32-test32 -std=gnu2x wm/tests/sm50-args32-test.c ../mn-metal-libs/libmn_metal_guest_sm50_i686.a -lpthread -ldl -lm
build metal-probe32 -std=gnu11 tests/probe.c -lpthread  # old-wow64.sh's row 5
file "$OUT"/metal-* "$OUT"/wm/* "$OUT"/wm/i386/*
