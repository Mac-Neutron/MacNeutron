#!/bin/sh
# Builds the guest's sound in the builder (vm/builder.sh), x86-64 against the FEX RootFS's libasound in the
# builder's sysroot, as vm/wine/build.sh builds Wine: ALSA's mn plugin (mn-guest's alsa feature) into the VM share's
# bin/lib64/, and for i686 (old WoW64's 32-bit Unix side) into bin/lib/, where /etc/asound.conf loads it by the
# process's width ($LIB) as the default device; the x86-64 one in bin/ too (an image whose asound.conf predates the
# widths); and the tests' alsa-play, alsa-cap, waveout and wavein (both widths, tests/audio.sh).
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
B="$ROOT/vm/builder.sh"
W=${BUILD_DIR:-$ROOT/build}/vm-work
OUT=$W/share/bin
LIBS=$W/guest-libs
CARGO_TARGET=$W/cargo-target-guest
CARGO=$(command -v cargo || true)
if [ -z "$CARGO" ] && r=$(command -v rustup 2>/dev/null); then
  CARGO="$(dirname "$(readlink -f "$r")")/cargo"
fi
[ -n "$CARGO" ] || { echo "cargo not found" >&2; exit 1; }
mkdir -p "$OUT/lib64" "$OUT/lib" "$LIBS"
build_rust() {  # <target> <output-name>
  RUSTFLAGS="-C relocation-model=pic --remap-path-prefix=$ROOT=. --remap-path-prefix=$HOME=~" \
    "$CARGO" build --offline --locked --release --manifest-path "$ROOT/Cargo.toml" \
    --target "$1" --target-dir "$CARGO_TARGET" -p mn-guest --no-default-features --features alsa
  cp "$CARGO_TARGET/$1/release/libmn_guest.a" "$LIBS/$2"
}
build_rust x86_64-unknown-linux-gnu libmn_guest_alsa_x86_64.a
build_rust i686-unknown-linux-gnu libmn_guest_alsa_i686.a
"$B" sync "$ROOT/vm/guest" mn-guest
"$B" sync "$LIBS" mn-guest-libs
CC="clang --target=x86_64-redhat-linux --sysroot=/var/cache/mn-sysroot-x86_64 -fuse-ld=lld -O2 -Wall -Wextra"
CC32="sh ~/mn-sysroot/cc-i686.sh -O2 -Wall -Wextra"
"$B" sync "$ROOT/vm/sysroot" mn-sysroot > /dev/null
# build <output under bin/> <compiler> <arguments>: in the builder, then out to the share
build() {
  out=$1 cc=$2; shift 2
  "$B" ssh "cd ~/mn-guest && $cc -o /tmp/mn-audio-out $* && cat /tmp/mn-audio-out" > "$OUT/$out.tmp"
  mv "$OUT/$out.tmp" "$OUT/$out"
}
# PIC: ALSA's plugin macros, dynamic build
build lib64/libasound_module_pcm_mn.so "$CC" -shared -fPIC ../mn-guest-libs/libmn_guest_alsa_x86_64.a \
  -Wl,-u,_snd_pcm_mn_open -Wl,-u,__snd_pcm_mn_open_dlsym_pcm_001 -lasound -lpthread -ldl -lm
build lib/libasound_module_pcm_mn.so "$CC32" -shared -fPIC ../mn-guest-libs/libmn_guest_alsa_i686.a \
  -Wl,-u,_snd_pcm_mn_open -Wl,-u,__snd_pcm_mn_open_dlsym_pcm_001 -lasound -lpthread -ldl -lm
cp "$OUT/lib64/libasound_module_pcm_mn.so" "$OUT/libasound_module_pcm_mn.so"
build alsa-play "$CC" alsa-play.c -lasound
build alsa-play32 "$CC32" alsa-play.c -lasound
build alsa-cap "$CC" alsa-cap.c -lasound
build alsa-cap32 "$CC32" alsa-cap.c -lasound
chmod +x "$OUT/alsa-play" "$OUT/alsa-play32" "$OUT/alsa-cap" "$OUT/alsa-cap32"
for t in "x86_64 waveout waveout" "i686 waveout32 waveout" "x86_64 wavein wavein" "i686 wavein32 wavein"; do
  set -- $t
  "${BUILD_DIR:-$ROOT/build}/dxmt-src/llvm-mingw-own/bin/$1-w64-mingw32-clang" -O2 -Wall -o "$OUT/$2.exe" \
    "$ROOT/vm/guest/win/$3.c" -lwinmm
done
file "$OUT/lib64/libasound_module_pcm_mn.so" "$OUT/lib/libasound_module_pcm_mn.so" "$OUT/alsa-play" "$OUT/alsa-play32" \
  "$OUT/alsa-cap" "$OUT/alsa-cap32" "$OUT/waveout.exe" "$OUT/waveout32.exe" "$OUT/wavein.exe" "$OUT/wavein32.exe"
