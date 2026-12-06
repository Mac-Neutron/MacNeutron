#!/bin/sh
# Descriptor writes by destination (the frame rate, 2026-10-18; same-thread CPU-only CBV/SRV/UAV/Sampler async):
# tests/descriptors.cpp natively and through the loopback (both.sh), its guest trace's submits under 10 (only the
# shader-visible copy, ExecuteCommandLists, and Signal submit). Prints "descriptors: ok" or "descriptors: FAIL <what>".
set -eu
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
MACNEUTRON_VM_D3D_TRACE=1 MN_D3D_LOOPBACK_TRACE=$T/guest.txt sh "$ROOT/vm/d3d/both.sh" descriptors > "$T/out.txt" 2>&1 \
  || { cat "$T/out.txt"; exit 1; }
n=$(awk '$1 == "#" && $2 == "submits" {n += $3} END {print n + 0}' "$T/guest.txt" 2> /dev/null || echo none)
echo "descriptors: $n submits through the loopback"
[ "$n" != none ] && [ "$n" -ge 1 ] && [ "$n" -lt 10 ] || { echo "descriptors: FAIL $n submits, not 1 to 9"; exit 1; }
echo "descriptors: ok"
