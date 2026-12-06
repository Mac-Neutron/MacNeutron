# DXMTRS Wave 3 GPU Optimizations & Deferred Minors Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Shave `>= 2.0 ms` of GPU time on SMITE 2 (UE5.5 D3D12, DLSS/MetalFX, Apple M5 Pro) to lock `120 fps` everywhere with teamfight headroom, fix all deferred Wave 2 minors (`FrameGen` `Depth32Float` fallback, `TemporalDenoisedUpscale` parity, 32-bit `TYPELESS` UAV lossless), upgrade LLVM 23 `airconv` codegen (`AIRCONV_VERSION` `26 -> 27`), and add opt-in `Native16BitShaderOpsSupported` (`DXMT_D3D12_NATIVE_16BIT=1`) with its 16-bit `airconv` fixes.

**Architecture:** Twelve self-contained TDD tasks partitioned into two conflict-free tracks — **Track 1 (Tasks 1–8)**: host runtime/TBDR/MetalFX/`FrameGen`/settings changes in `dxmt-core` and `d3d12`; **Track 2 (Tasks 9–12)**: LLVM 23 `airconv` optimization pipeline, DXIL buffer/fence/fast-math/wave-ballot/16-bit lowering, and `AIRCONV_VERSION` `26 -> 27` cache isolation. Every runtime optimization is gated by a default-ON escape hatch (`NATIVE_16BIT_OPS` is default-OFF opt-in); `airconv` changes are gated by `DXMT_AIRCONV_WAVE3=0` for live A/B bisection.

**Tech Stack:** Rust (`nightly-2026-10-30`, `dxmt-core`, `d3d12`, `winemetal`, `airconv`), Metal 3.2 / MetalFX (`MTL_DEBUG_LAYER=1` probes on M5 Pro), LLVM 23 (`llvm23-arm64-nolto`), Meson (`vm/dxmt-native/build.sh`).

**Spec:** [2026-11-25-dxmtrs-gpu-wave3-design.md](../specs/2026-11-25-dxmtrs-gpu-wave3-design.md)

## Global Constraints

- **No commits or pushes yet**: User requested committing & pushing all changes only after Project 2 (`vm/` Rust port) completes. Omit git commit steps; work directly on the uncommitted tree in `/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt`.
- **Host-only native dylibs**: Do NOT modify `src/nvngx/` or guest VM images; deploy via `vm/dxmt-native/build.sh` to `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/`. Never touch `/Applications/MacNeutron.app`, user saves, or `dxmt-translator-key`.
- **Zero wire ABI breaks**: `src/winemetal/wire` struct layouts and opcodes stay unchanged (only the cache-key mirror `AIRCONV_VERSION: u32 = 27` and its layout assertion update).
- **Repo hygiene**: `./tools/audit.sh` clean (no `pub(crate)`, clean FFI/doc comments), `cargo +nightly-2026-10-30 fmt --all -- --check` clean, `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings` clean.
- **Test invocations** (from `/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt`):
  - `dxmt-core` & `d3d12` (sandboxed): `cargo test -p <crate> --config 'target.aarch64-apple-darwin.rustflags=["-C","link-arg=-Wl,-undefined,dynamic_lookup"]'`
  - `airconv`, `winemetal`, `winemetal --features native`, `clippy` (requires `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`, `TOOLCHAINS=com.apple.dt.toolchain.Metal.32023.921.5`, `AIRCONV_LLVM=/Users/chad/Documents/MacProton/build/wine-arm64-src/llvm23-arm64-nolto`, `AIRCONV_XCRUN=/usr/bin/xcrun`).

## Review Focus

1. **Merged pass DSV pruning (§5.2)**: When render pass 1 does not write depth/stencil (`depth_written = false`) and merged pass 2 writes depth/stencil (or pass 1 clears via `apply_clear`), `DSV_PRUNE` MUST OR flags across all merged passes and keep `STORE` when any merged pass writes or clears. -> Pinned in **Task 3**.
2. **Multi-attachment open-pass `DiscardResource(A)` (§5.5.1)**: Calling `DiscardResource(A)` while an `OMSetRenderTargets(A, B)` pass is open must downgrade only `A`'s `store_action -> DONT_CARE`, preserve `B`'s `STORE`, close the open pass, and reload `B` (`LOAD`) while discarding `A` (`DONT_CARE`) on a subsequent draw without re-calling `OMSetRenderTargets`. -> Pinned in **Task 6**.
3. **Wait-before-signal ordering on `Queue::wait` (§5.6.2)**: Calling `Queue::wait(fence, V)` before `Queue::signal(fence, V)` (where `asked < V`) must keep the conservative `pool.owe` + `inflight.waits` path even when `cpu_pending == 0`, preventing CPU-signal overtaking if the later `Signal` defers to CPU. -> Pinned in **Task 7**.
4. **Loop-carried `ReadWrite` UAV read-after-write (§5.10.1)**: A `TEXTURE_LOAD` appearing before a `TEXTURE_STORE` inside a loop body has a loop-carried RAW dependency through the back-edge; CFG reachability must keep `air.fence_*` inside the loop while removing it for straight-line load-then-store kernels. -> Pinned in **Task 11**.
5. **Control-dependent `SV_Position` in vertex shader fast-math stripping (§5.10.2)**: A float instruction feeding a compare/branch/select/phi that selects `SV_Position` must remain in `position_slice` (keeping `ALLOW_REASSOC | CONTRACT | RECIPROCAL` stripped), while unrelated UV/normal/tangent math retains fast-math flags. -> Pinned in **Task 11**.

---

## Track 1: Runtime, TBDR, MetalFX, FrameGen & Settings (Tasks 1–8)

### Task 1: Wave 3 Settings Flags & Opt-In `Native16BitShaderOpsSupported`

**Files:**
- Modify: `src/dxmt/src/settings.rs`
- Modify: `src/d3d12/src/feature.rs:395-406`
- Test: `src/dxmt/src/settings.rs` (or `settings/tests.rs`), `src/d3d12/src/feature.rs` (`#[cfg(test)]` or `feature/tests.rs`)

**Interfaces:**
- Consumes: `dxmt_core::settings::{Flags, settings}` (`u32` bitflags).
- Produces:
  - `Flags::BARRIER_PRECISE` (env `DXMT_D3D12_BARRIER_PRECISE`, default ON)
  - `Flags::DSV_PRUNE` (env `DXMT_D3D12_DSV_PRUNE`, default ON)
  - `Flags::DISCARD_STORE` (env `DXMT_D3D12_DISCARD_STORE`, default ON)
  - `Flags::NATIVE_16BIT_OPS` (env `DXMT_D3D12_NATIVE_16BIT`, **default OFF — opt-in**)
  - `Options4::native16_bit_shader_ops_supported` reflecting `Flags::NATIVE_16BIT_OPS`.

- [ ] **Step 1: Write failing tests for Wave 3 flags & `Options4`**
  - In `settings` tests: assert `Flags::BARRIER_PRECISE`, `Flags::DSV_PRUNE`, `Flags::DISCARD_STORE` are set by default and cleared by `"0"`, and `Flags::NATIVE_16BIT_OPS` is **unset** by default and set only when `DXMT_D3D12_NATIVE_16BIT="1"`.
  - In `d3d12` `feature` tests: add `options4_reports_native_16bit_only_when_opted_in` asserting `native16_bit_shader_ops_supported == 0` by default and `1` via a pure helper `options4_from_flags(flags: Flags) -> Options4`.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p dxmt-core settings` and `cargo test -p d3d12 options4_reports_native_16bit`
  - Expected: FAIL (missing `Flags` constants / `options4_from_flags`).
- [ ] **Step 3: Implement flags in `src/dxmt/src/settings.rs` and wire `feature.rs:395-406`**
  - Allocate next 4 unused bits on `Flags` (`u32`), register env vars (`DXMT_D3D12_BARRIER_PRECISE`, `DXMT_D3D12_DSV_PRUNE`, `DXMT_D3D12_DISCARD_STORE` default-ON; `DXMT_D3D12_NATIVE_16BIT` default-OFF opt-in).
  - Add pure `options4_from_flags(flags: Flags) -> Options4` in `feature.rs` and call it in `D3D12_FEATURE_D3D12_OPTIONS4` using `settings().flags`.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p dxmt-core` and `cargo test -p d3d12 options4`
  - Expected: PASS.

---

### Task 2: Precise Barrier Classification, Keyed-`Common` Merge Filtering & Scoped Compute Barriers

**Files:**
- Modify: `src/d3d12/src/list/barrier.rs:93-348`
- Modify: `src/d3d12/src/encoder.rs:490-536`
- Modify: `src/d3d12/src/queue/merge.rs:146-215`
- Modify: `src/d3d12/src/queue.rs:1024-1058`
- Test: `src/d3d12/src/list/barrier/tests.rs` (or `src/d3d12/src/queue/merge/tests.rs` / `queue/tests.rs`)

**Interfaces:**
- Consumes: `Flags::BARRIER_PRECISE`, `Flags::CONCURRENT_COMPUTE`, `Allocator::barrier(join, transitioned)`, `Allocator::compute_memory_barrier(scope)`.
- Produces:
  - `list/barrier.rs`: keyed `Common` transitions do not emit `BarrierOpacity::Common` when `!key.is_null()` (and `BARRIER_PRECISE` is ON); `write_ends(before) && after == D3D12_RESOURCE_STATE_COMMON` uses `join = false` + `barrier_scratch.push(key)`; `compute_memory_barrier` uses buffer-vs-texture scope and skips non-compute states; `barrier()` batches `&legacy` in one `resource_barrier` call.
  - `queue/merge.rs`: `MergePlan::crossable` checks keyed `Common` transitions in `barrier_transitions` against `opaque_writes`, `deferred_write(key)`, `writes_key`, and color/depth/stencil attachment texture pointers; `UavBarrier` (`1`) and `Aliasing` (`2`) remain `< BarrierOpacity::ALWAYS` (`3`).
  - `queue.rs`: folded clear unions `f.clear`'s `base.deps` / `base.join` into target render pass ordering instead of unconditionally forcing `strict = true`.

- [ ] **Step 1: Write failing tests**
  - `unrelated_common_transition_does_not_block_render_pass_merge`: two compatible render passes on RT `A` separated by `ResourceBarrier(B: COPY_DEST -> COMMON)` (where `B != A`) merge cleanly when `BARRIER_PRECISE` is on, while `ResourceBarrier(A: RT -> COMMON)` or null-key `COMMON` refuses to merge.
  - `unrelated_aliasing_barrier_still_allows_merge_without_uav_writes`: verify `Aliasing` stays `< BarrierOpacity::ALWAYS`.
  - `write_ends_to_common_records_key_dep_without_global_join`: `ResourceBarrier(A: RENDER_TARGET -> COMMON)` records `(A, at)` in `alloc.transitions` without incrementing `alloc.joins`.
  - `compute_barrier_scopes_buffer_vs_texture_and_skips_rt_to_ps_srv`: inside a concurrent compute encoder, a buffer UAV barrier emits `WMT_BARRIER_SCOPE_BUFFERS` only, a texture UAV barrier emits `WMT_BARRIER_SCOPE_TEXTURES` only, and a pure `RENDER_TARGET -> PIXEL_SHADER_RESOURCE` emits no compute memory barrier.
  - `enhanced_barrier_batches_legacy_into_single_call`: calling `list.Barrier` with 3 texture barriers increments `alloc.barrier_calls()` by `1` (not `3`).
  - `clear_fold_preserves_overlap_when_clear_has_no_join`: folding a `ClearRenderTargetView` into a render pass propagates the clear's own `deps`/`join` instead of forcing `strict = true`.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p d3d12 unrelated_common_transition write_ends_to_common compute_barrier_scopes enhanced_barrier_batches clear_fold_preserves`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 2 changes**
  - In `list/barrier.rs`:
    - When `Flags::BARRIER_PRECISE`: only emit `BarrierOpacity::Common` if `key.is_null()` (keyed `Common` is already recorded in `barrier_transitions`!). Keep `UavBarrier` (`1`) and `Aliasing` (`2`) `< BarrierOpacity::ALWAYS` (`3`).
    - For `write_ends(before) && after == D3D12_RESOURCE_STATE_COMMON` (non-null `key`, non-simultaneous, `!END_ONLY`): push `key` to `list.barrier_scratch` instead of setting `join = true`.
    - Compute `compute_scope: u32`: skip states disjoint from `UNORDERED_ACCESS | NON_PIXEL_SHADER_RESOURCE | COMMON | INDIRECT_ARGUMENT | VERTEX_AND_CONSTANT_BUFFER`; OR `WMT_BARRIER_SCOPE_BUFFERS` for buffers, `WMT_BARRIER_SCOPE_TEXTURES` for textures, or both for null/global barriers; only call `alloc.compute_memory_barrier(compute_scope)` when `compute_scope != 0`.
    - In `barrier()` (`line 324`): replace the per-element loop with a single `resource_barrier(this, u32::try_from(legacy.len()).unwrap_or(0), legacy.as_ptr().cast())` call when `!legacy.is_empty()`.
  - In `queue/merge.rs`:
    - Add helper `binds_attachment(base: &RenderEncoderData, next: &RenderEncoderData, key: *const c_void) -> bool` checking all 8 `colors`, `depth`, and `stencil` attachment `tex_ptr`s (and resolve attachments) on `base` and `next` (plus `self.merged`).
    - In `MergePlan::crossable`: check keyed `Common` transitions (`before == COMMON || after == COMMON` in `barrier_transitions`) against `opaque_writes || self.deferred_write(key) || self.writes_key(...) || binds_attachment(...)`, returning `BarrierOpacity::Common as i32` on match.
  - In `queue.rs:1031-1041`:
    - Instead of `if folded { strict = true; }`, track `folded_join: bool` and `folded_deps: SmallVec/Vec<u32>` from each folded `f.clear`'s `base` (when `BARRIER_PRECISE` is enabled; fall back to `strict = true` only if `folded_join` or `!BARRIER_PRECISE`), and union `folded_deps` into `commit.order.waits` (excluding intra-merge self-deps) after `commit.order.order(...)`.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p d3d12`
  - Expected: ALL `d3d12` tests PASS.

---

### Task 3: PSO-Tracked Unused Stencil & Non-Writing Depth TBDR Pruning (`DSV_PRUNE`)

**Files:**
- Modify: `src/d3d12/src/pipeline/graphics.rs` (store precomputed depth/stencil access booleans on `Graphics`)
- Modify: `src/d3d12/src/encoder.rs` (add `depth_read`, `depth_written`, `stencil_read`, `stencil_written`, `suspending_or_resuming` on `RenderEncoderData`)
- Modify: `src/d3d12/src/list/draw.rs` (OR PSO flags in `pre_draw`; mark conservative all-true on `ExecuteBundle` / ICB `ExecuteIndirect`)
- Modify: `src/d3d12/src/list/state.rs` & `src/d3d12/src/list/clear.rs` (set `suspending_or_resuming` on `BeginRenderPass` suspending/resuming flags; mark `depth_written`/`stencil_written` on `ClearDepthStencilView` deferred clears)
- Modify: `src/d3d12/src/queue.rs` (apply `prune_dsv_actions` after `apply_clear` + `plan_merge`, OR-ing flags across `base` + `commit.merge.merged`)
- Test: `src/d3d12/src/queue/tests.rs`

**Interfaces:**
- Consumes: `Flags::DISCARD_LOAD_STORE`, `Flags::DSV_PRUNE`.
- Produces:
  - `Graphics::{depth_reads, depth_writes, stencil_reads, stencil_writes}: bool`
  - `RenderEncoderData::{depth_read, depth_written, stencil_read, stencil_written, suspending_or_resuming}: bool`
  - `pub fn prune_dsv_actions(info: &mut WMTRenderPassInfo, depth_read: bool, depth_written: bool, stencil_read: bool, stencil_written: bool, suspending_or_resuming: bool, allow_prune: bool)` in `queue.rs`.

- [ ] **Step 1: Write failing tests (including Review Focus #1)**
  - `dsv_prune_drops_unused_stencil_load_and_store_on_depth_only_pass`: `depth_read = true, depth_written = true, stencil_read = false, stencil_written = false` -> depth keeps `LOAD`/`STORE`, stencil becomes `DONT_CARE`/`DONT_CARE`.
  - `dsv_prune_drops_depth_store_when_read_only_in_practice`: `depth_read = true, depth_written = false` -> depth keeps `LOAD`, `store_action` becomes `DONT_CARE`.
  - `dsv_prune_keeps_clear_and_resolve_and_suspending`: `load_action == CLEAR` keeps `STORE`; `store_action == STORE_AND_MULTISAMPLE_RESOLVE` untouched; `suspending_or_resuming == true` untouched.
  - `dsv_prune_merged_pass_ors_write_flags_from_second_pass` (**Review Focus #1**): pass 1 has `depth_written = false, stencil_written = false`, merged pass 2 has `depth_written = true, stencil_read = true` -> combined `depth_written = true` keeps depth `STORE` and `stencil_read = true` keeps stencil `LOAD` (while stencil `store_action` becomes `DONT_CARE`).
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p d3d12 dsv_prune_`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 3**
  - On `Graphics` PSO creation (`pipeline/graphics.rs`): compute from `DepthStencilDesc`:
    - `depth_reads = ds.depth_enable != 0`
    - `depth_writes = ds.depth_enable != 0 && ds.depth_write_mask != 0`
    - `stencil_reads = ds.stencil_enable != 0`
    - `stencil_writes = ds.stencil_enable != 0 && ds.stencil_write_mask != 0 && (front/back fail/depth_fail/pass != D3D12_STENCIL_OP_KEEP)`
  - Add the 5 `bool` fields to `RenderEncoderData` (default `false` in `List::empty_render_pass()`).
  - Update in `pre_draw` (`list/draw.rs`), `begin_render_pass` (`list/clear.rs`: set `suspending_or_resuming` when `(flags & (SUSPENDING | RESUMING)) != 0`), `execute_bundle` / ICB `execute_indirect` (set all 4 read/write flags `true` conservatively).
  - In `queue.rs` after `apply_clear` and `plan_merge`: aggregate `(depth_read, depth_written, stencil_read, stencil_written, suspending_or_resuming)` across `data` and every `Render` pass in `commit.merge.merged`, then call `prune_dsv_actions(&mut render_pass_info, ..., allow_prune)` where `allow_prune = settings().flags.contains(Flags::DISCARD_LOAD_STORE) && settings().enabled(Flags::DSV_PRUNE)`.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p d3d12`
  - Expected: PASS.

---

### Task 4: MetalFX Zero-Copy `motion`/`depth` Views, Denoised Parity & Dummy Blit Reduction

**Files:**
- Modify: `src/d3d12/src/list/upscale.rs:131-147, 337-352, 542-543, 859-874, 1113-1114`
- Modify: `src/d3d12/src/device/temporal.rs:604-613`
- Modify: `src/d3d12/src/queue.rs:1697-1780`
- Test: `src/d3d12/src/list/upscale/tests.rs` (or `list/upscale.rs` tests) and `src/d3d12/src/queue/tests.rs`

**Interfaces:**
- Consumes: `Flags::UPSCALE_FAST`, `WMT_TEXTURE_USAGE_PIXEL_FORMAT_VIEW`, `OrderState::try_order_single_fence_passthrough`.
- Produces:
  - `can_view_directly(t: &Texture, format: u32) -> bool` requiring `(t.info().usage() & WMT_TEXTURE_USAGE_SHADER_READ) != 0 && (t.info().pixel_format == format || (same_layout(t, format) && (t.info().usage() & WMT_TEXTURE_USAGE_PIXEL_FORMAT_VIEW) != 0))`.
  - Zero-copy `check_view_use_format` for `motion` and `depth` in BOTH `TemporalUpscale` and `TemporalDenoisedUpscale`.
  - `queue.rs`: skips `begin` dummy blit whenever `upscale_fast && first.start_of_encoder_sample_index == DONT_SAMPLE` and `try_order_single_fence_passthrough` succeeds, even when `last.end_of_encoder_sample_index != DONT_SAMPLE` (emitting only the trailing `end` timestamp blit!).

- [ ] **Step 1: Write failing tests**
  - `can_view_directly_allows_typeless_rg16_motion_with_pixel_format_view_and_rejects_without`: `RG16Uint` texture with `SHADER_READ | PIXEL_FORMAT_VIEW` -> `can_view_directly(_, RG16Float) == true`; without `PIXEL_FORMAT_VIEW` -> `false`; `Depth32Float_Stencil8` vs `Depth32Float` -> `false` (no invalid depth view!).
  - `upscale_skips_begin_blit_even_when_end_timestamp_requested`: verify helper/branch decision skips `begin` blit and emits only `end_opt = Some(...)` when `first == DONT_SAMPLE && last != DONT_SAMPLE` and passthrough succeeds.
  - `preferred_depth_pixel_format_keeps_r32_typeless_as_depth32_float`: pins builder-check ruling #1 (`DXGI_FORMAT_R32_TYPELESS` -> `(WMT_PIXEL_FORMAT_DEPTH32_FLOAT, None)`).
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p d3d12 can_view_directly upscale_skips_begin_blit preferred_depth_pixel_format`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 4**
  - Tighten `can_view_directly` in `list/upscale.rs` to check `WMT_TEXTURE_USAGE_PIXEL_FORMAT_VIEW` when `t.info().pixel_format != format`.
  - Switch `depth_scratch` / `motion_scratch` checks and `TemporalUpscaleEncoderData` + `TemporalDenoisedUpscaleEncoderData` view creation from `readable` / `full_view()` to `can_view_directly` / `check_view_use_format`.
  - In `device/temporal.rs:607`: set `input_content_properties_enabled: u8::from(!(d.input_content_min_scale > 0.0 && d.input_content_min_scale == d.input_content_max_scale))` (keeps `1` for `nvngx` which passes `0.0`).
  - In `queue.rs:1698-1780`: allow `passthrough_fence` whenever `upscale_fast && first.start_of_encoder_sample_index == DONT_SAMPLE`; if passthrough returns `Some(reuse_idx)` and `last.end_of_encoder_sample_index != DONT_SAMPLE`, skip `begin` blit, pass `active_fence = fence_handles[reuse_idx]`, and set `end_blit_info = Some((active_fence, commit.order.scratch_fill(mtl_device)))` so the trailing timestamp still records on `end`!
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p d3d12`
  - Expected: PASS.

---

### Task 5: 32-Bit `TYPELESS` UAV Apple Silicon Lossless Compression

**Files:**
- Modify: `src/d3d12/src/resource.rs:1079-1104`
- Modify (if needed): `src/d3d12/src/resource/texture/golden/info.txt`
- Test: `src/d3d12/src/resource/tests.rs` (or `resource.rs` tests)

**Interfaces:**
- Consumes: `Flags::UAV_LOSSLESS`, `castable_formats_disable_lossless`, `format_family`.
- Produces: `allow_d3d12_lossless` returning `true` for 32-bit `TYPELESS` UAVs (`R8G8B8A8_TYPELESS`, `B8G8R8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS`) under `Compression::Default` + `uav_lossless == true` when `castable_formats` stays in-family, while continuing to exclude `RGB9E5_FLOAT` and cross-family casts.

- [ ] **Step 1: Write failing tests**
  - `typeless_32bit_uav_allows_lossless_when_in_family`: assert `allow_d3d12_lossless(Compression::Default, true, ...)` returns `true` for `R8G8B8A8_TYPELESS`, `B8G8R8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS` with empty or in-family `castable_formats`, `false` when `uav_lossless == false`, `false` when `castable_formats` includes `DXGI_FORMAT_R32_UINT` (cross-family), and `false` for `RGB9E5_FLOAT`.
- [ ] **Step 2: Run test to verify RED**
  - Run: `cargo test -p d3d12 typeless_32bit_uav_allows_lossless`
  - Expected: FAIL.
- [ ] **Step 3: Update `allow_d3d12_lossless` in `src/d3d12/src/resource.rs:1084-1103`**
  - Remove `(dxgi_flags & MTL_DXGI_FORMAT_TYPELESS) == 0` guard (or explicitly check `matches!(dxgi_format, R8G8B8A8_TYPELESS | B8G8R8A8_TYPELESS | R10G10B10A2_TYPELESS | R16G16_TYPELESS)` alongside `(dxgi_flags & MTL_DXGI_FORMAT_TYPELESS) == 0`) while keeping `castable_formats_disable_lossless` and `pixel_format != WMT_PIXEL_FORMAT_RGB9E5_FLOAT`.
  - Update any affected entries in `src/d3d12/src/resource/texture/golden/info.txt` if golden tests include a 32-bit `TYPELESS` UAV.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p d3d12`
  - Expected: PASS.

---

### Task 6: `DiscardResource` Store-Side Discard & Transition-Safe Load Discard (`DISCARD_STORE`)

**Files:**
- Modify: `src/d3d12/src/list.rs` (add `is_uav: bool` to `DiscardedSubresource`)
- Modify: `src/d3d12/src/list/clear.rs:563-658`
- Modify: `src/d3d12/src/list/barrier.rs:201-299`
- Modify: `src/d3d12/src/list/draw.rs:735-745, 1020-1030`
- Test: `src/d3d12/src/list/clear/tests.rs`

**Interfaces:**
- Consumes: `Flags::DISCARD_LOAD_STORE`, `Flags::DISCARD_STORE`, `RenderEncoderData::suspending_or_resuming` (Task 3).
- Produces:
  - `DiscardedSubresource { tex_ptr, mip, slice, plane, all, is_uav }`.
  - `discard_resource`: skips inside `BeginRenderPass` (`list.inside_render_pass`); outside `BeginRenderPass`, downgrades plain `WMT_STORE_ACTION_STORE -> DONT_CARE` on matching attachment(s) of either open `alloc.encoder_current` (then closes it via `alloc.invalidate_current_pass()`) or closed `alloc.encoder_last` (when `encoder_current.is_null()`), and records into `list.discarded_resources`.
  - `list/barrier.rs` & `list/draw.rs`: `TRANSITION` barriers (and enhanced texture barriers) preserve `list.discarded_resources`; keyed `UAV` / `ALIASING` barriers only remove matching key(s); null `UAV` barriers and compute `Dispatch` / UAV `Draw` only remove entries with `is_uav == true`.

- [ ] **Step 1: Write failing tests (including Review Focus #2)**
  - `discard_resource_survives_transition_barrier_to_render_target`: `DiscardResource(RT)` -> `ResourceBarrier(RT: SRV -> RENDER_TARGET)` -> `OMSetRenderTargets(RT)` -> `Draw` yields `load_action == WMT_LOAD_ACTION_DONT_CARE`.
  - `discard_resource_survives_unrelated_compute_dispatch_and_uav_barrier`: non-UAV `RT` stays in `discarded_resources` across compute `Dispatch` and null `UAV` barrier, while a UAV-flagged texture (`is_uav == true`) IS purged.
  - `discard_resource_downgrades_open_multi_rt_pass_and_preserves_other_rt` (**Review Focus #2**): `OMSetRenderTargets(A, B)` -> `Draw1` -> `DiscardResource(A)` -> `Draw2` (without re-calling `OMSetRenderTargets`) produces pass 1 with `A.store_action == DONT_CARE, B.store_action == STORE`, and pass 2 with `A.load_action == DONT_CARE, B.load_action == LOAD`.
  - `discard_resource_downgrades_closed_encoder_last_store_to_dont_care`: `OMSetRenderTargets(A)` -> `Draw` -> `OMSetRenderTargets(B)` -> `DiscardResource(A)` downgrades `A`'s store on pass 1 to `DONT_CARE` without touching `RESOLVE` attachments.
  - Update `list/clear/tests.rs:501-533` to test `list.inside_render_pass = true` skipping discard on bound attachment (D3D12 `BeginRenderPass` rule).
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p d3d12 discard_resource_`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 6**
  - Add `is_uav: bool` (`(res.desc_scoped().flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) != 0`) to `DiscardedSubresource`.
  - Add helper `downgrade_render_pass_stores(render: &mut RenderEncoderData, tex_ptr: *const c_void, region: Option<&DiscardRegion>, res: &Resource)` that only downgrades plain `WMT_STORE_ACTION_STORE -> WMT_STORE_ACTION_DONT_CARE` (never `RESOLVE`, never `suspending_or_resuming`) for matching attachments.
  - In `discard_resource`: handle `Flags::DISCARD_STORE` for both Case A (open `OMSetRenderTargets` `encoder_current` when `!list.inside_render_pass`) and Case B (`encoder_current.is_null()` && `encoder_last` is `Render`).
  - In `list/barrier.rs`: when `Flags::DISCARD_STORE`, stop removing on `TRANSITION` barriers and enhanced pure-transition texture barriers; scope `UAV`/`ALIASING` removals by key / `is_uav`.
  - In `list/draw.rs:739, 1024`: when `Flags::DISCARD_STORE`, `list.discarded_resources.retain(|d| !d.is_uav)` instead of `.clear()`.
  - Audit copy/clear/resolve paths (`list/copy.rs`, `list/clear.rs`) to confirm destination writes already purge `discarded_resources` via `alloc.writes(dst_key)` / `alloc.discard_purges` (add explicit purge if any copy path bypasses `alloc.writes`).
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p d3d12`
  - Expected: PASS.

---

### Task 7: Fix Sticky `custom_resolves`, Race-Free `Queue::wait` GPU Fence Signaling & `ClearUav` Polish

**Files:**
- Modify: `src/d3d12/src/fence.rs` (add `cpu_pending: AtomicU32` and `asked: AtomicU64` accessors on `Fence` — verify existing `asked` tracking!)
- Modify: `src/d3d12/src/queue.rs:507-525, 804-816, 2012-2078` + `Pool::retire`
- Modify: `src/dxmt/dxmt_command.metal:32-170` (`access::write` on `clear_texture_*`)
- Modify: `src/dxmt/src/library/clear_uav.rs:38-42, 277-281` (`8x8x1` for 2D/2DArray/3D)
- Modify: `src/d3d12/src/allocator.rs:1154-1180` (`tgsize_is_multiple_of_sgwidth = 1`, `immutable_buffers = 1`, concurrent encoder reuse for back-to-back clears)
- Test: `src/d3d12/src/queue/tests.rs`, `src/dxmt/src/library/clear_uav.rs`

**Interfaces:**
- Consumes: `Flags::GPU_FENCE_SIGNAL`, `Flags::CONCURRENT_COMPUTE`.
- Produces:
  - `Fence::{add_cpu_pending, finish_cpu_pending, cpu_pending, asked_value}` (with Release/Acquire ordering: `add_cpu_pending` before `asked` update, `asked_value` Acquire before `cpu_pending` Acquire).
  - `Pool::custom_resolves: AtomicU32` replacing sticky `CommitState::custom_resolves: bool`.
  - `ClearUav` 2D/2DArray/3D threadgroup `8x8x1`, `access::write`, PSO `tgsize_is_multiple_of_sgwidth = 1`, `immutable_buffers = 1`, and concurrent compute encoder reuse in `allocator.rs`.

- [ ] **Step 1: Write failing tests (including Review Focus #3)**
  - `custom_resolves_counter_clears_after_retire`: after an inflight with `custom_resolves = true` retires, `pool.custom_resolves == 0` so subsequent deferred signals do not set `hold = true`.
  - `queue_wait_skips_cpu_owe_when_signal_already_gpu_direct`: after GPU-direct `signal(F, 1)` (`asked >= 1`, `cpu_pending == 0`), `wait(F, 1)` does not increment `pool.cpu_work`.
  - `queue_wait_before_signal_keeps_conservative_cpu_owe` (**Review Focus #3**): `wait(F, 2)` when `asked == 1 < 2` and `cpu_pending == 0` STILL calls `pool.owe` and pushes `(shared, 2)` into `inflight.waits`.
  - `queue_wait_keeps_cpu_owe_when_signal_has_cpu_pending`: when `cpu_pending > 0`, `wait(F, 1)` calls `pool.owe` and pushes `(shared, 1)` into `inflight.waits`.
  - `clear_uav_2d_uses_8x8x1_threadgroup_and_batches_in_concurrent_compute`: verify 2D/3D threadgroup is `(8, 8, 1)` (1D/buffer remains `(32, 1, 1)`) and two back-to-back `ClearUnorderedAccessView*` on distinct textures reuse one compute encoder under `CONCURRENT_COMPUTE`.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p dxmt-core clear_uav` and `cargo test -p d3d12 custom_resolves_counter queue_wait_ clear_uav_2d`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 7**
  - Replace sticky `commit.custom_resolves: bool` with `pool.custom_resolves: AtomicU32` + `inflight.has_custom_resolves: bool` (decremented on retire).
  - Add `cpu_pending: AtomicU32` + `asked_value()` (Acquire) to `Fence`; in `Queue::signal`: if `owes`, increment `cpu_pending` before `ask(value)` makes `value` visible (or record `asked` after `cpu_pending` bump; decrement in `Pool::retire` after signaling `generation.shared`). In `Queue::wait`: skip `self.pool.owe` + `inflight.waits.push` ONLY when `Flags::GPU_FENCE_SIGNAL` && `fence.fence.asked_value() >= value` && `fence.fence.cpu_pending() == 0`.
  - Update `dxmt_command.metal` (`access::write`), `clear_uav.rs` (`8x8x1` for 2D/2DArray/3D), and `allocator.rs` (`tgsize_is_multiple_of_sgwidth = 1`, `immutable_buffers = 1`, reuse active `EncoderType::Compute` under `CONCURRENT_COMPUTE`, emitting `compute_memory_barrier` if target was already written in the same encoder).
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p dxmt-core` and `cargo test -p d3d12`
  - Expected: PASS.

---

### Task 8: Deferred Wave 2 Minor — `FrameGen` `Depth32Float` Fallback

**Files:**
- Modify: `src/dxmt/src/presenter/framegen.rs:880-1235`
- Test: `src/dxmt/src/presenter/framegen.rs` (`#[cfg(test)]` / `framegen/tests.rs`)

**Interfaces:**
- Consumes: `WMT_PIXEL_FORMAT_DEPTH32_FLOAT`, `WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8`, `WMT_PIXEL_FORMAT_R32_FLOAT`, `WMT_BLIT_OPTION_DEPTH_FROM_DEPTH_STENCIL`.
- Produces:
  - `Backend::new_depth_scratch(device, width, height) -> Option<(Obj, Obj)>` (returns `(Depth32Float texture, staging buffer)`).
  - `Backend::copy_depth_to_d32f(blit, src, src_fmt, staging, dst, src_x, src_y, w, h)`.
  - `FrameGen` retries `new_frame_interpolator` with `info.depth_format = WMT_PIXEL_FORMAT_DEPTH32_FLOAT` when `depth_fmt` is `Depth32Float_Stencil8` or `R32Float` and the initial creation fails, caching the scratch texture/buffer and copying inside the existing `begin` blit encoder with zero overhead when the primary format succeeds.

- [ ] **Step 1: Write failing unit tests with mock `Backend`**
  - `framegen_falls_back_to_depth32_float_when_interpolator_rejects_depth32_stencil8`: mock `Backend` returns `None` for `Depth32Float_Stencil8` and `Some` for `Depth32Float`; assert `FrameGen::present_with` succeeds (`true`), `self.failed == false`, `new_depth_scratch` called once and cached across subsequent frames, `copy_depth_to_d32f` called inside `begin` blit encoder before `blit_update_fence`, and `encode_interpolate` receives the `Depth32Float` scratch texture with `depth_content_offset == (0, 0)`.
  - `framegen_does_not_allocate_depth_scratch_when_primary_format_succeeds`: mock accepts `Depth32Float_Stencil8` -> zero scratch allocations, zero depth copies.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p dxmt-core framegen_falls_back_to_depth32`
  - Expected: FAIL.
- [ ] **Step 3: Implement `FrameGen` `Depth32Float` fallback in `src/dxmt/src/presenter/framegen.rs`**
  - Add `depth_fallback: bool`, `depth_scratch: Option<(Obj, Obj, u32, u32)>` fields to `FrameGen` (cleared in `drain()`).
  - Implement `new_depth_scratch` & `copy_depth_to_d32f` on `Backend` (`ProdBackend` uses `WMT_BLIT_COMMAND_COPY_FROM_TEXTURE_TO_BUFFER` with `WMT_BLIT_OPTION_DEPTH_FROM_DEPTH_STENCIL` for `Depth32Float_Stencil8` or `0` for `R32Float`, followed by `WMT_BLIT_COMMAND_COPY_FROM_BUFFER_TO_TEXTURE`).
  - In `present_with`: if `made.is_none()` (after UI format retry) and `matches!(info.depth_format, WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8 | WMT_PIXEL_FORMAT_R32_FLOAT)`, retry with `info.depth_format = WMT_PIXEL_FORMAT_DEPTH32_FLOAT` (logging once via `DEPTH_FORMAT_WARNED: AtomicBool`), set `self.depth_fallback = true`, copy into cached scratch inside `begin` blit encoder, and zero `interp_props.depth_content_offset_{x,y}` while passing `&scratch_tex` to `encode_interpolate`.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p dxmt-core`
  - Expected: PASS.

---

## Track 2: LLVM 23 `airconv` Codegen, 16-Bit Fixes & `AIRCONV_VERSION = 27` (Tasks 9–12)

*(Zero overlapping files with Track 1 — can execute concurrently with Track 1!)*

### Task 9: `AIRCONV_VERSION` `26 -> 27`, `DXMT_AIRCONV_WAVE3` Escape Hatch & LLVM 23 Pass Pipeline Upgrade

**Files:**
- Modify: `src/airconv/airconv_public.h:8`
- Modify: `src/winemetal/sys/src/sm50.rs:19`
- Modify: `src/winemetal/wire/src/lib.rs:104`
- Modify: `src/winemetal/wire/src/layouts.rs:7429`
- Modify: `src/d3d12/src/shader_cache.rs:414-419` (include `DXMT_AIRCONV_WAVE3` in cache key tag when set to `"0"`, matching `DXMT_DXIL_BOUNDS`)
- Modify: `src/airconv/src/module.rs:28-48` (add `wave3_opt_enabled()` and `PIPELINE_WAVE3`)
- Test: `src/airconv/src/module.rs` (`#[cfg(test)]`), `src/winemetal/wire/src/layouts.rs`

**Interfaces:**
- Produces:
  - `AIRCONV_VERSION == 27` everywhere.
  - `pub fn wave3_opt_enabled() -> bool` in `airconv::module` (`DXMT_AIRCONV_WAVE3 != "0"`, cached in `LazyLock<bool>`).
  - `PIPELINE_WAVE3` adding `instcombine<max-iterations=2;no-verify-fixpoint>,gvn,loop-mssa(licm<allowspeculation>),instcombine<max-iterations=1;no-verify-fixpoint>,adce` before `simplifycfg` + `air::Lower16BitTexReadPass,air::SimdgroupImplicitMemBarrierPass` (omitting `slp-vectorizer`).

- [ ] **Step 1: Write failing test**
  - In `airconv` tests: `pipeline_wave3_parses_and_hoists_loop_invariant_load`: build an LLVM IR module with a loop loading an invariant `constant`/immutable value inside the loop body, run `optimize(&module)` with `PIPELINE_WAVE3`, assert `optimize` returns `Ok(())` AND the invariant load is hoisted out of the loop body into the preheader!
- [ ] **Step 2: Run test to verify RED**
  - Run: `cargo test -p airconv pipeline_wave3_parses`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 9**
  - Bump `AIRCONV_VERSION` `26 -> 27` in `airconv_public.h`, `winemetal/sys/src/sm50.rs`, `winemetal/wire/src/lib.rs`, `winemetal/wire/src/layouts.rs`.
  - In `src/d3d12/src/shader_cache.rs`: append `";w3=0"` to `bounds_env()` when `DXMT_AIRCONV_WAVE3 == "0"` so toggling `DXMT_AIRCONV_WAVE3=0` cleanly separates disk cache entries from default Wave 3 AIR.
  - In `src/airconv/src/module.rs`: add `pub fn wave3_opt_enabled() -> bool` and `PIPELINE_WAVE3`; select `PIPELINE_WAVE3` when `wave3_opt_enabled()` else legacy `PIPELINE`.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p airconv pipeline_wave3` and `cargo test -p winemetal`
  - Expected: PASS.

---

### Task 10: DXIL `buffer_store` Unified Bounds, Aligned `RawBufferLoad`/`Store` Vectorization & Root-Descriptor Bounds Skip

**Files:**
- Modify: `src/airconv/src/dxil/lower_resources.rs:124-149, 250-398`
- Test: `src/airconv/src/dxil/` unit tests

**Interfaces:**
- Consumes: `crate::module::wave3_opt_enabled()`.
- Produces:
  - `access_pointer`: skips `in_bounds` + `select` when `metadata.const_u64() == Some(0xffff_ffff)` (root descriptor) and `wave3_opt_enabled()`.
  - `buffer_load` / `buffer_store`: accept `alignment: u32` (`arg(5)` on `RAW_BUFFER_LOAD`, `arg(9)` on `RAW_BUFFER_STORE`, `size` on `BUFFER_LOAD`/`BUFFER_STORE`); unify `buffer_store` to 1 bounds check via `access_pointer`; vectorize `mask == 0b1111` (`<4 x elem>`) and `mask == 0b0011` (`<2 x elem>`) via `b.aligned_load`/`b.aligned_store` when `wave3_opt_enabled() && !bounds::per_component() && !buffer.global_coherent && alignment >= size && primitive_bits(tcx, elem) <= 32`; also apply `b.aligned_load`/`b.aligned_store` with `alignment.clamp(1, size)` on the scalar raw-buffer path for packed 16-bit+32-bit safety.

- [ ] **Step 1: Write failing tests**
  - `root_descriptor_buffer_access_skips_in_bounds_check`: verify AIR IR for a root-SRV/UAV `rawBufferLoad`/`rawBufferStore` emits zero `icmp`/`select(..., null)` bounds checks.
  - `buffer_store_emits_single_bounds_check_and_vector_store`: verify 4-component `rawBufferStore.f32(..., mask=0xf, align=4)` emits 1 `in_bounds` check and 1 `store <4 x float> ..., align 4` (not 4 scalar stores / 4 bounds checks); verify 2-component `mask=0x3` emits 1 `store <2 x float> ..., align 4`; verify non-contiguous `mask=0b1010` or `global_coherent` falls back to scalar with 1 bounds check.
  - `raw_buffer_load_emits_vector_load_at_align_4`: verify 4-component `rawBufferLoad.f32(..., mask=0xf, align=4)` emits 1 `load <4 x float> ..., align 4`.
  - `raw_buffer_load_respects_packed_align_2_on_scalar_path`: verify `rawBufferLoad.f32(..., mask=0x1, align=2)` emits `load float ..., align 2`.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p airconv root_descriptor_buffer_access buffer_store_emits raw_buffer_load_`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 10 in `src/airconv/src/dxil/lower_resources.rs`**
  - Update `access_pointer` to skip bounds when `wave3_opt_enabled() && metadata.const_u64() == Some(0xffff_ffff)`.
  - Update `buffer_load` and `buffer_store` signatures to take `alignment: u32`, unify `buffer_store` bounds check to mirror `buffer_load`, add `<4 x elem>` / `<2 x elem>` vectorized `aligned_load`/`aligned_store` path (with `align = alignment.max(1)`), and use `aligned_load`/`aligned_store(..., alignment.clamp(1, size))` on scalar non-coherent accesses.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p airconv`
  - Expected: PASS.

---

### Task 11: CFG-Reachability `ReadWrite` UAV Fences, `SV_Position`-Only VS Fast-Math & PS Wave Ballot Deduplication

**Files:**
- Modify: `src/airconv/src/dxil/initialize.rs` or `src/airconv/src/dxil/lower.rs` (CFG UAV write-reachability analysis)
- Modify: `src/airconv/src/dxil/lower_resources.rs:417-420, 610-613`
- Modify: `src/airconv/src/dxil/converter.rs:1248-1279` (`SV_Position` backward slice)
- Modify: `src/airconv/src/dxil/lower.rs:726-780, 1182-1196` (deduplicate PS wave ballots)
- Test: `src/airconv/src/dxil/` unit tests

**Interfaces:**
- Consumes: `crate::module::wave3_opt_enabled()`.
- Produces:
  - Per-call `uav_load_needs_fence(call: Val<'cx>) -> bool` using CFG BFS reachability from UAV writes/atomics (conservative on dynamic indexing and loop back-edges).
  - `position_fast_math_slice(func, pos_output_ids) -> FxHashSet<sys::ValueRef>` in `converter.rs` (used for `VERTEX` shaders when `wave3_opt_enabled()`).
  - `participates_and_lanes()` in `lower.rs` reusing `participates` and `live_ballot` to eliminate redundant `air.simd_ballot.i64` calls.

- [ ] **Step 1: Write failing tests (including Review Focus #4 and #5)**
  - `rw_uav_straight_line_load_before_store_omits_texture_fence`: compute shader reading a `RWTexture2D` twice then writing once emits **0** `air.fence_texture_*` calls.
  - `rw_uav_loop_carried_load_before_store_keeps_texture_fence` (**Review Focus #4**): compute shader with `TEXTURE_LOAD` followed by `TEXTURE_STORE` inside a loop emits `air.fence_texture_*` before the load because the back-edge makes the store reach the load!
  - `rw_uav_load_after_store_in_same_block_keeps_texture_fence`: `TEXTURE_STORE` -> `TEXTURE_LOAD` in the same block emits `air.fence_texture_*`.
  - `vs_fast_math_strips_position_slice_and_keeps_uv_fma`: vertex shader computing `SV_Position` (including a control-dependent `fcmp`/`select`/`phi` branch -> **Review Focus #5**) AND unrelated `TEXCOORD0` float math strips `ALLOW_CONTRACT`/`REASSOC`/`RECIPROCAL` on the `SV_Position` slice (and its branch condition!) while keeping `ALLOW_CONTRACT`/`RECIPROCAL` on `TEXCOORD0` math!
  - `ps_wave_active_all_equal_emits_single_participates_ballot`: verify `WAVE_ACTIVE_ALL_EQUAL` in a pixel shader without `[WaveOpsIncludeHelperLanes]` reduces redundant `air.simd_ballot.i64` calls.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p airconv rw_uav_ vs_fast_math_strips ps_wave_active_all_equal`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 11**
  - **UAV fence reachability**: Pre-scan the DXIL entry function before lowering: collect for each basic block the set of UAV resource IDs written (`TEXTURE_STORE`, typed `BUFFER_STORE`, `ATOMIC_BIN_OP`, `ATOMIC_COMPARE_EXCHANGE`; mark `any_uav = true` if a handle cannot be statically resolved to a single UAV resource ID) and track per-instruction order within blocks. Run BFS over CFG successors from every write block to compute which UAV writes can reach the entry of each block. For each `TEXTURE_LOAD` / `TYPED_BUFFER_LOAD` on a `ReadWrite` UAV: need fence iff its UAV ID (or `any_uav`) reaches block entry OR was written earlier in the same block.
  - **`SV_Position`-only VS fast-math**: In `converter.rs`, for `shader_kind::VERTEX` when `wave3_opt_enabled()`, identify the `SV_Position` output element ID(s) from the DXIL output signature, seed a worklist with all `dx.op.storeOutput` calls targeting `SV_Position`, walk backward across instruction operands, `phi` incoming values + incoming block terminators (control dependencies), `select` conditions, and `load`s from local `alloca`s (following all `store`s into that `alloca` — and conservatively include block terminators of any non-dominating predecessor of `phi`/branch-guarded `store`!). Strip `ALLOW_REASSOC | ALLOW_CONTRACT | ALLOW_RECIPROCAL` only on instructions in `position_slice` (always stripping `NO_NANS | NO_INFS` everywhere and setting compares to `FastMath::NONE`).
  - **PS wave ballot dedup**: In `lower.rs`, add `participates_and_lanes()` returning `(participates, live_ballot, none)` so `WAVE_ACTIVE_ALL_EQUAL` computes `participates` once (not twice) and `wave_lanes` reuses `live_ballot` when `!none` via `select(none, simd_ballot(true), live_ballot)` (and avoids computing `participates` twice when an op needs both `participates` and `wave_lanes`).
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p airconv`
  - Expected: PASS.

---

### Task 12: Fix `airconv` 16-Bit Bugs (`create_is_nan` on `half`, Signed `i16` UAV Store `sext`)

**Files:**
- Modify: `src/airconv/src/air/builder.rs:1555-1570`
- Modify: `src/airconv/src/dxil/lower_resources.rs:445-465, 622-640`
- Test: `src/airconv/src/air/` and `src/airconv/src/dxil/` unit tests

**Interfaces:**
- Consumes: `TyKind::Half`, `SampleType::Int`.
- Produces:
  - `AirBuilder::create_is_nan` supporting both `f32`/`<N x f32>` (`i32`, `0x7fff_ffff`, `0x7f80_0000`) and `half`/`<N x half>` (`i16`, `0x7fff`, `0x7c00`).
  - `typed_buffer_store` and `op::TEXTURE_STORE` sign-extending narrower integers (`i16`) via `b.sext` when `tex.sample_type == SampleType::Int`.

- [ ] **Step 1: Write failing tests**
  - `create_is_nan_supports_half_scalar_and_vector`: call `air.create_is_nan` on `half` and `<4 x half>`, run LLVM module verification (`module.verify()`), assert valid IR with `bitcast half to i16`, mask `0x7fff`, `icmp ugt ..., 0x7c00`.
  - `signed_i16_uav_texture_and_typed_buffer_store_uses_sext`: lower a DXIL `TEXTURE_STORE` and typed `BUFFER_STORE` writing `i16` values into a `SampleType::Int` UAV, assert AIR emits `sext i16 ... to i32` (not `zext`), and verify unsigned `SampleType::Uint` continues to emit `zext`.
- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p airconv create_is_nan_supports_half signed_i16_uav_`
  - Expected: FAIL.
- [ ] **Step 3: Implement Task 12**
  - In `src/airconv/src/air/builder.rs:1557-1569`: inspect scalar type of `v.ty()`; if `TyKind::Half`, use `i16` (`<N x i16>`) with `0x7fff` and `0x7c00`; otherwise keep existing `i32` / `0x7fff_ffff` / `0x7f80_0000`.
  - In `src/airconv/src/dxil/lower_resources.rs:455, 629`: add helper `widen_uav_store_component(val, element, sample_type)` that uses `b.sext(val, element)` when `sample_type == SampleType::Int` and `val.ty()` is `TyKind::Int(w)` with `w < primitive_bits(tcx, element)`, otherwise delegates to `self.cast(val, element)`.
- [ ] **Step 4: Verify GREEN**
  - Run: `cargo test -p airconv`
  - Expected: PASS.

---

## Final Verification, Hardware Probes & Staging (After Track 1 & Track 2 Complete)

- [ ] **Gate 1 — Whole-Branch Code Review**: Dispatch ONE fresh `research` reviewer to inspect the entire Wave 3 diff across `dxmt-core`, `d3d12`, `airconv`, and `winemetal` against this plan + the 5 Review Focus items. Fix any Major/Critical findings with TDD RED→GREEN tests.
- [ ] **Gate 2 — Static, Lint & Full Unit Suite**:
  - `./tools/audit.sh` -> `audit: clean`
  - `cargo +nightly-2026-10-30 fmt --all -- --check` -> exit 0
  - `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings` -> exit 0
  - `cargo test -p dxmt-core`, `cargo test -p d3d12`, `cargo test -p airconv`, `cargo test -p winemetal`, `cargo test -p winemetal --features native` -> 0 failed
- [ ] **Gate 3 — Live Apple M5 Pro `MTL_DEBUG_LAYER=1` Hardware Probes**:
  1. 32-bit `TYPELESS` UAV lossless clears (`R8G8B8A8_TYPELESS`, `B8G8R8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS`) bit-exact with 0 validation warnings.
  2. `ClearUav` `access::write` + `8x8x1` threadgroup clears on 2D/3D lossless textures bit-exact with 0 warnings.
  3. LLVM 23 `PIPELINE_WAVE3` + 4-byte-aligned `<4 x f32>`/`<2 x f32>` `device` `load`/`store` at non-16B offsets (`4`, `8`, `12` bytes) AND on `null` OOB device pointers + `half` `create_is_nan` compiling cleanly via `MTLDevice.newLibraryWithData` and executing with exact results and 0 validation warnings.
  4. `FrameGen` `Depth32Float` blit fallback (`Depth32Float_Stencil8` -> staging buffer -> `Depth32Float`) passing with 0 validation warnings.
- [ ] **Gate 4 — Native Build & Live Staging**:
  - Run `vm/dxmt-native/build.sh` (`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`).
  - Verify all 5 dylibs built (`d3d10core.dylib`, `d3d11.dylib`, `d3d12.dylib`, `dxgi.dylib`, `winemetal.dylib`) and stage into `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/` (`tools.identity`, `dxmt-translator`, `/Applications/MacNeutron.app` untouched).
  - Hand off to user to test SMITE 2 Jungle Practice (default Wave 3 first, plus optional `DXMT_D3D12_NATIVE_16BIT=1` A/B test).
