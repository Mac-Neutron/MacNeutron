# DXMTRS Wave 2 GPU Optimizations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cut SMITE 2 Jungle Practice `GPUTime` from `8.8–9.8 ms` to `< 8.33 ms` (locked `120 fps`) by implementing all six Approach B host-only GPU optimizations in Rust `DXMTRS` (`dxmt`, `d3d12`, `winemetal`), each gated by a default-ON `DXMT_D3D12_*` runtime escape hatch.

**Architecture:** All changes live in the host native Rust `DXMTRS` workspace (`/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt`) and deploy strictly as native macOS dylibs (`vm/dxmt-native/build.sh` → `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/`). Independent optimizations (Settings, Compute PSO max-threads hint, Typed 32-bit UAV lossless + `RG11B10_FLOAT` clear, Concurrent Compute, Safe `Arc<QueryValues>` GPU-direct fence signals) land first, followed by Extended TBDR Render-Pass Merging, Encoder Overlap + Merge-With-Overlap, MetalFX Fast-Path, and full QA/deploy.

**Tech Stack:** Rust (`1.100.0` workspace), Metal / MetalFX (`objc2-metal`), `dxmt-core`, `d3d12`, `winemetal-sys`, `winemetal-unix`, `tools/audit.sh`, `vm/dxmt-native/build.sh`.

**Spec:** [2026-11-25-dxmtrs-gpu-wave2-design.md](file:///Users/chad/Documents/MacProton/docs/superpowers/specs/2026-11-25-dxmtrs-gpu-wave2-design.md)

## Global Constraints

- **No commits or pushes during execution:** User requested committing and pushing everything after both Project 1 (this plan) and Project 2 (`vm/` Rust port) are verified. Do NOT run `git commit` or `git push`.
- **Host-only native build:** Preserve the 32-byte `WMTComputePipelineInfo` wire layout (`src/winemetal/wire/src/layouts.rs:69-77`) and all other wire structs byte-for-byte. Do NOT rebuild the guest VM image or `winemetal.dll`.
- **Preserve shader cache & Wave 1 work:** Do NOT modify `dxmt-translator`, `airconv`, `/Applications/MacNeutron.app`, or revert uncommitted Wave 1 changes.
- **No `DXMT_D3D12_MEMORYLESS`:** Leave `MEMORYLESS` off by default.
- **Preserve D3D12 queue contracts:** `execute_commits_at_once` (immediate commit on `ExecuteCommandLists`) and `execute_allocates_as_cpp` (0 steady-state allocations per `execute`) must continue passing.
- **DXMT repo gates:** Every task must keep `tools/audit.sh`, `cargo fmt --all -- --check`, and `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings` green (no new `#[allow]`, no `OnceLock` outside allowlist, no `msg_send!`, no PE `JoinHandle::join`).
- **Escape hatches:** Every optimization defaults to ON and disables cleanly via its `DXMT_D3D12_*=0` (or `DXMT_D3D12_SERIAL=1`) env var.

## Review Focus

1. **Stale `Submission.barrier_transitions` across `ID3D12GraphicsCommandList::Reset`:** If `barrier_transitions` is cleared in `list/submission.rs::reset` but missed in `list/state.rs::reset`, reused command lists carry stale barriers into subsequent frames and break merging or mis-index barrier calls. *(Pinned in Task 6.)*
2. **Overlap + Merge intra-merge self-dependency deadlock:** When Pass B depends on Pass A (`B.deps` contains `A.position`) and merges into Pass A under `!serial`, unioning `B.deps` into `order.waits` without filtering out intra-merge positions makes the merged Metal render encoder wait on an invalid/self fence. *(Pinned in Task 7.)*
3. **MetalFX `wait_idx` fence reuse when `!join` in overlap mode:** Reusing `waits[0]` in-place as `scaler.fence` when `TemporalUpscale` is NOT a full `join` corrupts `OrderState::frontier` or stalls sibling encoders waiting on `waits[0]`. *(Pinned in Task 8.)*
4. **Concurrent compute barrier coalescing across Enhanced Barriers (`list/barrier.rs::barrier`):** Multiple sub-barriers translated in one `Barrier()` call must emit at most one `WmtcmdComputeMemoryBarrier` when a dispatch preceded them, and zero barriers when only read-only transitions occurred or no dispatch occurred since the last barrier. *(Pinned in Task 4.)*
5. **`unpack_rg11b10_float` edge bit patterns (0, denormals, max finite, `+Inf`):** Off-by-one exponent bias or mantissa shift when routing lossless `RG11B10_FLOAT` `ClearUnorderedAccessViewUint` through the float pipeline would corrupt cleared UE5 SceneColor texels. *(Pinned in Task 3.)*

---

## File Structure Map

All paths below are relative to `/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt/`:

- `src/dxmt/src/settings.rs` (+ `settings/tests.rs`): Widen `Flags` to `u32`; add 6 default-ON Wave 2 flags.
- `src/winemetal/unix/src/g4.rs` (+ `src/winemetal/sys/src/lib.rs`, `src/winemetal/unix/src/native_win32/abi.rs`): Factor `create_compute_pso`, export `wmt_native_new_compute_pipeline_state` with `maxTotalThreadsPerThreadgroup`.
- `src/d3d12/src/pipeline/compute.rs` (+ `pipeline/graphics/tests.rs` stub, `pipeline/compute/tests.rs`): Wire `wmt_native_new_compute_pipeline_state` with `X*Y*Z` clamping for primary & lazy ICB PSOs.
- `src/dxmt/src/library/clear_uav.rs` (+ `clear_uav/tests.rs`): Lossless-safe `RG11B10_FLOAT` float-unpack path in `begin_texture_u32`.
- `src/d3d12/src/resource.rs` (+ `resource/tests.rs`): Typed non-`RGB9E5_FLOAT` 32-bit UAV lossless compression eligibility.
- `src/d3d12/src/encoder.rs`: Add `dsv_explicit_discard: u8` on `RenderEncoderData`, `has_dispatched_since_barrier: bool` on `ComputeEncoderData`, `barrier_transitions: Vec<(u32, *const c_void, u32, u32)>` on `Submission`, `QueryValues` handle on `EncoderSample` / `TimestampResolve`.
- `src/d3d12/src/allocator.rs` (+ tests): Track compute dispatch state on `ComputeEncoderData`, emit `WmtcmdComputeMemoryBarrier` after compute ICB resolver dispatch.
- `src/d3d12/src/list/barrier.rs` (+ `list/barrier/tests.rs`): Populate `barrier_transitions`; emit coalesced `WmtcmdComputeMemoryBarrier` into active compute encoder.
- `src/d3d12/src/list/clear.rs`, `src/d3d12/src/list/submission.rs`, `src/d3d12/src/list/state.rs`: Record `dsv_explicit_discard`; clear `barrier_transitions` on reset in both reset paths.
- `src/d3d12/src/query_heap.rs`, `src/d3d12/src/list/copy.rs`, `src/d3d12/src/queue/timestamp.rs`: `Arc<QueryValues>` atomic slot store with pending-ring counter & condvar.
- `src/d3d12/src/queue/merge.rs` (+ `queue/merge/tests.rs`): Running merged attachment state (`MergeAttachments`), RO-DSV + discard + inline resolve merging, SRV barrier refusal, standalone `EncoderType::Resolve` folding, overlap-mode merge support with per-entry list index.
- `src/d3d12/src/queue/order.rs` (+ `queue/tests.rs`): Flip `serial_from_env` default to overlap ON; add `alloc_pre_fence` and MetalFX direct-fence helper.
- `src/d3d12/src/queue.rs` (+ `queue/tests.rs`): Wire concurrent compute, GPU-direct non-readback fence signals + `QueryValues` pending wait, overlap+merge external dep union, dedicated `pre_tail` fence, `EncoderType::Resolve` skipped stat, and MetalFX dummy-blit elimination.
- `src/d3d12/src/device/temporal.rs`, `src/d3d12/src/list/upscale.rs`: Zero-copy `Depth32Float_Stencil8` first-try with automatic `Depth32Float` fallback (plus single-pass shader fallback only if M5 Pro MetalFX rejects `Depth32Float_Stencil8`).

---

### Task 1: Wave 2 Settings Flags (`dxmt-core`)

**Files:**
- Modify: `src/dxmt/src/settings.rs:32-128`
- Test: `src/dxmt/src/settings/tests.rs`

**Interfaces:**
- Consumes: existing `dxmt_core::settings::{Flags, Settings}`
- Produces: `Flags` widened to `u32` with six new default-ON constants:
  - `Flags::MERGE_EXTENDED` (`DXMT_D3D12_MERGE_EXTENDED`, off only on `"0"`)
  - `Flags::CONCURRENT_COMPUTE` (`DXMT_D3D12_CONCURRENT_COMPUTE`, off only on `"0"`)
  - `Flags::GPU_FENCE_SIGNAL` (`DXMT_D3D12_GPU_FENCE_SIGNAL`, off only on `"0"`)
  - `Flags::UAV_LOSSLESS` (`DXMT_D3D12_UAV_LOSSLESS`, off only on `"0"`)
  - `Flags::UPSCALE_FAST` (`DXMT_D3D12_UPSCALE_FAST`, off only on `"0"`)
  - `Flags::MAX_THREADS_HINT` (`DXMT_D3D12_MAX_THREADS_HINT`, off only on `"0"`)

- [ ] **Step 1: Write failing tests in `src/dxmt/src/settings/tests.rs`**

Update `unset_variables_give_the_defaults` and `on_by_default_flags_turn_off_only_for_zero`, and add `wave2_flags_default_on_and_disable_only_for_zero`:

```rust
#[test]
fn wave2_flags_default_on_and_disable_only_for_zero() {
    let all_wave2 = Flags::MERGE_EXTENDED
        | Flags::CONCURRENT_COMPUTE
        | Flags::GPU_FENCE_SIGNAL
        | Flags::UAV_LOSSLESS
        | Flags::UPSCALE_FAST
        | Flags::MAX_THREADS_HINT;
    let defaults = with(&[]);
    assert!(defaults.flags.contains(all_wave2));

    let off = with(&[
        ("DXMT_D3D12_MERGE_EXTENDED", "0"),
        ("DXMT_D3D12_CONCURRENT_COMPUTE", "0"),
        ("DXMT_D3D12_GPU_FENCE_SIGNAL", "0"),
        ("DXMT_D3D12_UAV_LOSSLESS", "0"),
        ("DXMT_D3D12_UPSCALE_FAST", "0"),
        ("DXMT_D3D12_MAX_THREADS_HINT", "0"),
    ]);
    assert!(!off.flags.intersects(all_wave2));

    let non_zero = with(&[
        ("DXMT_D3D12_MERGE_EXTENDED", "false"),
        ("DXMT_D3D12_CONCURRENT_COMPUTE", "no"),
        ("DXMT_D3D12_GPU_FENCE_SIGNAL", ""),
        ("DXMT_D3D12_UAV_LOSSLESS", "1"),
        ("DXMT_D3D12_UPSCALE_FAST", "off"),
        ("DXMT_D3D12_MAX_THREADS_HINT", "2"),
    ]);
    assert!(non_zero.flags.contains(all_wave2));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p dxmt-core settings::tests`
Expected: FAIL to compile (`MERGE_EXTENDED` etc. not found on `Flags`).

- [ ] **Step 3: Implement widened `Flags: u32` and the six entries in `src/dxmt/src/settings.rs`**

Change `pub struct Flags: u16` to `pub struct Flags: u32`, define bits `1 << 12` through `1 << 17` for the six flags with doc comments matching existing entries, and add them to `Settings::from_vars`'s `table` using `!is("DXMT_D3D12_*", "0")`. Update the two existing tests in `settings/tests.rs` so their expected default flag sets include the six new flags.

- [ ] **Step 4: Run tests and audit**

Run: `cargo test -p dxmt-core settings::tests && ./tools/audit.sh --file src/dxmt/src/settings.rs`
Expected: PASS (0 failures, 0 audit errors).

---

### Task 2: Compute PSO `maxTotalThreadsPerThreadgroup = X * Y * Z` (Opt 6)

**Files:**
- Modify: `src/winemetal/unix/src/g4.rs:561-605`
- Modify: `src/winemetal/sys/src/lib.rs:21-58`
- Modify: `src/winemetal/unix/src/native_win32/abi.rs` (add ABI signature check if `winemetal_sys` native exports are checked there)
- Modify: `src/d3d12/src/pipeline/compute.rs:78-118,249-272,360-382`
- Modify: `src/d3d12/src/pipeline/graphics/tests.rs:147` (add matching fake `wmt_native_new_compute_pipeline_state` stub)
- Test: `src/d3d12/src/pipeline/compute.rs` (unit test module) & `src/winemetal/unix/src/g4/tests.rs` (if present)

**Interfaces:**
- Consumes: `dxmt_core::settings::Flags::MAX_THREADS_HINT` (Task 1)
- Produces:
  - Native C export in `winemetal_unix` (`g4.rs`):
    ```rust
    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn wmt_native_new_compute_pipeline_state(
        device: u64,
        info: *const WMTComputePipelineInfo,
        max_threads: u32,
        err_out: *mut u64,
    ) -> u64
    ```
  - Helper in `d3d12/src/pipeline/compute.rs`:
    `pub(super) const fn max_threads_hint(threadgroup_size: WMTSize, enabled: bool) -> u32`
    Returns `X * Y * Z` as `u32` when `enabled && total in 1..=1024`, else `0`.

- [ ] **Step 1: Write failing unit tests for `max_threads_hint` and native PSO forwarding**

In `src/d3d12/src/pipeline/compute.rs` (`#[cfg(test)] mod tests` or existing `pipeline/compute/tests.rs` — inspect first):

```rust
#[test]
fn max_threads_hint_computes_product_and_clamps_out_of_range_to_zero() {
    assert_eq!(max_threads_hint(WMTSize { width: 8, height: 8, depth: 1 }, true), 64);
    assert_eq!(max_threads_hint(WMTSize { width: 32, height: 32, depth: 1 }, true), 1024);
    assert_eq!(max_threads_hint(WMTSize { width: 64, height: 1, depth: 1 }, false), 0);
    assert_eq!(max_threads_hint(WMTSize { width: 0, height: 8, depth: 1 }, true), 0);
    assert_eq!(max_threads_hint(WMTSize { width: 1025, height: 1, depth: 1 }, true), 0);
    assert_eq!(max_threads_hint(WMTSize { width: u64::MAX, height: 2, depth: 1 }, true), 0);
}
```

And in `src/d3d12/src/pipeline/graphics/tests.rs`, record the `max_threads` argument passed into the fake `wmt_native_new_compute_pipeline_state` stub and assert `icb_pso_handle()` forwards `X * Y * Z` when `MAX_THREADS_HINT` is enabled.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p d3d12 max_threads_hint`
Expected: FAIL (`max_threads_hint` not found).

- [ ] **Step 3: Implement `create_compute_pso` & `wmt_native_new_compute_pipeline_state` in `winemetal`**

1. In `src/winemetal/unix/src/g4.rs`, extract `fn create_compute_pso(device_handle: u64, info: &WMTComputePipelineInfo, max_threads: u32) -> (u64, u64)` from `mtl_device_new_compute_pipeline_state`. When `max_threads > 0 && max_threads <= 1024`, call `descriptor.setMaxTotalThreadsPerThreadgroup(max_threads as usize)` (verify method name in `objc2_metal::MTLComputePipelineDescriptor`). Keep `mtl_device_new_compute_pipeline_state` calling `create_compute_pso(..., 0)` so wire behavior is unchanged.
2. Export `wmt_native_new_compute_pipeline_state` with `#[unsafe(no_mangle)] pub unsafe extern "C-unwind" fn`, writing `err` to `err_out` if non-null and returning `pso` (`0` if `info.is_null()`).
3. Declare `pub fn wmt_native_new_compute_pipeline_state(device: u64, info: *const wire::WMTComputePipelineInfo, max_threads: u32, err_out: *mut u64) -> u64;` inside `#[cfg(not(windows))] unsafe extern "C-unwind"` in `src/winemetal/sys/src/lib.rs`. Ensure `WMTComputePipelineInfo` layout assertions in `src/winemetal/wire/src/layouts.rs` are untouched.

- [ ] **Step 4: Wire `d3d12/src/pipeline/compute.rs` and test stub**

1. Add `pub(super) const fn max_threads_hint(threadgroup_size: WMTSize, enabled: bool) -> u32` and a helper `unsafe fn create_compute_pipeline_state_with_hint(device: u64, info: *const WMTComputePipelineInfo, threadgroup_size: WMTSize, err_out: *mut u64) -> u64` that calls `wmt_native_new_compute_pipeline_state` on `#[cfg(not(windows))]` when `hint != 0`, otherwise falls back to `MTLDevice_newComputePipelineState`.
2. Call it from both `initialize_compute` (`compute.rs:363`) and `Compute::icb_pso_handle` (`compute.rs:97`, using `self.threadgroup_size`).
3. Add fake `#[unsafe(export_name = "wmt_native_new_compute_pipeline_state")]` alongside the existing `MTLDevice_newComputePipelineState` stub in `src/d3d12/src/pipeline/graphics/tests.rs`.

- [ ] **Step 5: Verify tests, clippy, and audit**

Run: `cargo test -p d3d12 pipeline:: && cargo test -p winemetal-unix --features native && ./tools/audit.sh`
Expected: PASS (0 failures, 0 audit errors).

---

### Task 3: Typed 32-bit UAV Lossless Compression + Lossless `RG11B10_FLOAT` `ClearUav` (Opt 5A)

**Files:**
- Modify: `src/dxmt/src/library/clear_uav.rs:105-135,455-474`
- Test: `src/dxmt/src/library/clear_uav/tests.rs`
- Modify: `src/d3d12/src/resource.rs:1012-1022`
- Test: `src/d3d12/src/resource/tests.rs`

**Interfaces:**
- Consumes: `dxmt_core::settings::Flags::UAV_LOSSLESS` (Task 1), `dxmt_core::format::MTL_DXGI_FORMAT_TYPELESS`, `winemetal_wire::{WMT_PIXEL_FORMAT_RG11B10_FLOAT, WMT_PIXEL_FORMAT_RGB9E5_FLOAT, WMT_TEXTURE_FLAG_LOSSLESS}`
- Produces:
  - `pub(crate) fn unpack_rg11b10_float(r: u32, g: u32, b: u32) -> [f32; 4]` in `clear_uav.rs` (IEEE-754 unsigned e5m6 / e5m5 conversion to `f32`, `a = 0.0`)
  - `pub fn allow_d3d12_lossless(compression: Compression, uav_lossless: bool, dxgi_format: u32, dxgi_flags: u32, pixel_format: u32, uav: bool, castable_formats: &[u32]) -> bool` in `d3d12/src/resource.rs`

- [ ] **Step 1: Write failing tests in `clear_uav/tests.rs` and `d3d12/src/resource/tests.rs`**

In `src/dxmt/src/library/clear_uav/tests.rs` *(pins Review Focus #5)*:
- `unpack_rg11b10_float_preserves_zero_denormals_normals_max_and_inf`:
  - `(0, 0, 0)` → `[0.0, 0.0, 0.0, 0.0]`
  - `(0x3c0, 0x3c0, 0x1e0)` (`1.0, 1.0, 1.0`) → `[1.0, 1.0, 1.0, 0.0]`
  - `(0x001, 0x001, 0x001)` (smallest subnormals: `2^-20`, `2^-20`, `2^-19`) → `[f32::from_bits(0x3580_0000), f32::from_bits(0x3580_0000), f32::from_bits(0x3600_0000), 0.0]`
  - `(0x7bf, 0x7bf, 0x3df)` (max finite: `65024.0`, `65024.0`, `64512.0`) → `[65024.0, 65024.0, 64512.0, 0.0]`
  - `(0x7c0, 0x7c0, 0x3e0)` (`+Inf`) → all three `.is_infinite() && .is_sign_positive()`
- `begin_texture_u32_lossless_rg11b10_uses_native_float_view`:
  - Create a fake `Texture` with `WMT_PIXEL_FORMAT_RG11B10_FLOAT` and `flags = WMT_TEXTURE_FLAG_LOSSLESS`; assert `begin_texture_u32` selects the float clear pipeline and keeps `view.format() == WMT_PIXEL_FORMAT_RG11B10_FLOAT` (never `WMT_PIXEL_FORMAT_R32_UINT`).
  - Create an uncompressed `WMT_PIXEL_FORMAT_RG11B10_FLOAT` (`flags = 0`); assert `begin_texture_u32` preserves the existing `WMT_PIXEL_FORMAT_R32_UINT` path.

In `src/d3d12/src/resource/tests.rs`:
- `typed_32bit_uav_gets_lossless_when_enabled`:
  - `DXGI_FORMAT_R8G8B8A8_UNORM`, `DXGI_FORMAT_R11G11B10_FLOAT`, `DXGI_FORMAT_R10G10B10A2_UNORM` with `uav = true`, `uav_lossless = true`, `Compression::Default`, empty `castable_formats` → `true`.
  - Same formats with `uav_lossless = false` or `Compression::RenderTargets` or `Compression::Off` → `false`.
  - `DXGI_FORMAT_R8G8B8A8_TYPELESS` with `uav = true` → `false`.
  - `DXGI_FORMAT_R9G9B9E5_SHAREDEXP` (`WMT_PIXEL_FORMAT_RGB9E5_FLOAT`) with `uav = true` → `false`.
  - `DXGI_FORMAT_R8G8B8A8_UNORM` with `castable_formats = &[DXGI_FORMAT_R32_UINT]` → `false`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p dxmt-core clear_uav::tests && cargo test -p d3d12 resource::tests`
Expected: FAIL to compile (`unpack_rg11b10_float` / `allow_d3d12_lossless` not found).

- [ ] **Step 3: Implement `unpack_rg11b10_float` and lossless branch in `src/dxmt/src/library/clear_uav.rs`**

Add `fn unpack_unsigned_float(bits: u32, mantissa_bits: u32) -> f32` (handles `exp == 0` subnormals via `mant as f32 * 2f32.powi(-(14 + mantissa_bits as i32))` or exact IEEE bit assembly; `exp == 31` → `+Inf` when `mant == 0`, quiet NaN otherwise; normal → `((exp + 112) << 23) | (mant << (23 - mantissa_bits))`) and `unpack_rg11b10_float(r, g, b)`.
In `ClearUav::begin_texture_u32`: when `view_format == WMT_PIXEL_FORMAT_RG11B10_FLOAT && (texture.info().flags & WMT_TEXTURE_FLAG_LOSSLESS) != 0`, convert `color` via `unpack_rg11b10_float(color[0], color[1], color[2])`, store `f32::to_bits` into `self.color`, keep `self.target` on the native `view`, and call `self.set_texture_pipeline(ctx, texture, view, false)`.

- [ ] **Step 4: Implement `allow_d3d12_lossless` in `src/d3d12/src/resource.rs`**

In `populate_texture_info_opt` (`resource.rs:1012-1021`), replace `lossless(...) && !castable_formats_disable_lossless(...)` with `allow_d3d12_lossless(settings().d3d12_compression, settings().enabled(Flags::UAV_LOSSLESS), desc.format, fmt_desc.flag, info.pixel_format, uav, castable_formats)` where typed 32-bit UAVs (`(dxgi_flags & MTL_DXGI_FORMAT_TYPELESS) == 0 && pixel_format != WMT_PIXEL_FORMAT_RGB9E5_FLOAT`) bypass only the `r32_view` prohibition when `uav_lossless && compression == Compression::Default`, while still respecting `Compression::Off`, `Compression::RenderTargets`, `castable_formats_disable_lossless`, `ALLOW_CROSS_ADAPTER`, `TEXTURE_LAYOUT_UNKNOWN`, and `SMALL_RESOURCE_PLACEMENT_ALIGNMENT`.

- [ ] **Step 5: Verify tests and audit**

Run: `cargo test -p dxmt-core clear_uav::tests && cargo test -p d3d12 resource::tests && ./tools/audit.sh`
Expected: PASS (0 failures, 0 audit errors).

---

### Task 4: Concurrent Compute Encoders + In-Encoder `memoryBarrier` (Opt 3)

**Files:**
- Modify: `src/d3d12/src/encoder.rs:393-400`
- Modify: `src/d3d12/src/allocator.rs` (compute dispatch sites + `encode_indirect_compute_command:936-962` + new `pub fn compute_memory_barrier(&mut self, scope: u8)`)
- Modify: `src/d3d12/src/list/barrier.rs:75-225,289-331`
- Modify: `src/d3d12/src/queue.rs:1408-1425`
- Test: `src/d3d12/src/list/barrier/tests.rs` (or `src/d3d12/src/list/draw/tests.rs` / `allocator/tests.rs`) & `src/d3d12/src/queue/tests.rs`

**Interfaces:**
- Consumes: `dxmt_core::settings::Flags::CONCURRENT_COMPUTE` (Task 1), `winemetal_wire::{WMT_COMPUTE_COMMAND_MEMORY_BARRIER, WMT_BARRIER_SCOPE_BUFFERS, WMT_BARRIER_SCOPE_TEXTURES, WmtcmdComputeMemoryBarrier}`
- Produces:
  - `ComputeEncoderData::has_dispatched_since_barrier: bool` (initialized `false`; set `true` whenever a compute dispatch or `EXECUTE_COMMANDS_IN_BUFFER` is encoded into `ComputeEncoderData`; cleared to `false` when `compute_memory_barrier` emits a barrier)
  - `Allocator::compute_memory_barrier(&mut self, scope: u8) -> bool` (emits `WmtcmdComputeMemoryBarrier` only when `encoder_current` is `Compute` and `has_dispatched_since_barrier` is `true`, returning whether emitted)

- [ ] **Step 1: Write failing tests for compute barrier emission, coalescing, ICB resolver barrier, and concurrent encoder flag**

Add tests covering *(including Review Focus #4)*:
1. `compute_barrier_emitted_after_dispatch_on_uav_and_write_transition`: record Compute dispatch → `ResourceBarrier(UAV)` → assert `WmtcmdComputeMemoryBarrier` (`BUFFERS | TEXTURES`) present in `ComputeEncoderData`'s command chain.
2. `compute_barrier_skipped_on_readonly_transition_and_coalesced_across_enhanced_barriers`:
   - Compute dispatch → `ResourceBarrier(SRV -> COPY_SOURCE)` (read-only to read-only) → assert NO `WmtcmdComputeMemoryBarrier` emitted.
   - Compute dispatch → `Barrier()` with 3 texture/buffer UAV barriers in one call → assert **exactly 1** `WmtcmdComputeMemoryBarrier` emitted (not 3).
   - Second `ResourceBarrier(UAV)` with no intervening dispatch → assert still **1** barrier total.
3. `compute_indirect_resolver_emits_buffer_memory_barrier_before_execute`: call `encode_indirect_compute_command` → assert command chain contains `DISPATCH` → `MEMORY_BARRIER(WMT_BARRIER_SCOPE_BUFFERS)` → `EXECUTE_COMMANDS_IN_BUFFER` in order.
4. `queue_opens_concurrent_compute_encoder_when_flag_enabled`: in `queue/tests.rs`, assert fake `MTLCommandBuffer_computeCommandEncoder` / `WithSampleBuffers` receives `concurrent = true` by default (and check helper respects `Flags::CONCURRENT_COMPUTE`).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p d3d12 compute_barrier`
Expected: FAIL to compile (`compute_memory_barrier` / `has_dispatched_since_barrier` not found).

- [ ] **Step 3: Implement `has_dispatched_since_barrier`, `compute_memory_barrier`, and ICB resolver barrier**

1. Add `pub has_dispatched_since_barrier: bool` to `ComputeEncoderData` (`encoder.rs:395`), initialized `false` wherever `ComputeEncoderData` is constructed.
2. In `allocator.rs::encode_compute_cmd`, whenever `cmd` is `WMT_COMPUTE_COMMAND_DISPATCH`, `WMT_COMPUTE_COMMAND_DISPATCH_THREADS`, `WMT_COMPUTE_COMMAND_DISPATCH_INDIRECT`, or `WMT_COMPUTE_COMMAND_EXECUTE_COMMANDS_IN_BUFFER` (inspect all compute dispatch command constants in `allocator.rs` / `list/draw.rs` / `list/indirect.rs`), set `(*compute).has_dispatched_since_barrier = true`.
3. Add `pub fn compute_memory_barrier(&mut self, scope: u8) -> bool` on `Allocator`: if `encoder_current` is non-null, `kind == EncoderType::Compute`, and `has_dispatched_since_barrier` is `true`, encode `WmtcmdComputeMemoryBarrier { r#type: WMT_COMPUTE_COMMAND_MEMORY_BARRIER, reserved: [0; 3], next: MemPtr::NULL, scope }`, set `has_dispatched_since_barrier = false`, and return `true`.
4. In `allocator.rs::encode_indirect_compute_command` (`allocator.rs:945`), immediately after the resolver `WmtcmdComputeDispatch` and before `WmtcmdComputeExecutecommands`, call `self.compute_memory_barrier(WMT_BARRIER_SCOPE_BUFFERS)` (unconditionally when `CONCURRENT_COMPUTE` is enabled, or always — harmless on serial encoders and guaranteed safe on concurrent).
5. Audit `list/clear.rs` (`ClearUnorderedAccessView*` / multi-rect clears) to confirm whether multiple rects inside one `ClearUav` write disjoint regions (no hazard) or overlapping regions; add `compute_memory_barrier` only if overlapping dependent dispatches exist.

- [ ] **Step 4: Emit coalesced barrier in `list/barrier.rs` and enable `concurrent` in `queue.rs`**

1. In `list/barrier.rs::resource_barrier`: track `let mut needs_compute_barrier = false;` set `true` whenever a barrier in `slice` is NOT skipped by `BEGIN_ONLY` or `read_only(before) && read_only(after)`. After the loop, if `needs_compute_barrier && settings().enabled(Flags::CONCURRENT_COMPUTE) && !list.allocator.is_null()`, call `alloc.compute_memory_barrier(WMT_BARRIER_SCOPE_BUFFERS | WMT_BARRIER_SCOPE_TEXTURES)`. (Because `has_dispatched_since_barrier` resets to `false` on the first emission, `list/barrier.rs::barrier`'s loop over `legacy` automatically coalesces to at most 1 barrier!)
2. In `queue.rs:1408-1424`: compute `let concurrent = settings().enabled(Flags::CONCURRENT_COMPUTE);` and pass `concurrent` instead of `false` to both `MTLCommandBuffer_computeCommandEncoderWithSampleBuffers` and `MTLCommandBuffer_computeCommandEncoder`.

- [ ] **Step 5: Verify tests and audit**

Run: `cargo test -p d3d12 && ./tools/audit.sh`
Expected: PASS (all `d3d12` tests green, 0 audit errors).

---

### Task 5: Safe `Arc<QueryValues>` + GPU-Direct Non-Readback Fence Signals (Opt 4)

**Files:**
- Modify: `src/d3d12/src/query_heap.rs:39-94` (and `create_query_heap`)
- Modify: `src/d3d12/src/encoder.rs:93-128,472-481`
- Modify: `src/d3d12/src/list/copy.rs:1087-1102,1196-1209`
- Modify: `src/d3d12/src/queue/timestamp.rs:47-53,236-272`
- Modify: `src/d3d12/src/queue.rs:145-230,338-455,927,1054,1259,1277,1365,1383,1460,1540,1828,1836-1900`
- Test: `src/d3d12/src/queue/tests.rs`

**Interfaces:**
- Consumes: `dxmt_core::settings::Flags::GPU_FENCE_SIGNAL` (Task 1)
- Produces:
  - `pub struct QueryValues` in `src/d3d12/src/query_heap.rs`:
    ```rust
    pub struct QueryValues {
        slots: Box<[AtomicU64]>,
        pending: Mutex<u32>,
        cv: Condvar,
    }
    ```
    Methods:
    - `pub fn new(len: usize) -> Arc<Self>`
    - `pub fn store(&self, index: usize, value: u64)` (`Ordering::Release`)
    - `pub fn load(&self, index: usize) -> u64` (`Ordering::Acquire`)
    - `pub fn add_pending(&self)` (increments `pending` under lock)
    - `pub fn finish_pending(&self)` (decrements `pending` under lock; `cv.notify_all()` when `0`)
    - `pub fn wait_pending(&self)` (fast-path or wait on `cv` until `*pending == 0`; add `pending_count: AtomicU32` mirror so `wait_pending()` skips locking when `pending_count.load(Ordering::Acquire) == 0`!)
  - `EncoderSample` holds `values: Option<Arc<QueryValues>>` + `value_slot: u32` (replaces raw `value: *mut u64`).
  - `TimestampResolve` and `InflightResolve` hold `values: Option<Arc<QueryValues>>` + `values_base: u32` (replaces raw `values: *const u64`).
  - `InflightCommandBuffer` holds reused `sample_values: Vec<(u32, Arc<QueryValues>, u32)>` (or `sample_values: Vec<(u32, u32, u32)>` indexing into deduplicated `sample_heaps: Vec<Arc<QueryValues>>` so `add_pending` / `finish_pending` runs once per distinct `QueryValues` per slot!).

- [ ] **Step 1: Write failing tests in `src/d3d12/src/queue/tests.rs`**

Add tests:
1. `gpu_fence_signal_encodes_shared_event_directly_with_ring_timestamps`: submit a command list with `EndQuery(TIMESTAMP)` (ring sampled, no `ResolveQueryData`) followed by `Queue::signal(fence, 1)` → assert `MTLCommandBuffer_encodeSignalEvent` IS called on `generation.shared` directly (NOT deferred to `inflight.signals`).
2. `gpu_fence_signal_still_defers_when_resolve_query_data_pending`: submit a command list with `EndQuery(TIMESTAMP)` + `ResolveQueryData` followed by `Queue::signal(fence, 1)` → assert `generation.shared` IS deferred to `inflight.signals` and resolved before signaling.
3. `query_heap_drop_before_ring_retire_is_safe`: submit a command list with `EndQuery(TIMESTAMP)` on a `QueryHeap`, immediately drop/release the `QueryHeap`, then allow `waiting_thread_loop` to retire the slot → assert no UAF / clean completion and `QueryValues` writes succeed into the retained `Arc`.
4. `cross_queue_resolve_waits_for_pending_ring_values`: call `qv.add_pending()` on a `QueryValues`, spawn a thread that sleeps briefly, writes `qv.store(0, 0xDEAD_BEEF)`, and calls `qv.finish_pending()`; assert `qv.wait_pending()` blocks until done and `qv.load(0) == 0xDEAD_BEEF`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p d3d12 gpu_fence_signal`
Expected: FAIL to compile (`QueryValues` not found).

- [ ] **Step 3: Implement `QueryValues` in `src/d3d12/src/query_heap.rs` and update `encoder.rs` / `list/copy.rs`**

1. Implement `QueryValues` with `slots: Box<[AtomicU64]>`, `pending_fast: AtomicU32`, `pending: Mutex<u32>`, `cv: Condvar`. Replace `QueryHeap.values: Vec<u64>` with `pub values: Arc<QueryValues>`.
2. Update `EncoderSample` (`encoder.rs:95`) to replace `value: *mut u64` with `values: Option<Arc<QueryValues>>` and `value_slot: u32` (update `EMPTY`, `Clone`, `Default`; remember `drop_encoder_in_place` already drops `EncoderData` which drops `samples: [EncoderSample; 4]`).
3. Update `TimestampResolve` (`encoder.rs:473`) to replace `values: *const u64` with `values: Option<Arc<QueryValues>>` and `values_base: u32`.
4. Update `list/copy.rs::end_timestamp` (`1087-1100`) and `resolve_query_data` (`1197-1208`) to clone `Arc::clone(&heap.values)` and pass `index` / `chunk * TIMESTAMPS_PER_BUFFER`.

- [ ] **Step 4: Update `queue/timestamp.rs` and `queue.rs` (`waiting_thread_loop` & `pool.owe`)**

1. On `InflightCommandBuffer`: replace `sample_values: Vec<(u32, *mut u64)>` with:
   - `sample_heaps: Vec<Arc<QueryValues>>` (deduplicated per command buffer; retains capacity across `clear_for_reuse()`!)
   - `sample_values: Vec<(u32, u32, u32)>` = `(ring_offset, heap_idx_in_sample_heaps, value_slot)`
2. In `queue/timestamp.rs::allocate_ring_slot`: for each sample with `Some(qv)`, look up or push `Arc::clone(qv)` into `ring.sample_heaps` (calling `qv.add_pending()` ONLY on first insertion into `sample_heaps` for that cmdbuf!), and push `(rel_idx, heap_idx, sample.value_slot)` into `ring.sample_values`.
3. In `queue.rs::waiting_thread_loop`:
   - When `n > 0`: write each `(idx, heap_idx, slot)` via `inflight.sample_heaps[heap_idx].store(slot as usize, val)`. Then iterate `&inflight.sample_heaps` calling `qv.finish_pending()` and `inflight.sample_heaps.clear()`.
   - Also make sure if `sample_count == 0` or on `Drop`/error, any `sample_heaps` are cleared with `finish_pending()` (invariant: `sample_heaps` is non-empty iff `sample_count > 0`, and always drained in `waiting_thread_loop`).
   - In `if inflight.owes_cpu` before copying `r.values`: call `qv.wait_pending()`, then copy `qv.load((r.values_base + r.start + k) as usize)` into `dst` (and aliases via `qv.load((r.values_base + sample) as usize)`).
4. In `queue.rs::execute`: at the `ring_sampling`-only call sites (`927, 1054, 1259, 1277, 1365, 1383, 1460, 1540, 1828`), gate `self.pool.owe(&mut inflight)` with `if !settings().enabled(Flags::GPU_FENCE_SIGNAL)`. Keep `self.pool.owe(&mut inflight)` UNCONDITIONAL at `738` (`!sub.timestamp_resolves.is_empty()`), `1857` (`Queue::signal` deferred), and `1896` (`Queue::wait`).

- [ ] **Step 5: Verify all `d3d12` tests (including `execute_commits_at_once` and `execute_allocates_as_cpp`) and audit**

Run: `cargo test -p d3d12 && ./tools/audit.sh`
Expected: PASS (`execute_commits_at_once`, `execute_allocates_as_cpp`, and all new Opt 4 tests pass; 0 audit errors).

---

### Task 6: Extended TBDR Render-Pass Merging + SRV Barrier Guard + Standalone Resolve Folding (Opt 1)

**Files:**
- Modify: `src/d3d12/src/encoder.rs:325-346,502-529`
- Modify: `src/d3d12/src/list/clear.rs:1030-1046`
- Modify: `src/d3d12/src/list/barrier.rs:176-218`
- Modify: `src/d3d12/src/list/submission.rs:36-46`
- Modify: `src/d3d12/src/list/state.rs:699-707`
- Modify: `src/d3d12/src/queue/merge.rs:108-365,480-535`
- Modify: `src/d3d12/src/queue.rs:763-770,967-982`
- Test: `src/d3d12/src/queue/merge/tests.rs` & `src/d3d12/src/list/submission/tests.rs`

**Interfaces:**
- Consumes: `dxmt_core::settings::Flags::MERGE_EXTENDED` (Task 1)
- Produces:
  - `RenderEncoderData::dsv_explicit_discard: u8` (bit 0 = depth explicit ending discard, bit 1 = stencil explicit ending discard)
  - `Submission::barrier_transitions: Vec<(u32, *const c_void, u32, u32)>` (`(call, key, state_before, state_after)`)
  - `MergePlan::extended: bool` (initialized from `settings().enabled(Flags::MERGE_EXTENDED)`)
  - Updated `MergePlan::plan_merge` mutating `info: &mut WMTRenderPassInfo` with final store/resolve actions across all merged render passes + optional trailing `EncoderType::Resolve`.

- [ ] **Step 1: Write failing tests in `queue/merge/tests.rs` and `list/submission/tests.rs`**

Add tests *(including Review Focus #1)*:
1. `extended_merge_allows_dont_care_load_and_terminal_discard_or_resolve`:
   - Pass A (`STORE`) + Pass B (`LOAD`, `DONT_CARE` store) → merges, `info.colors[0].store_action == DONT_CARE`, and a third Pass C (`LOAD`) does NOT merge after B.
   - Pass A (`STORE`) + Pass B (`LOAD`, inline `MULTISAMPLE_RESOLVE` with `resolve_attachment`) → merges, `info.colors[0]` gets B's `resolve_texture`/`resolve_level`/`resolve_slice`/`store_action`, and Pass C does NOT merge after B.
   - Pass A (`STORE`) + Pass B (`DONT_CARE` load, `STORE`) → merges, keeping A's load action and B's `STORE`.
2. `extended_merge_depth_write_into_ro_dsv_preserves_store_and_blocks_srv_barrier`:
   - Pass A (`depth STORE`, `dsv_readonly_flags = 0`) + Pass B (`depth LOAD`, `store = DONT_CARE`, `dsv_readonly_flags = 1`, `dsv_explicit_discard = 0`) across `DEPTH_WRITE -> DEPTH_READ` barrier → merges with `info.depth.store_action == WMT_STORE_ACTION_STORE`!
   - Same A + B, followed by Pass C (`dsv_explicit_discard = 1`, `store = DONT_CARE`) → all three merge with `info.depth.store_action == WMT_STORE_ACTION_DONT_CARE`.
   - Same A + B across `DEPTH_WRITE -> DEPTH_READ | PIXEL_SHADER_RESOURCE` barrier naming depth → **REFUSED** (`CROSS_WRITE`, preventing stale-depth SRV sampling!).
3. `standalone_resolve_folds_across_non_srv_dst_barrier_and_refuses_srv_dst`:
   - Render pass A (`colors[0] = msaa_rt`) + barriers (`msaa_rt: RENDER_TARGET -> RESOLVE_SOURCE`, `dst: PRESENT -> RESOLVE_DEST`) + `ResolveEncoderData(msaa_rt -> dst)` → folds into A (`info.colors[0].resolve_texture == dst`, `store_action == STORE_AND_MULTISAMPLE_RESOLVE`, `resolve` in `merged`).
   - Same setup but `dst: PIXEL_SHADER_RESOURCE -> RESOLVE_DEST` → **REFUSED** (not folded, avoiding bindless-SRV hazard).
4. `legacy_merge_mode_keeps_original_rejections`: with `extended = false`, verify `same_target` rejects resolve, `DONT_CARE` store, and mismatched `dsv_readonly_flags` (preserving existing test intent).
5. `command_list_reset_clears_barrier_transitions` *(Review Focus #1)*: populate `list.submission.barrier_transitions`, call both `submission::reset(&mut list)` and `state::reset` path → assert `barrier_transitions.is_empty()` in both cases!

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p d3d12 queue::merge::tests`
Expected: FAIL to compile / FAIL assertions.

- [ ] **Step 3: Add `dsv_explicit_discard` and `barrier_transitions` (including BOTH reset paths)**

1. Add `pub dsv_explicit_discard: u8` to `RenderEncoderData` (`encoder.rs:337`), initialized `0` in `List::empty_render_pass()`.
2. In `list/clear.rs::end_render_pass` (`1039-1044`): when setting `render.depth.store_action = WMT_STORE_ACTION_DONT_CARE`, set `render.dsv_explicit_discard |= 1`; when setting `render.stencil.store_action = WMT_STORE_ACTION_DONT_CARE`, set `render.dsv_explicit_discard |= 2`.
3. Add `pub barrier_transitions: Vec<(u32, *const c_void, u32, u32)>` to `Submission` (`encoder.rs:512`), initialized `Vec::new()`.
4. In `list/barrier.rs::resource_barrier` (`178-189`): push `(call, key, tr.state_before, tr.state_after)` into `list.submission.barrier_transitions` for every `TRANSITION` barrier.
5. Clear `list.submission.barrier_transitions.clear()` in BOTH `list/submission.rs::reset` (`44`) AND `list/state.rs::reset` (`706`).

- [ ] **Step 4: Implement extended merging, SRV barrier guard, and standalone resolve folding in `queue/merge.rs` & `queue.rs`**

1. Add `pub extended: bool` to `MergePlan` (wired from `settings().enabled(Flags::MERGE_EXTENDED)` in `QueueCommitState::new`).
2. Add internal `MergeAttachments` tracker initialized from `base` and `info`: tracks `color_terminal: [bool; 8]`, `depth_terminal: bool`, `stencil_terminal: bool`, and running `depth_store`/`stencil_store`.
3. Add `can_merge_extended(base: &RenderEncoderData, state: &MergeAttachments, next: &RenderEncoderData) -> bool` and `apply_merged_attachments(state: &mut MergeAttachments, next: &RenderEncoderData, info: &mut WMTRenderPassInfo)` implementing exact spec §5 Opt 1 rules (matching `colors`/`depth`/`stencil` attachments/levels/slices/depth_planes, `render_target_*`, `default_raster_sample_count`, `dsv_planar_flags`, `visibility_buffer`, `use_geometry`, `use_tessellation`; relaxing `dsv_readonly_flags`, `load_action ∈ {LOAD, DONT_CARE}`, `store_action ∈ {STORE, DONT_CARE, MULTISAMPLE_RESOLVE, STORE_AND_MULTISAMPLE_RESOLVE}` when `!terminal`).
4. In `MergePlan::crossable`: for each crossing `(after, until]`, scan `sub.barrier_transitions` for `(call, key, _before, after_state)` in range where `(after_state & NON_ATTACHMENT_READ_STATES) != 0 || after_state == D3D12_RESOURCE_STATE_COMMON` (`NON_ATTACHMENT_READ_STATES = PIXEL_SHADER_RESOURCE | NON_PIXEL_SHADER_RESOURCE | COPY_SOURCE | RESOLVE_SOURCE | INDIRECT_ARGUMENT`); if `!key.is_null() && self.writes_key(&base.base, &next.base, key)`, return `CROSS_WRITE`.
5. In `MergePlan::plan_merge`: when `self.extended && cur_ref.kind == EncoderType::Resolve`:
   - Find matching color slot `slot` on `base` where `base.colors[slot].attachment == resolve.src` (same attachment, level 0 / matching view, `!color_terminal[slot]`, `info.colors[slot].resolve_texture == 0`).
   - Verify `fits_samples(&resolve.base, &mut n, info, sampling)` and `resolve_crossable(base, resolve, lists, serial)` (refuses opaque barriers, `writes_unknown`/`deferred_write`, unknown keys, any `src` transition other than `RENDER_TARGET -> RESOLVE_SOURCE`, and any `dst` transition unless `state_after == RESOLVE_DEST` and `(state_before & SHADER_OR_RENDER_READABLE) == 0 && state_before != COMMON`).
   - On success: set `info.colors[slot].resolve_texture`, `resolve_level`, `resolve_slice`, `resolve_depth_plane`, `store_action = STORE_AND_MULTISAMPLE_RESOLVE`, push `cursor` (and any `self.folds`) to `self.merged`, update `merged_list = l`, and `break`.
6. In `queue.rs:763-769`: add `else if cur_ref.kind == EncoderType::Resolve { crate::count!("#resolves folded into render pass", 1); }`.

- [ ] **Step 5: Verify tests and audit**

Run: `cargo test -p d3d12 && ./tools/audit.sh`
Expected: PASS (all `d3d12` tests pass, 0 audit errors).

---

### Task 7: Encoder Overlap Default ON + Merge-With-Overlap + Dedicated `pre_tail` Fence (Opt 2)

**Files:**
- Modify: `src/d3d12/src/queue/order.rs:42-48,130-192` (add `alloc_pre_fence` and `add_extra_waits` / helper)
- Modify: `src/d3d12/src/queue/merge.rs:77-88,114-127,207-363`
- Modify: `src/d3d12/src/queue.rs:1105-1180`
- Test: `src/d3d12/src/queue/tests.rs` & `src/d3d12/src/queue/merge/tests.rs`

**Interfaces:**
- Consumes: `MergePlan` (Task 6)
- Produces:
  - `serial_from_env(overlap: Option<&str>, serial: Option<&str>) -> bool` returning `overlap == Some("0") || serial == Some("1")`
  - `MergePlan::merged_lists: Vec<usize>` (parallel to `MergePlan::merged`, recording the `lists` index of each merged encoder)
  - `OrderState::alloc_pre_fence(&mut self) -> u16` (allocates a distinct fence index for `pre_tail` indirect-draw compute resolve, forcing a full join if ring wrap-around collides with `group - 1`)

- [ ] **Step 1: Write failing tests in `queue/tests.rs` and `queue/merge/tests.rs`**

Update `serial_from_env` test (`queue/tests.rs:411-417`) and add tests *(including Review Focus #2)*:
1. `serial_from_env_defaults_to_overlap_and_honors_escape_hatches`:
   - `(None, None) == false`, `(Some(""), None) == false`, `(Some("1"), None) == false`
   - `(Some("0"), None) == true`, `(None, Some("1")) == true`, `(Some("1"), Some("1")) == true`
2. `merge_works_in_overlap_mode_and_unions_external_deps_excluding_self` *(Review Focus #2)*:
   - Construct list with: Enc 0 (`Blit`, pos 0) → Enc 1 (`Render A`, pos 1, `join = false`, `deps = []`) → Enc 2 (`Render B`, pos 2, `join = false`, `deps = [0, 1]` where `1` is intra-merge `Render A` and `0` is external `Blit`).
   - Execute in overlap mode (`serial = false`) → assert Enc 1 and Enc 2 merge into 1 Metal render pass whose wait fences include `list_fences[0]` and do **NOT** include `fence` (no self-wait!) or uninitialized slots.
3. `merge_in_overlap_mode_upgrades_strict_on_joined_or_cross_list_merge`:
   - List 0 ends with `Render A` (`join = false`), List 1 starts with `Render B` (`join = true`) → execute in overlap mode → assert merged render pass waits on full `frontier` (`strict = true`).
4. `pre_tail_indirect_resolve_uses_distinct_fence_from_render_pass`:
   - Render pass with non-null `pre_tail` → execute → assert compute `indirect resolve` updates `pre_fence`, render pass waits on `[pre_fence]` and updates `fence`, with `pre_fence != fence`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p d3d12 serial_from_env`
Expected: FAIL (`serial_from_env(None, None)` currently returns `true`).

- [ ] **Step 3: Implement `serial_from_env` flip and `OrderState::alloc_pre_fence` in `queue/order.rs`**

1. Change `serial_from_env` to `overlap == Some("0") || serial == Some("1")`.
2. Add `pub fn alloc_pre_fence(&mut self) -> u16` on `OrderState`: allocates `let f = self.next_fence; self.next_fence = (self.next_fence + 1) % FENCE_COUNT_U16;`, checks wrap-around `if self.fence_group[usize::from(f)] + 1 >= self.group` (draining `self.frontier` into `self.waits` and incrementing `self.group`), sets `self.fence_group[usize::from(f)] = self.group`, and returns `f` without overwriting `list_fences` or adding `f` to `frontier` (the immediately following render pass consumes `f` via `waits = [f]` and puts its own `fence` into `frontier`).
3. Audit existing tests in `queue/tests.rs` that construct `Queue::new_dummy()` (which calls `serial_from_env(None, None)`) — if any existing test specifically tests serial-mode behavior, pass `serial = true` explicitly or verify it remains valid under overlap mode!

- [ ] **Step 4: Enable overlap merging in `queue/merge.rs` and wire dep union + `pre_tail` in `queue.rs`**

1. In `queue/merge.rs`:
   - Add `pub merged_lists: Vec<usize>` to `MergePlan` (cleared alongside `merged`; pushed with `l` whenever pushing into `self.merged`, and `self.folds` carries `(ptr, list_idx)` so folded blits record their exact list index too).
   - Remove `if !serial { return CROSS_OVERLAP; }` (`merge.rs:124-126`) and remove `(!base_ref.base.join && !serial) ||` (`merge.rs:221`).
2. In `queue.rs` render pass encoding (`1105-1165`):
   - Before `commit.order.order(Some(cur_ref), strict)`:
     - Check if any `(&m, &m_list)` in `commit.merge.merged.iter().zip(&commit.merge.merged_lists)` has `(*m).join || m_list != i`. If so, set `strict = true`.
     - Track `let has_merged_non_render_or_join = ...`.
   - Call `let fence = commit.order.order(Some(cur_ref), strict);` and `let mut early = commit.order.early;`.
   - If `!strict && !commit.merge.merged.is_empty()`:
     - For each `&m` in `&commit.merge.merged`: iterate `m.deps[0..m.dep_count]`. For each `dep`: skip if `dep < commit.order.list_join`, skip if `dep == cur_ref.position`, skip if `commit.merge.merged.iter().any(|&mp| (*mp).position == dep)`. Otherwise look up `dep_fence = commit.order.list_fences[dep as usize]`; if `dep_fence != NO_FENCE && !commit.order.waits.contains(&dep_fence)`, push `dep_fence` into `commit.order.waits`.
   - If `!commit.merge.merged.is_empty()` and (`has_merged_non_render_or_join` or `commit.order.waits` gained extra deps): suppress `early = NO_FENCE` (and if `commit.order.group_wait == commit.order.early` when suppressed, restore `commit.order.group_wait = fence` so subsequent encoders wait on `fence` cleanly!).
   - When `!data.pre_tail.is_null() && !dumping`: call `let pre_fence = commit.order.alloc_pre_fence();`, pass `pre_fence` to `encode_indirect_resolve`, then `commit.order.waits.clear(); commit.order.waits.push(pre_fence);`.

- [ ] **Step 5: Verify all `d3d12` tests and audit**

Run: `cargo test -p d3d12 && ./tools/audit.sh`
Expected: PASS (all `d3d12` tests green, 0 audit errors).

---

### Task 8: MetalFX Fast-Path — Eliminate Dummy Sync Blits & Zero-Copy Direct Depth (Opt 5B + 5C)

**Files:**
- Modify: `src/d3d12/src/queue/order.rs` (add `order_in_place_reuse` or helper for direct single-wait `join` fence reuse)
- Modify: `src/d3d12/src/queue.rs:1482-1796`
- Modify: `src/d3d12/src/device/temporal.rs:370-383,563-615,780-860` (both `create_temporal_scaler` and `create_temporal_denoised_scaler`)
- Modify (only if live M5 Pro MetalFX probe rejects `Depth32Float_Stencil8`): `src/dxmt/dxmt_command.metal`, `src/d3d12/src/list/upscale.rs`
- Test: `src/d3d12/src/queue/tests.rs` & `src/d3d12/src/device/temporal/tests.rs` (or `temporal.rs` tests)

**Interfaces:**
- Consumes: `dxmt_core::settings::Flags::UPSCALE_FAST` (Task 1), `OrderState` (Task 7)
- Produces:
  - `OrderState::try_order_single_fence_passthrough(&mut self, e: &EncoderData, strict: bool) -> Option<u16>`: returns `Some(wait_idx)` **only** when `e.join || strict` (full join drains `frontier`) AND `self.frontier.len() == 1` AND `self.fence_group[wait_idx] + 1 < self.group` (or safely updates `self.group += 1; self.frontier = [wait_idx]; self.group_wait = wait_idx; self.fence_group[wait_idx] = self.group; self.list_join = e.position; self.list_fences[pos] = wait_idx`).
  - `device::temporal::preferred_depth_pixel_format(dxgi_format: u32, upscale_fast: bool) -> (u32, Option<u32>)` returning `(primary_format, fallback_format)` — e.g. `(DEPTH32_FLOAT_STENCIL8, Some(DEPTH32_FLOAT))` when `upscale_fast` is true and input is `D32_FLOAT_S8X24_UINT` / `R32G8X24_TYPELESS`.

- [ ] **Step 1: Live M5 Pro MetalFX format probe (before finalizing depth fallback scope)**

Compile a temporary Objective-C probe in `/tmp/probe_fx` (sandboxed) and run it once on the M5 Pro GPU (`BypassSandbox: true`, then delete `/tmp/probe_fx`) testing BOTH `MTLFXTemporalScalerDescriptor` AND `MTLFXFrameInterpolatorDescriptor` with `MTLPixelFormatDepth32Float_Stencil8`, `MTLPixelFormatDepth32Float`, and `MTLPixelFormatR32Float`. Record the exact `OK`/`NIL` results so Step 4 implements only the needed path (zero dead code).

- [ ] **Step 2: Write failing unit tests in `queue/tests.rs` and `device/temporal.rs`**

Add tests *(including Review Focus #3)*:
1. `metalfx_upscale_skips_both_dummy_blits_on_single_wait_join_without_timestamps`: execute `Blit` → `TemporalUpscale` (`join = true`, no timestamps) → `Blit` → assert `0` dummy `scratch_fill` blit encoders emitted around `MTLCommandBuffer_encodeTemporalScale`, and `encodeTemporalScale` receives the exact fence handle updated by the preceding `Blit`!
2. `metalfx_upscale_does_not_reuse_wait_fence_when_not_join` *(Review Focus #3)*: execute `Blit 0` → `Blit 1` (parallel sibling, `frontier.len() == 2`) → `TemporalUpscale` (`join = false`, `waits = [f0]`) → assert `try_order_single_fence_passthrough` returns `None`, `begin` blit runs and updates `fence_handles[fence]`, `encodeTemporalScale` uses `fence_handles[fence]`, and `end_enc` is STILL skipped (`last == DONT_SAMPLE`)!
3. `metalfx_upscale_keeps_end_blit_when_end_timestamp_present`: execute with trailing timestamp sample → assert `end_enc` blit IS emitted with the sample attachment.
4. `preferred_depth_format_tries_d32s8_first_with_d32_fallback`: assert `preferred_depth_pixel_format(DXGI_FORMAT_R32G8X24_TYPELESS, true) == (WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8, Some(WMT_PIXEL_FORMAT_DEPTH32_FLOAT))` and `preferred_depth_pixel_format(DXGI_FORMAT_R32G8X24_TYPELESS, false) == (WMT_PIXEL_FORMAT_DEPTH32_FLOAT, None)`.

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test -p d3d12 metalfx_upscale`
Expected: FAIL to compile (`try_order_single_fence_passthrough` / `preferred_depth_pixel_format` not found).

- [ ] **Step 4: Implement MetalFX fence fast-path (`order.rs`, `queue.rs`) and direct depth (`device/temporal.rs`)**

1. Add `OrderState::try_order_single_fence_passthrough` in `queue/order.rs`.
2. In `queue.rs:1552-1795`:
   - When `settings().enabled(Flags::UPSCALE_FAST)`:
     - Fast-path A (0 dummy blits): if `first.start_of_encoder_sample_index == DONT_SAMPLE && last.end_of_encoder_sample_index == DONT_SAMPLE`, try `commit.order.try_order_single_fence_passthrough(cur_ref, strict)`. On `Some(wait_idx)`, pass `commit.order.fence_handles[usize::from(wait_idx)]` as `active_fence` to `encodeTemporalScale` / `encodeTemporalDenoisedScale` and skip BOTH `begin` and `end_enc`!
     - Fast-path B (skip `end_enc` when `begin` runs): otherwise call `let fence = commit.order.order(Some(cur_ref), strict);`, emit `begin` updating `commit.order.fence_handles[usize::from(fence)]` directly (instead of `scaler_fence`), pass `commit.order.fence_handles[usize::from(fence)]` to `encodeTemporalScale` / `encodeTemporalDenoisedScale`, and ONLY emit `end_enc` if `last.end_of_encoder_sample_index != DONT_SAMPLE` (waiting on and updating `fence_handles[fence]`).
   - When `!settings().enabled(Flags::UPSCALE_FAST)`: preserve the legacy `begin` + `scaler_fence` + `end_enc` path verbatim.
3. In `device/temporal.rs`:
   - Implement `preferred_depth_pixel_format(dxgi_format, settings().enabled(Flags::UPSCALE_FAST))`.
   - In both `create_temporal_scaler` and `create_temporal_denoised_scaler`: attempt `acquire_temporal_scaler` / `acquire_temporal_denoised_scaler` with `primary_format`; if `None` and `fallback_format` is `Some(fb)`, retry with `depth_format = fb` and store the winning `info` in `TemporalScalerObject`.
   - Only if Step 1's live M5 Pro probe showed MetalFX rejects `Depth32Float_Stencil8`: implement the single-pass GPU depth copy in `dxmt_command.metal` + `list/upscale.rs` targeting the winning format (`R32Float` compute copy or `Depth32Float` fullscreen depth render pass).

- [ ] **Step 5: Verify all `d3d12` tests and audit**

Run: `cargo test -p d3d12 && ./tools/audit.sh`
Expected: PASS (0 failures, 0 audit errors).

---

### Task 9: Full Gate Verification, Host Native Build, Live GPU Sanity Check, and Deploy

**Files:**
- No new source files; builds and deploys host native `dxmt/*.dylib` to `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/`.

- [ ] **Step 1: Run complete DXMTRS static, lint, and unit test gates**

Run (in `/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt`):
1. `./tools/audit.sh`
2. `cargo fmt --all -- --check`
3. `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings`
4. `cargo test -p d3d12`
5. `cargo test -p dxmt-core`
6. `cargo test -p winemetal`
7. `cargo test -p winemetal-unix --features native`

Expected: All 7 commands exit 0 with 0 warnings and 0 failures.

- [ ] **Step 2: Build host native DXMT dylibs (`vm/dxmt-native/build.sh`)**

Run `vm/dxmt-native/build.sh` with the verified env (`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`, `AIRCONV_LLVM=/Users/chad/Documents/MacProton/build/wine-arm64-src/llvm23-arm64-nolto`, `TOOLCHAINS=com.apple.dt.toolchain.Metal.32023.921.5`, `AIRCONV_XCRUN=/usr/bin/xcrun`, `rustc +1.100.0` sysroot bin on `PATH`; retry with `BypassSandbox: true` only for cryptexd MetalToolchain if sandbox blocks).
Expected: All native dylibs (`libwinemetal.dylib`, `libdxgi.dylib`, `libd3d11.dylib`, `libd3d12.dylib`, `libdxmt.dylib` / exact `vm/dxmt-native` outputs) compile cleanly and export `wmt_native_new_compute_pipeline_state` (verify with `nm -gU`).

- [ ] **Step 3: Live M5 Pro GPU sanity check for lossless UAV same-family clears**

Run a quick standalone Metal test on the M5 Pro GPU verifying `setCompressionMode:1` (`WMT_TEXTURE_FLAG_LOSSLESS`) textures of `RGBA8Unorm` (written via `RGBA8Uint` view), `RGB10A2Unorm` (written via `RGB10A2Uint` view), and `RG11B10Float` (written via native `RG11B10Float` float view) read back exact expected pixel values with zero Metal validation errors. If same-family UNORM→UINT shows any corruption under `setCompressionMode:1`, update `clear_uav.rs` to route lossless UNORM clears through the float pipeline too and re-run Steps 1–2.

- [ ] **Step 4: Deploy host native DXMT dylibs and verify runtime integrity**

1. Copy built dylibs into `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/`.
2. Verify `/Users/chad/Library/Application Support/MacNeutron/vm/tools.identity`, `dxmt-translator`, and `/Applications/MacNeutron.app` are completely untouched.
3. Hand off to user to launch SMITE 2 Jungle Practice, inspect the new `PEX_Timeline_*.csv`, and verify `GPUTime < 8.33 ms`, locked `120 fps`, `0` freezes, and clean visuals (with all six `DXMT_D3D12_*` escape hatches ready for instant A/B isolation if needed).

---

## Self-Review Results (Completed)

- **Spec coverage:** Every optimization (Opts 1–6), all 6 escape hatches, all 3 builder-check resolutions (`Arc<QueryValues>` + pending counter, lossless `RG11B10_FLOAT` float clear, standalone resolve `before`/`after` barrier state tracking), and all verification gates map 1-to-1 to Tasks 1–9.
- **Step scan:** Every step specifies exact file paths, function/struct names, concrete test assertions, and exact runnable commands with expected pass/fail outputs; zero placeholders.
- **Type consistency:** `Flags` constants (Task 1), `wmt_native_new_compute_pipeline_state` (Task 2), `unpack_rg11b10_float` / `allow_d3d12_lossless` (Task 3), `has_dispatched_since_barrier` / `compute_memory_barrier` (Task 4), `QueryValues` (Task 5), `dsv_explicit_discard` / `barrier_transitions` (Task 6), `merged_lists` / `alloc_pre_fence` (Task 7), and `try_order_single_fence_passthrough` / `preferred_depth_pixel_format` (Task 8) match consistently across producers and consumers.
- **Review Focus coverage:** All 5 uncovered failure modes are explicitly pinned with dedicated tests in Tasks 3, 4, 6, 7, and 8.
- **Proportion:** Concise signatures and test assertions (~330 lines), proportional to the ~290-line spec.
