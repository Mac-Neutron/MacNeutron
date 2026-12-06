#!/bin/sh
# Builds the guest image's helper tools (tso-litmus, mn-clock-sync, mn-pad) from mn-image-tools
# (aarch64-unknown-linux-gnu): cross-compiles the three staticlibs on the Mac, syncs them to the builder's
# ~/mn-image-libs (for vm/image/build.sh), and links + smoke-tests them into build/vm-work/image-tools/.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
B="$ROOT/vm/builder.sh"
W=${BUILD_DIR:-$ROOT/build}/vm-work
LIBS=$W/image-tools-libs
OUT=$W/image-tools
CARGO_TARGET=$W/cargo-target-image-tools
CARGO=$(command -v cargo || true)
if [ -z "$CARGO" ] && r=$(command -v rustup 2>/dev/null); then
  CARGO="$(dirname "$(readlink -f "$r")")/cargo"
fi
[ -n "$CARGO" ] || { echo "cargo not found" >&2; exit 1; }
mkdir -p "$LIBS" "$OUT"
build_rust() {  # <feature> <output-name>
  RUSTFLAGS="-C relocation-model=pic --remap-path-prefix=$ROOT=. --remap-path-prefix=$HOME=~" \
    "$CARGO" build --offline --locked --release --manifest-path "$ROOT/Cargo.toml" \
    --target aarch64-unknown-linux-gnu --target-dir "$CARGO_TARGET" \
    -p mn-image-tools --no-default-features --features "$1"
  cp "$CARGO_TARGET/aarch64-unknown-linux-gnu/release/libmn_image_tools.a" "$LIBS/$2"
}
build_rust clock-sync libmn_clock_sync_aarch64.a
build_rust pad libmn_pad_aarch64.a
build_rust tso-litmus libmn_tso_litmus_aarch64.a
"$B" sync "$LIBS" mn-image-libs
link_tool() {  # <binary-name> <archive-name> [selftest-arg]
  bin=$1; archive=$2; test_arg=${3:-}
  if [ -n "$test_arg" ]; then
    "$B" ssh "trap 'rm -f /tmp/mn-img-out' EXIT; gcc -O2 -Wl,-u,main -o /tmp/mn-img-out ~/mn-image-libs/$archive -lpthread -ldl -lm && /tmp/mn-img-out $test_arg >&2 && cat /tmp/mn-img-out" \
      > "$OUT/$bin.tmp"
  else
    "$B" ssh "trap 'rm -f /tmp/mn-img-out' EXIT; gcc -O2 -Wl,-u,main -o /tmp/mn-img-out ~/mn-image-libs/$archive -lpthread -ldl -lm && cat /tmp/mn-img-out" \
      > "$OUT/$bin.tmp"
  fi
  mv "$OUT/$bin.tmp" "$OUT/$bin"
  chmod +x "$OUT/$bin"
}
link_tool tso-litmus libmn_tso_litmus_aarch64.a
link_tool mn-clock-sync libmn_clock_sync_aarch64.a
link_tool mn-pad libmn_pad_aarch64.a --selftest
file "$OUT/tso-litmus" "$OUT/mn-clock-sync" "$OUT/mn-pad"
