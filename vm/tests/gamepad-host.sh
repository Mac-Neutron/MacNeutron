#!/bin/sh
# Runs the MacNeutron host Rust gamepad unit & mock-pipe test suite.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)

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
cargo test --offline -p macneutron-vm gamepad::
