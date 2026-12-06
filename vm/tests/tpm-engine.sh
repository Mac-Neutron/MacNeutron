#!/bin/sh
# The VM host's Rust TPM engine (vm/host/src/tpm.rs, libtpms) and its sealed state, without a VM.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
BUILD_DIR=${BUILD_DIR:-$ROOT/build}
W=$BUILD_DIR/vm-work
SSL=${OPENSSL:-$(brew --prefix openssl@3)}
export BUILD_DIR
export OPENSSL=$SSL

cmp -s "$ROOT/vm/libtpms/PIN" "$W/libtpms/PIN" || "$ROOT/vm/libtpms/build.sh"

if ! xcrun --find clang >/dev/null 2>&1; then
  if [ -d /Applications/Xcode.app/Contents/Developer ]; then
    export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
  elif [ -d /Library/Developer/CommandLineTools ]; then
    export DEVELOPER_DIR=/Library/Developer/CommandLineTools
  fi
fi
if ! command -v cargo >/dev/null 2>&1; then
  if [ -x /opt/homebrew/opt/rustup/bin/cargo ]; then
    PATH="/opt/homebrew/opt/rustup/bin:$PATH"
  elif command -v rustup >/dev/null 2>&1; then
    RUSTUP_PROXIES=$(dirname "$(readlink -f "$(command -v rustup)")")
    [ -x "$RUSTUP_PROXIES/cargo" ] && PATH="$RUSTUP_PROXIES:$PATH"
  elif [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
  elif [ -x "$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin/cargo" ]; then
    PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
  fi
fi

cd "$ROOT"
cargo test --offline -p macneutron-vm --lib tpm::
