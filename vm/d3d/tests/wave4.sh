#!/bin/sh
# Wave 4 Track 2 verification (tests/wave4.cpp): runs natively and through loopback (both.sh),
# verifies identical output and low exits/submits (async CPU->visible CopyDescriptors + proxy caching).
set -eu
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
MACNEUTRON_VM_D3D_TRACE=1 MN_D3D_LOOPBACK_TRACE=$T/guest.txt sh "$ROOT/vm/d3d/both.sh" wave4 > "$T/out.txt" 2>&1 \
  || { cat "$T/out.txt"; exit 1; }
cat "$T/out.txt"
submits=$(awk '$1 == "#" && $2 == "submits" {n += $3} END {print n + 0}' "$T/guest.txt" 2> /dev/null || echo 0)
exits=$(awk '$1 == "#" && $2 == "exits" {n += $3} END {print n + 0}' "$T/guest.txt" 2> /dev/null || echo 0)
echo "wave4: $exits exits, $submits submits through the loopback"
# Async CopyDescriptors(dst_sizes/src_sizes == NULL) + 100 PrivateData + 100 GetDesc + SwapChain cached calls keep exits & submits low.
[ "$submits" -gt 0 ] && [ "$submits" -lt 60 ] || { echo "wave4: FAIL unexpected submits=$submits"; exit 1; }
[ "$exits" -gt 0 ] && [ "$exits" -lt 180 ] || { echo "wave4: FAIL unexpected exits=$exits"; exit 1; }
call_count() {
  awk -v pat="$1" '$1 ~ /^[0-9]+$/ && $2 ~ pat {n += $3} END {print n + 0}' "$T/guest.txt" 2> /dev/null || echo 0
}
pdata=$(call_count '::(SetPrivateData|SetPrivateDataInterface|GetPrivateData)$')
cbb=$(call_count '^IDXGISwapChain3::GetCurrentBackBufferIndex$')
lpc=$(call_count '^IDXGISwapChain::GetLastPresentCount$')
qdesc=$(call_count '^ID3D12CommandQueue::GetDesc$')
fs=$(call_count '^IDXGISwapChain::GetFullscreenState$')
getbuf=$(call_count '^IDXGISwapChain::GetBuffer$')
cds=$(call_count '^ID3D12Device::CopyDescriptorsSimple$')
gva=$(call_count '^ID3D12Resource::GetGPUVirtualAddress$')
dinc=$(call_count '^ID3D12Device::GetDescriptorHandleIncrementSize$')
hdesc=$(call_count '^ID3D12DescriptorHeap::GetDesc$')
ghs=$(call_count '^ID3D12DescriptorHeap::GetGPUDescriptorHandleForHeapStart$')
unmap_fwd=$(awk '$1 ~ /^[0-9]+$/ && $2 == "ID3D12Resource::Unmap" && $4 != "answered" {n += $3} END {print n + 0}' "$T/guest.txt" 2> /dev/null || echo 0)
[ "$pdata" -eq 0 ] || { echo "wave4: FAIL unexpected PrivateData host calls=$pdata"; exit 1; }
[ "$cbb" -eq 0 ] || { echo "wave4: FAIL unexpected GetCurrentBackBufferIndex host calls=$cbb"; exit 1; }
[ "$lpc" -eq 0 ] || { echo "wave4: FAIL unexpected GetLastPresentCount host calls=$lpc"; exit 1; }
[ "$qdesc" -le 1 ] || { echo "wave4: FAIL unexpected ID3D12CommandQueue::GetDesc host calls=$qdesc"; exit 1; }
[ "$fs" -le 2 ] || { echo "wave4: FAIL unexpected IDXGISwapChain::GetFullscreenState host calls=$fs"; exit 1; }
[ "$getbuf" -le 6 ] || { echo "wave4: FAIL unexpected IDXGISwapChain::GetBuffer host calls=$getbuf"; exit 1; }
[ "$cds" -lt 10 ] || { echo "wave4: FAIL unexpected CopyDescriptorsSimple host calls=$cds"; exit 1; }
[ "$gva" -le 1 ] || { echo "wave4: FAIL unexpected ID3D12Resource::GetGPUVirtualAddress host calls=$gva"; exit 1; }
# wave4.cpp queries 2 distinct descriptor heap types (CBV_SRV_UAV and RTV, 1 initial miss each).
[ "$dinc" -le 2 ] || { echo "wave4: FAIL unexpected ID3D12Device::GetDescriptorHandleIncrementSize host calls=$dinc"; exit 1; }
[ "$hdesc" -eq 0 ] || { echo "wave4: FAIL unexpected ID3D12DescriptorHeap::GetDesc host calls=$hdesc"; exit 1; }
# wave4.cpp calls GetGPUDescriptorHandleForHeapStart on 3 distinct shader-visible heaps (vis, rvis[0], and vis_h, 1 initial miss each; CPU heaps hit 0 times).
[ "$ghs" -le 3 ] || { echo "wave4: FAIL unexpected ID3D12DescriptorHeap::GetGPUDescriptorHandleForHeapStart host calls=$ghs"; exit 1; }
[ "$unmap_fwd" -eq 0 ] || { echo "wave4: FAIL unexpected ID3D12Resource::Unmap forwarded calls=$unmap_fwd"; exit 1; }
echo "wave4: ok"
