#!/bin/sh
# The VM host's Rust audio player & TCC-isolated capture (vm/host/src/audio/) against a stand-in guest.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${BUILD_DIR:-$ROOT/build}/vm-work/obj
mkdir -p "$OUT"
if ! xcrun --find clang >/dev/null 2>&1; then
  if [ -d /Applications/Xcode.app/Contents/Developer ]; then
    export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
  elif [ -d /Library/Developer/CommandLineTools ]; then
    export DEVELOPER_DIR=/Library/Developer/CommandLineTools
  fi
fi
if ! command -v cargo >/dev/null 2>&1; then
  if command -v rustup >/dev/null 2>&1; then
    RUSTUP_PROXIES=$(dirname "$(readlink -f "$(command -v rustup)")")
    [ -x "$RUSTUP_PROXIES/cargo" ] && PATH="$RUSTUP_PROXIES:$PATH"
  fi
  if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin/cargo" ]; then
    PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
  fi
fi

cd "$ROOT"
# Deterministic fade, mute-in-background, none/slow playback, and TCC/sine/hang capture tests.
cargo test --offline -p macneutron-vm audio:: -- --test-threads=1 --skip live_coreaudio_output_roundtrip --nocapture

# The Mac's output, unless CoreAudio doesn't answer (a stuck audio driver stalls every client): then only a note.
cargo test --offline -p macneutron-vm audio::tests::live_coreaudio_output_roundtrip -- --exact --test-threads=1 --nocapture > "$OUT/audio-test.txt" 2>&1 & pid=$!
for _ in $(seq 150); do kill -0 $pid 2>/dev/null || break; sleep 0.1; done
if kill -0 $pid 2>/dev/null; then
  kill $pid
  echo "audio-host: CoreAudio did not answer in 15 s: the Mac's output not checked"
elif /usr/bin/grep -q 'no output' "$OUT/audio-test.txt"; then
  echo "audio-host: CoreAudio did not answer in time: the Mac's output not checked"
else
  wait $pid
  cat "$OUT/audio-test.txt"
fi
