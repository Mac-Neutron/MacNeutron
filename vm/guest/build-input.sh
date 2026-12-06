#!/bin/sh
# Builds the guest's input agent (mn-guest's input feature, aarch64 Linux) in the builder (vm/builder.sh), into the
# VM share's bin/mn-input, where the guest scripts start it beside Xvfb; and the tests' X client (mn-input-check) and
# Windows program (rawinput.exe).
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
mkdir -p "$OUT" "$LIBS"
RUSTFLAGS="-C relocation-model=pic --remap-path-prefix=$ROOT=. --remap-path-prefix=$HOME=~" \
  "$CARGO" build --offline --locked --release --manifest-path "$ROOT/Cargo.toml" \
  --target aarch64-unknown-linux-gnu --target-dir "$CARGO_TARGET" \
  -p mn-guest --no-default-features --features input
cp "$CARGO_TARGET/aarch64-unknown-linux-gnu/release/libmn_guest.a" "$LIBS/libmn_guest_input_aarch64.a"
"$B" sync "$ROOT/vm/guest" mn-guest
"$B" sync "$LIBS" mn-guest-libs
"$B" ssh 'cd ~/mn-guest && cc -O2 -Wall -Wextra -Wl,-u,main -o /tmp/mn-input ../mn-guest-libs/libmn_guest_input_aarch64.a -lxcb -lxcb-xtest -lxcb-xfixes -lpthread -ldl -lm && cat /tmp/mn-input' \
  > "$OUT/mn-input.tmp"
mv "$OUT/mn-input.tmp" "$OUT/mn-input"; chmod +x "$OUT/mn-input"
"$B" ssh 'cd ~/mn-guest && cc -O2 -Wall -o /tmp/mn-input-check mn-input-check.c -lxcb && cat /tmp/mn-input-check' \
  > "$OUT/mn-input-check.tmp"
mv "$OUT/mn-input-check.tmp" "$OUT/mn-input-check"; chmod +x "$OUT/mn-input-check"
# tests/input-wine.sh's Windows program, with MacNeutron's llvm-mingw.
"${BUILD_DIR:-$ROOT/build}/dxmt-src/llvm-mingw-own/bin/x86_64-w64-mingw32-clang" -O2 -o "$OUT/rawinput.exe" \
  "$ROOT/vm/guest/win/rawinput.c" -luser32
file "$OUT/mn-input" "$OUT/mn-input-check" "$OUT/rawinput.exe"
