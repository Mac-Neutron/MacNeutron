# DXMTRS Wave 3 GPU Optimization & Deferred Minors Design

**Date**: 2026-11-25
**Status**: Approved (Approach B + opt-in `Native16BitShaderOpsSupported`)
**Target Workload**: SMITE 2 (`AppID 2437170`, UE5.5 D3D12, `MACNEUTRON_VM_D3D=forward`, `MACNEUTRON_DLSS=1`, DLSS Balanced `1485x836 -> 2560x1440`, `FloatRGBA` HDR scene color) on 18-core Apple M5 Pro / macOS 27.2 / Metal 3.2 / LLVM 23 `airconv` / Rust `DXMTRS`.
**Predecessor**: [Wave 2 Design](2026-11-25-dxmtrs-gpu-wave2-design.md) & [Wave 2 Plan](../plans/2026-11-25-dxmtrs-gpu-wave2.md) (implemented, live-verified, uncommitted on disk).

---

## 1. Intent & Why

Wave 2 delivered a major jump in live SMITE 2 (`PEX_Timeline_acd0e5da...csv` vs Wave 1 `82b7cae9` and Nov 4 baseline `f7e70acb`):
- **VRAM**: cut by > 50%, from `6.2–6.6 GB` down to **`2.5–2.9 GB`**.
- **Lobby**: **`114–115 fps`** (`GPUTime = 8.9–9.3 ms`), already beating the Nov 4 baseline (`109–110 fps`).
- **Jungle Practice (light/medium angles)**: **30+ consecutive seconds locked at `120 fps`** (`GPUTime = 6.3–8.4 ms`, `DelayedTickCount = 0`).
- **Jungle Practice (heavy camera angles)**: **`111–115 fps`** (`GPUTime = 8.9–9.6 ms`, 100% GPU-bound — `RenderThreadTime` only rises when waiting on GPU frame completion).

We are **`~0.9–1.3 ms`** away from locking `120 fps` everywhere in Jungle Practice, and want **`~2.0–3.5 ms`** of real GPU headroom so heavier 5v5 Conquest teamfights stay locked at `120 fps` too — while also harvesting the LLVM 23 `airconv` upgrade and closing every deferred Wave 2 minor before moving on to Project 2 (porting MacNeutron's `vm/` C/C++/ObjC code to Rust).

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
1. Shave **`>= 2.0 ms`** of real GPU time on heavy SMITE 2 Jungle Practice angles (`8.9–9.6 ms -> <= 7.5 ms`), locking `120 fps` with teamfight headroom.
2. Eliminate remaining runtime/TBDR/MetalFX inefficiencies in host Rust `DXMTRS`:
   - Barrier over-serialization & unrelated render-pass merge killing
   - Unused stencil / non-writing depth DRAM `LOAD`/`STORE` traffic on `Depth32Float_Stencil8` & writable DSVs
   - Remaining MetalFX/DLSS per-frame copies (`TYPELESS` motion/depth views) and dummy blit fence bubbles
   - 32-bit `TYPELESS` UAV Apple Silicon lossless compression (GBuffer / Velocity / PostProcess)
   - `DiscardResource` store-side discard + stopping transition barriers / unrelated dispatches from wiping pending load discards
   - `Queue::wait` spurious `cpu_work` poisoning + permanently sticky `commit.custom_resolves` + `ClearUav` 2D/3D shape/access/batching
3. Unlock high-ROI, low-risk **LLVM 23 / `airconv` DXIL shader codegen optimizations**:
   - Upgrade LLVM 23 `airconv` optimization pass pipeline (`gvn`, `licm`, 2-iter `instcombine`, `adce`)
   - Unify `buffer_store` bounds check (4 -> 1), vectorize aligned contiguous `RawBufferLoad`/`RawBufferStore`, skip dummy `0xffff_ffff` root-descriptor bounds checks
   - Eliminate unnecessary `air.fence_*` before `ReadWrite` UAV texture/typed-buffer loads when no UAV store/atomic can reach the load
   - Restrict pre-raster fast-math (`contract`/`arcp`/`reassoc`) stripping to the backward dependency slice of `SV_Position`, and eliminate duplicate PS wave ballots (`wave_lanes`/`participates`)
4. Fix all **deferred Wave 2 minors**:
   - `FrameGen` ([framegen.rs](../../../build/wine-arm64-src/dxmt/src/dxmt/src/presenter/framegen.rs)) secondary `Depth32Float` fallback when `MTLFXFrameInterpolator` rejects `Depth32Float_Stencil8` / `R32Float`
   - `TemporalDenoisedUpscale` zero-copy view parity with `TemporalUpscale`
   - 32-bit `TYPELESS` UAV lossless coverage
5. Provide default-ON runtime escape hatches (`dxmt_core::settings::Flags` + env vars) for every runtime optimization and cleanly bump `AIRCONV_VERSION` (`26 -> 27`) so Wave 3 shaders compile into their own disk-cache namespace.

### Non-Goals
- Enabling `Native16BitShaderOpsSupported = 1` **by default** — implemented as an **opt-in default-OFF** toggle (`DXMT_D3D12_NATIVE_16BIT=1`, §5.11) with the two known `airconv` 16-bit lowering bugs fixed so the user can A/B test it immediately.
- Switching `MTLCommandBuffer` to `retainedReferences = NO` (`commandBufferWithUnretainedReferences`) — primarily CPU-side and high use-after-free risk.
- Subset/superset partial-MRT render-pass merging (higher complexity / tile-memory layout risk) — only pursue if Wave 3 still misses target.
- Modifying guest VM DLLs (`nvngx`, guest Wine proxies) or rebuilding the guest VM disk image.
- Committing or pushing git changes yet (user requested committing & pushing after Project 2 completes).

### Anti-Goals
- Zero visual regressions: no Z-fighting (`SV_Position` invariance MUST remain bit-exact), no corrupt compressed UAV tiles, no stale/missing barriers or GPU hangs, no corrupted RDG subrects in MetalFX.
- Zero wire ABI breaks (`src/winemetal/wire` struct layouts/opcodes unchanged; guest VM binary compatibility 100% preserved).
- Zero rollback of Rust `DXMTRS`, LLVM 23 `airconv`, Metal 3.2, or Wave 1/Wave 2 optimizations.
- Never touch `/Applications/MacNeutron.app`, user game saves, or `dxmt-translator-key`.

---

## 3. Constraints

1. **Host-only native dylib deployment**: Built via [vm/dxmt-native/build.sh](../../../vm/dxmt-native/build.sh) (`d3d10core.dylib`, `d3d11.dylib`, `d3d12.dylib`, `dxgi.dylib`, `winemetal.dylib` with `airconv` linked in) and staged into `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/`. Note that `build.sh` compiles with `-Denable_nvngx=false`; `nvngx` runs inside the guest VM image and is NOT modified.
2. **Shader cache isolation**: Changing `airconv` output MUST bump `AIRCONV_VERSION` from `26` to `27` in `src/airconv/airconv_public.h`, `src/winemetal/sys/src/sm50.rs`, `src/winemetal/wire/src/lib.rs`, and `src/winemetal/wire/src/layouts.rs`. `AIRCONV_VERSION` is verified NOT sent over the guest<->host wire protocol — it is purely hashed into `dxmt_core::shader_cache::version(key, AIRCONV_VERSION)`, preserving `dxmt-translator-key` and preventing stale cached shaders from mixing with Wave 3 AIR.
3. **Repository audit compliance**: `./tools/audit.sh` (disallows `pub(crate)`, enforces style/FFI hygiene), `cargo +nightly-2026-10-30 fmt --all -- --check`, `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings`, and all unit test crates (`dxmt-core`, `d3d12`, `winemetal`, `winemetal --features native`, `airconv`) must pass with zero warnings.
4. **Uncommitted working tree**: Build directly on top of the existing uncommitted Wave 1 + Wave 2 working tree in `/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt` (backup remains at `/tmp/mn-vm-backup-2.0.0p/`).

---

## 4. Approaches Considered

| Approach | Scope | Est. GPU-Time Win | Shader Cache Rebuild? | Risk | Decision |
|---|---|---:|---|---|---|
| **Approach A**: Runtime / TBDR / MetalFX only + Deferred Minors | Items 1–6 below (no `airconv` changes) | `~1.0–2.0 ms` | No | Low–Med | Rejected — tight margin for 5v5 teamfights and leaves LLVM 23 codegen untapped |
| **Approach B**: Runtime / TBDR / MetalFX + Targeted LLVM 23 `airconv` Codegen + Deferred Minors | Items 1–10 below (runtime + safe LLVM 23 `airconv`) | `~2.0–3.5 ms` | Yes (one-time, isolated via `AIRCONV_VERSION = 27`) | Medium | **Selected by user** — locks 120 fps with real teamfight headroom, fixes all deferred minors, and harvests LLVM 23 |
| **Approach C**: Approach B + `Native16BitShaderOpsSupported = 1` | Everything including SM6.2 FP16/Int16 shader paths | `~2.5–4.5+ ms` | Yes | Med–High | Deferred — user chose to investigate C later if desired |

---

## 5. Detailed Design (Approach B)

### 5.0 Escape-Hatch Flags (`dxmt_core::settings::Flags`)

Add Wave 3 default-ON flags to `Flags` (`u32`) in `src/dxmt/src/settings.rs` (currently 15 bits used out of 32):
- `BARRIER_PRECISE` (`DXMT_D3D12_BARRIER_PRECISE`, default ON): gates §5.1 (per-resource `BarrierOpacity` merge filtering, WAR/UAV `join` refinement, scoped compute barriers, batched enhanced barriers, clear-fold non-strict).
- `DSV_PRUNE` (`DXMT_D3D12_DSV_PRUNE`, default ON): gates §5.2 (PSO-tracked unused stencil/depth `LOAD`/`STORE -> DONT_CARE` pruning).
- `DISCARD_STORE` (`DXMT_D3D12_DISCARD_STORE`, default ON): gates §5.5 (store-side `DiscardResource` + transition-safe discard retention).
- `NATIVE_16BIT_OPS` (`DXMT_D3D12_NATIVE_16BIT`, **default OFF — opt-in**): gates §5.11 (`D3D12_FEATURE_D3D12_OPTIONS4::Native16BitShaderOpsSupported = 1`).
- Existing `UAV_LOSSLESS` gates §5.4 (32-bit `TYPELESS` UAV lossless).
- Existing `UPSCALE_FAST` gates §5.3 (zero-copy MetalFX `motion`/`depth` views + dummy blit fence reduction).
- Existing `GPU_FENCE_SIGNAL` gates §5.6 (`Fence::cpu_pending` + `Pool::custom_resolves` counter).
- Add one `airconv` diagnostic env var `DXMT_AIRCONV_WAVE3=0` (default ON, hashed into `bounds_env` / shader cache key only if explicitly set to `"0"`, or `shader_cache.rs` includes it when non-empty, mirroring `DXMT_DXIL_BOUNDS`) so Wave 3 `airconv` passes/lowering can be A/B bisected against baseline AIR without rebuilding dylibs.

---

### Part 1: Runtime, TBDR, MetalFX & Deferred Minors (Zero Wire Changes)

#### 5.1 Precise Barrier Classification, Merge Filtering & Compute Barrier Scoping
**Files**: `src/d3d12/src/list/barrier.rs`, `src/d3d12/src/encoder.rs`, `src/d3d12/src/queue/merge.rs`, `src/d3d12/src/queue.rs`, `src/d3d12/src/allocator.rs`

1. **Per-resource `BarrierOpacity::Common` & `UavState` merge filtering**:
   - Currently (`list/barrier.rs:158-162`, `queue/merge.rs:160-166`), *any* transition involving `COMMON` records `BarrierOpacity::Common` (`>= BarrierOpacity::ALWAYS`), aborting render-pass merging even when the transitioned resource `key` is disjoint from both render passes' attachments and writes.
   - Change *(builder-check ruling — our call)*: Preserve existing `BarrierOpacity` ordering for `UavBarrier` (`1`) and `Aliasing` (`2`) (`< BarrierOpacity::ALWAYS = 3`, so unrelated RDG transient aliasing barriers continue to allow merges when `!uav_writes`). Only demote **keyed** `Common` transitions (`!key.is_null()`) out of the unconditional `>= ALWAYS` path:
     - Truly global/untracked barriers (`SplitEnd = 3`, `Unknown = 4`, `Simultaneous = 5`, and null-key `Common`) remain `>= ALWAYS` and unconditionally stop merging.
     - Keyed `Common` transitions (`!key.is_null()`) are checked via `barrier_transitions` and block merging **only** when `opaque_writes || self.deferred_write(key) || self.writes_key(&base.base, Some(&next.base), key)` OR `key` matches any color/depth/stencil attachment texture pointer of `base`/`next`.
     - `UavBarrier` (`1`), `Aliasing` (`2`), and `UavState` stay `< ALWAYS` (blocking merges when `uav_writes` is true, and `barrier_names` checks `key` against `opaque_writes`/`deferred_write` as today) — strictly improving merge rate with zero regression on transient aliasing barriers!
2. **Tighten `join = true` in `resource_barrier` (`list/barrier.rs:163-166`)**:
   - Currently `!write_ends(before) || after == COMMON` sets `join = true`, stalling the *entire* GPU encoder frontier on every `SRV -> RT`, `SRV -> DEPTH_WRITE`, `SRV -> COPY_DEST`, `UAV -> SRV`, and `COMMON -> *` transition.
   - Add `D3D12_RESOURCE_STATE_UNORDERED_ACCESS` to `write_ends(before)` ONLY for resources whose writes are tracked in `alloc.writes(key)`? Careful: compute/draw UAV writes do NOT currently record individual resource `key`s into `EncoderData::writes` (only `uav_writes: bool` is tracked on `RenderEncoderData`, and compute encoders do not enumerate every bindless UAV key). Therefore:
     - `before == UNORDERED_ACCESS` MUST still set `join = true` (because the preceding compute/render encoder that wrote the bindless UAV didn't record `key` in `EncoderData::writes`!).
     - What about `read_only(before) && write_ends(after)` (WAR hazards, e.g., `SRV -> RENDER_TARGET` / `SRV -> DEPTH_WRITE` / `SRV -> COPY_DEST`)? Because encoders don't track read resource keys either, a preceding shader pass could be reading `key` while the new pass writes `key`, so WAR across different encoder types still needs synchronization against prior readers (`join = true`), **EXCEPT** when `before == D3D12_RESOURCE_STATE_COMMON` and `after` is a read-only state (`read_only(after)`) with no prior write to `key` in the current submission — Wait: `COMMON -> SRV` can follow a Copy queue write or initial state; within a single command list, `COMMON -> read_only` after a write in the same list still needs `key` in `barrier_scratch` (not global `join`) if the prior write was tracked (`RT`/`DSV`/`COPY_DEST`/`RESOLVE_DEST`), whereas `COMMON -> read_only` with no tracked write only needs `key` in `barrier_scratch` if no prior `uav_writes` occurred. Let's keep `join = true` whenever a bindless read/write hazard is possible (WAR `read_only -> write`, `UAV -> *`, `* -> COMMON` if `uav_writes` or unknown), and specifically eliminate spurious `join = true` for:
       - `write_ends(before) -> after == COMMON` when `key` is a tracked write (`RT`/`DEPTH_WRITE`/`COPY_DEST`/`RESOLVE_DEST`): pushing `key` into `barrier_scratch` already forces any subsequent encoder to depend on the writer encoder(s) of `key`, without stalling unrelated concurrent compute/render encoders! (Wait: check `OrderState` semantics — `alloc.barrier(false, &[key])` only records a dep on encoders that called `alloc.writes(key)` AND only applies to encoders created *after* the barrier whose `reads`? Let's verify how `alloc.barrier(join, keys)` works in `allocator.rs`! The builder must verify `allocator.rs` `barrier()` and `OrderState::order()` before relaxing `join = true`: if `alloc.barrier(false, keys)` records dependencies on the writers of `keys` for the *next* encoder regardless of read tracking, then `write_ends(before) -> COMMON` is 100% safe without `join = true`!)
3. **Scope in-encoder `compute_memory_barrier` (`list/barrier.rs:152, 177-179`)**:
   - Compute separate `compute_barrier_scope: u32` (`WMT_BARRIER_SCOPE_BUFFERS` when resource has `r.buffer.is_some()`, `WMT_BARRIER_SCOPE_TEXTURES` when `r.texture.is_some()`, both when `key.is_null()` or aliasing/global UAV barrier).
   - Skip `compute_memory_barrier` entirely for transitions where neither `before` nor `after` involves compute-accessible states (`UNORDERED_ACCESS | NON_PIXEL_SHADER_RESOURCE | COMMON | INDIRECT_ARGUMENT | VERTEX_AND_CONSTANT_BUFFER`, e.g., pure `RENDER_TARGET <-> PIXEL_SHADER_RESOURCE`, `DEPTH_WRITE <-> DEPTH_READ`, `RENDER_TARGET <-> COPY_SOURCE`, `RENDER_TARGET <-> PRESENT`). Note: check `COMMON` conservatively — include `COMMON` in compute-relevant states so implicit promotion from/to compute is never missed.
4. **Batch enhanced barriers (`list/barrier.rs:324-327`)**:
   - Replace `for b in &legacy { resource_barrier(this, 1, ...); }` with a single batched call `if !legacy.is_empty() { resource_barrier(this, legacy.len() as u32, legacy.as_ptr().cast()); }`. This stops N-barrier enhanced groups from emitting N redundant `alloc.barrier()` + N redundant `compute_memory_barrier()` calls.
5. **Remove unconditional `strict = true` on clear-fold (`queue.rs:1039-1041`)**:
   - Currently `if folded { strict = true; }` forces a full serial join whenever a `ClearRTV`/`ClearDSV` is folded into a render pass's load action.
   - Instead, transfer the folded `ClearEncoderData`'s own `base.deps` / `base.join` onto the target render pass's ordering dependencies (unioning `f.clear`'s `deps` and `join` with `cur_ref`'s `deps` and `join`) instead of forcing `strict = true`! That preserves every real dependency of the clear while letting independent compute/blit passes keep overlapping.

#### 5.2 PSO-Tracked Unused Stencil & Non-Writing Depth TBDR Pruning
**Files**: `src/d3d12/src/encoder.rs`, `src/d3d12/src/list/state.rs`, `src/d3d12/src/list/draw.rs`, `src/d3d12/src/list/clear.rs`, `src/d3d12/src/queue.rs`, `src/d3d12/src/queue/merge.rs`

- UE5 binds `Depth32Float_Stencil8` (`R32G8X24_TYPELESS`) as a writable DSV across many passes where no draw enables stencil testing/writing (`ds.stencil_enable == 0`) or where every draw has `depth_write_mask == 0` (e.g., lighting, decals, translucency, post-prepass shading).
- Add four `bool` flags to `RenderEncoderData` (initialized `false`), plus `bool` flag `suspending_or_resuming` (set true for `D3D12_RENDER_PASS_FLAG_SUSPENDING_PASS | RESUMING_PASS`):
  - `depth_read: bool` (any draw in this pass has `ds.depth_enable != 0`)
  - `depth_written: bool` (any draw has `ds.depth_enable != 0 && ds.depth_write_mask != 0`, OR pass clears depth, OR `ExecuteBundle` / ICB `ExecuteIndirect` where PSO state could vary — conservatively set all four `true` on `ExecuteBundle` or ICB!)
  - `stencil_read: bool` (any draw has `ds.stencil_enable != 0`)
  - `stencil_written: bool` (any draw has `ds.stencil_enable != 0` with any non-`KEEP` stencil op (`stencil_fail_op`, `stencil_depth_fail_op`, `stencil_pass_op` on front or back face != `D3D12_STENCIL_OP_KEEP`) AND `stencil_write_mask != 0`, OR pass clears stencil, OR `ExecuteBundle` / ICB)
- Update these flags in `pre_draw` (`list/draw.rs`) from the bound `Graphics` PSO's `DepthStencilDesc` (caching precomputed `(depth_reads, depth_writes, stencil_reads, stencil_writes)` booleans directly on `Graphics` PSO for O(1) bit-OR in `pre_draw`!). Note: pixel shaders outputting `SV_Depth*` only write depth when `depth_enable != 0 && depth_write_mask != 0` in D3D12; pixel shaders outputting `SV_StencilRef` only write stencil when `stencil_enable != 0`, stencil op != `KEEP`, and `stencil_write_mask != 0`.
- When building `render_pass_info` in `queue.rs` **after** clear-folding (`apply_clear`) and render-pass merging (`plan_merge`, OR-ing `depth_read`/`depth_written`/`stencil_read`/`stencil_written`/`suspending_or_resuming` across `base` + all `commit.merge.merged` passes) *(builder-check ruling — our call: applies uniformly to both `OMSetRenderTargets` and non-suspending `BeginRenderPass` passes with `PRESERVE` ending access, because only plain `WMT_STORE_ACTION_STORE` is ever pruned — `RESOLVE` and `CLEAR` are naturally preserved)*:
  - Guarded by `Flags::DISCARD_LOAD_STORE` AND `Flags::DSV_PRUNE` AND `!suspending_or_resuming`:
    - **Stencil**:
      - If `!stencil_written && render_pass_info.stencil.load_action != WMT_LOAD_ACTION_CLEAR && render_pass_info.stencil.store_action == WMT_STORE_ACTION_STORE`: set `stencil.store_action = WMT_STORE_ACTION_DONT_CARE`.
      - If `!stencil_read && !stencil_written && render_pass_info.stencil.load_action == WMT_LOAD_ACTION_LOAD && render_pass_info.stencil.store_action == WMT_STORE_ACTION_DONT_CARE`: set `stencil.load_action = WMT_LOAD_ACTION_DONT_CARE`.
    - **Depth**:
      - If `!depth_written && render_pass_info.depth.load_action != WMT_LOAD_ACTION_CLEAR && render_pass_info.depth.store_action == WMT_STORE_ACTION_STORE`: set `depth.store_action = WMT_STORE_ACTION_DONT_CARE`.
      - If `!depth_read && !depth_written && render_pass_info.depth.load_action == WMT_LOAD_ACTION_LOAD && render_pass_info.depth.store_action == WMT_STORE_ACTION_DONT_CARE`: set `depth.load_action = WMT_LOAD_ACTION_DONT_CARE`.
  - **Zero-draw passes**: if a pass has `draw_count == 0` and no clear/resolve, `depth_written` / `stencil_written` / `depth_read` / `stencil_read` are all `false`, so both load and store safely become `DONT_CARE` (avoiding a full DRAM round-trip for an empty render pass).

#### 5.3 DLSS / MetalFX Zero-Copy Views, Denoised Parity & Dummy Blit Reduction
**Files**: `src/d3d12/src/device/temporal.rs`, `src/d3d12/src/list/upscale.rs`, `src/d3d12/src/queue.rs`, `src/d3d12/src/queue/order.rs`

1. **Zero-copy Metal texture views for `motion` and `depth`** (`list/upscale.rs:337-352, 542-543`, AND denoised upscale `859-874, 1113-1114`):
   - Replace `readable(&motion, info.motion_format)` with `can_view_directly(&motion, info.motion_format)` and bind `check_view_use_format(&motion, info.motion_format)` in `TemporalUpscaleEncoderData` (and `TemporalDenoisedUpscaleEncoderData`).
   - Replace `readable(&depth, info.depth_format)` with `can_view_directly(&depth, info.depth_format)` and bind `check_view_use_format(&depth, info.depth_format)`. Note: `same_layout` (`upscale.rs:135-142`) already maps `RG16Uint -> RG16Float`, `RGBA16Uint -> RGBA16Float`, `R32Uint -> R32Float` via `format::unsigned_integer`, while keeping `Depth32Float_Stencil8` and `Depth32Float` distinct (`unsigned_integer == INVALID`), so depth stencil formats will NEVER falsely create an invalid Metal view!
   - Also check `WMT_TEXTURE_USAGE_PIXEL_FORMAT_VIEW`: verify that `check_view_use_format` only creates a reinterpreted view when `t.info().pixel_format != fmt` AND `(t.info().usage() & WMT_TEXTURE_USAGE_PIXEL_FORMAT_VIEW) != 0`! Update `can_view_directly(t, fmt)` to require `t.info().pixel_format == fmt || (same_layout(t, fmt) && (t.info().usage() & WMT_TEXTURE_USAGE_PIXEL_FORMAT_VIEW) != 0)` so a texture created without `PIXEL_FORMAT_VIEW` cleanly falls back to `scratch` instead of failing view creation!
   - Keep `WMT_PIXEL_FORMAT_R32_UINT` mapped to `WMT_PIXEL_FORMAT_DEPTH32_FLOAT` in `device/temporal.rs:preferred_depth_pixel_format` *(builder-check ruling — our call: `resource.rs:462-466` promotes DSV-backed `R32_TYPELESS` textures to `WMT_PIXEL_FORMAT_DEPTH32_FLOAT`, so mapping `R32_UINT -> R32_FLOAT` in `preferred_depth_pixel_format` would regress standard DSV `R32_TYPELESS` depth buffers from zero-copy into a per-frame `depth_scratch` copy; keeping `Depth32Float` preserves zero-copy for DSV-backed `R32_TYPELESS`!)*.
   - Note on `input_content_properties_enabled`: keep `1` when `d.input_content_min_scale == 0.0` or `min != max` because the untouched guest `nvngx` DLL sends pooled RDG texture dimensions (`tw x th`) alongside smaller `input_content_width x input_content_height`. Only set `0` if `d.input_content_min_scale > 0.0 && d.input_content_min_scale == d.input_content_max_scale` AND caller explicitly requests fixed full-texture scale (safe no-op for `nvngx`, helpful for direct callers).
2. **Reduce dummy blit fence encoders around `TemporalUpscale` (`queue.rs:1697-1780`)**:
   - In Wave 2, `try_order_single_fence_passthrough` only bypassed `begin` blit when `frontier.len() == 1` AND no start/end timestamps were requested.
   - Under `CONCURRENT_COMPUTE` + overlap, `frontier.len()` before MetalFX is often `>= 2` (or `first`/`last` carries a UE5 `stat gpu` timestamp).
   - Improvements (gated by `Flags::UPSCALE_FAST`):
     - When `begin` blit IS needed solely to join `waits` onto `fx_fence` (`first.start_of_encoder_sample_index == DONT_SAMPLE`), test on M5 Pro with `MTL_DEBUG_LAYER=1` whether `MTLBlitCommandEncoder` `waitForFence` + `updateFence` without `scratch_fill` works cleanly; if Metal elides empty fence-only blits, keep the 4-byte `scratch_fill` (still only 4 bytes).
     - Even more impactful: when `first.start_of_encoder_sample_index == DONT_SAMPLE && last.end_of_encoder_sample_index != DONT_SAMPLE` AND `try_order_single_fence_passthrough` succeeds, **still skip the `begin` blit encoder** and only emit the trailing `end` timestamp blit encoder! Currently `last != DONT_SAMPLE` needlessly forces BOTH `begin` AND `end` dummy blits!
     - Mirror the same `try_order_single_fence_passthrough` check when `first != DONT_SAMPLE`? No — if `first != DONT_SAMPLE`, `begin` carries the start timestamp. Skipping `begin` whenever `first == DONT_SAMPLE` and passthrough succeeds already cuts the dummy blits in half whenever only an end timestamp exists.

#### 5.4 32-Bit `TYPELESS` UAV Apple Silicon Lossless Compression
**Files**: `src/d3d12/src/resource.rs`, `src/d3d12/src/resource/texture/golden/info.txt`

- Currently `allow_d3d12_lossless` (`resource.rs:1084-1103`) rejects all `(dxgi_flags & MTL_DXGI_FORMAT_TYPELESS) != 0` 32-bit UAVs, excluding UE5's GBuffer (`R8G8B8A8_TYPELESS`, `R10G10B10A2_TYPELESS`) and Velocity (`R16G16_TYPELESS`) textures.
- Update `allow_d3d12_lossless` (still gated by `uav_lossless` / `Flags::UAV_LOSSLESS` and `Compression::Default` and `!castable_formats_disable_lossless`):
  - Allow 32-bit `TYPELESS` UAVs whose base Metal pixel format is NOT `R32_*` (`R32_TYPELESS` is already `lossless() == true` via `r32_view == false`!) and NOT `RGB9E5_FLOAT` — specifically `R8G8B8A8_TYPELESS`, `B8G8R8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS` — because D3D12 prohibits cross-layout views (e.g. viewing `RGBA8_TYPELESS` as `R32_UINT`) unless explicitly listed in `castable_formats` (already rejected by `castable_formats_disable_lossless`), and `ClearUav` only views them in their own same-family unsigned integer format (`RGBA8Uint`, `BGRA8`->`RGBA8Uint`? Wait: check `ClearUav` for `BGRA8_TYPELESS`! `B8G8R8A8_TYPELESS` has `WMT_PIXEL_FORMAT_BGRA8_UNORM` -> `format::unsigned_integer(BGRA8_UNORM)` is `INVALID` or `RGBA8Uint`? Verify in `clear_uav.rs` & `format.rs` and hardware-probe `B8G8R8A8_TYPELESS`, `R8G8B8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS` with `MTL_DEBUG_LAYER=1` on M5 Pro!).
  - Update texture golden expectations if any golden test covers 32-bit `TYPELESS` UAVs.

#### 5.5 `DiscardResource` Store-Side Discard & Transition-Safe Load Discard
**Files**: `src/d3d12/src/list/clear.rs`, `src/d3d12/src/list/barrier.rs`, `src/d3d12/src/list/draw.rs`

1. **Store-side discard (`STORE -> DONT_CARE`) in `discard_resource` (`list/clear.rs:563-657`)** *(builder-check ruling — our call: handle BOTH closed `alloc.encoder_last` and open non-`BeginRenderPass` `alloc.encoder_current`, because `list/barrier.rs` does not close `encoder_current`)*:
   - Guarded by `Flags::DISCARD_LOAD_STORE` AND `Flags::DISCARD_STORE`.
   - Inside an explicit `BeginRenderPass` (`list.inside_render_pass == true` and `render_encoder_binds_tex(&list.render_pass, tex_ptr)`): keep the early return (D3D12 forbids discarding a bound attachment inside `BeginRenderPass`).
   - Outside `BeginRenderPass` (`!list.inside_render_pass`), when `region.is_null()` or full subresource match with `num_rects == 0`:
     - **Case A (`alloc.encoder_current` is `Render` binding `tex_ptr`)**: This is the standard UE5 D3D12 sequence `OMSetRenderTargets(A) -> Draw -> ResourceBarrier(A) -> DiscardResource(A)` before switching `OMSetRenderTargets`. Downgrade matching attachment(s) targeting `tex_ptr` with `store_action == WMT_STORE_ACTION_STORE` to `WMT_STORE_ACTION_DONT_CARE` (never touching `RESOLVE`/`STORE_AND_MULTISAMPLE_RESOLVE` or other attachments `B`!), call `alloc.invalidate_current_pass()` to close that render pass cleanly, and continue recording `tex_ptr` into `list.discarded_resources` so any subsequent draw/pass opens fresh with `LOAD -> DONT_CARE` on `A` while reloading any untouched attachment `B` (`LOAD`). Update the Wave 1/2 unit test (`list/clear/tests.rs:501-533`) to assert skip-when-`inside_render_pass == true` and add new tests covering open-`OMSetRenderTargets` store-discard + multi-attachment preservation (`A` discarded, `B` preserved).
     - **Case B (`alloc.encoder_current` is null and `alloc.encoder_last` is `Render` binding `tex_ptr`)**: Because `alloc.encoder_last` is the immediately preceding encoder with no intervening GPU consumer, downgrade matching plain `WMT_STORE_ACTION_STORE` attachment(s) targeting `tex_ptr` to `WMT_STORE_ACTION_DONT_CARE` (skipping `RESOLVE` / `suspending_or_resuming`) and continue recording into `list.discarded_resources`.
2. **Stop `TRANSITION` barriers and unrelated barriers/dispatches from wiping pending load discards**:
   - In `list/barrier.rs:201-205`: A `D3D12_RESOURCE_BARRIER_TYPE_TRANSITION` barrier does NOT modify texture contents! UE5 routinely calls `DiscardResource(RT)` followed immediately by `ResourceBarrier(RT: SRV/COMMON -> RENDER_TARGET)` followed by `OMSetRenderTargets(RT)`. Today line 204 deletes `RT` from `list.discarded_resources` right before `OMSetRenderTargets`!
   - Fix (gated by `Flags::DISCARD_STORE`):
     - Do **NOT** remove `key` from `list.discarded_resources` on `D3D12_RESOURCE_BARRIER_TYPE_TRANSITION` (nor in `purge_discarded_enhanced` for pure layout/sync texture transitions when `after != COMMON`? Wait: enhanced `TextureBarrier` with `D3D12_BARRIER_ACCESS_NO_ACCESS` or `RENDER_TARGET`/`DEPTH_STENCIL_WRITE` also does not write contents — only remove on `ALIASING` or `UAV` targeting a UAV-capable texture!).
     - For `D3D12_RESOURCE_BARRIER_TYPE_UAV`: if `!key.is_null()`, only remove `key` (not `.clear()` all discarded resources!). If `key.is_null()`, only remove discarded entries whose resource has `ALLOW_UNORDERED_ACCESS` (or track `is_uav: bool` on `DiscardedSubresource`!).
     - For `D3D12_RESOURCE_BARRIER_TYPE_ALIASING`: only remove `before_key` / `after_key` (or `.clear()` only when both are null).
     - For compute `Dispatch` / UAV-writing `Draw` (`list/draw.rs:739, 1024`): only purge entries with `is_uav == true` (a compute dispatch or UAV draw cannot write to a non-UAV render target or depth-stencil buffer!).
     - Note: Actual writes via `CopyTextureRegion`, `CopyResource`, `ResolveSubresource`, `ClearRenderTargetView`, `ClearDepthStencilView`, `ClearUnorderedAccessView`, and binding as RTV/DSV already record `alloc.writes(key)` -> `alloc.discard_purges` and consume/purge `discarded_resources` cleanly! Builder will verify every copy/clear/resolve path purges `discarded_resources` for the destination texture.

#### 5.6 Fix `Queue::wait` / Sticky `custom_resolves` Blocking GPU Fence Signals & Optimize `ClearUav`
**Files**: `src/d3d12/src/fence.rs`, `src/d3d12/src/queue.rs`, `src/dxmt/src/library/clear_uav.rs`, `src/dxmt/dxmt_command.metal`, `src/d3d12/src/allocator.rs`

1. **Fix permanently sticky `commit.custom_resolves` (`queue.rs:806, 2021`)**:
   - Replace `commit.custom_resolves: bool` with an in-flight counter `pool.custom_resolves: AtomicU32` (and `inflight.has_custom_resolves: bool`): increment on `execute` when any submitted list has `sub.custom_resolves`, decrement in `Pool::retire` when that `InflightCommandBuffer` completes. In `Queue::signal`: `let hold = owes && self.pool.custom_resolves.load(Ordering::Acquire) != 0;`.
2. **Avoid spurious `pool.owe` in `Queue::wait` (`queue.rs:2054-2078`, `fence.rs`)**:
   - Add `cpu_pending: AtomicU32` to `Fence` (incremented when `Queue::signal` defers a signal to CPU `DeferredSignal`, decremented when that `DeferredSignal` signals `generation.shared` in `Pool::retire`).
   - In `Queue::wait` (when `Flags::GPU_FENCE_SIGNAL` is enabled): after encoding GPU `MTLCommandBuffer_encodeWaitForEvent(cmdbuf_handle, generation.gpu.handle(), value)`, check `fence.fence.has_cpu_pending()` (Acquire load `!= 0`). Only call `self.pool.owe(&mut inflight)` and push `(generation.shared, value)` into `inflight.waits` when `has_cpu_pending()` is true! When `cpu_pending == 0`, `generation.shared` is already signaled on GPU directly, so Queue B stays 100% GPU-direct without poisoning `pool.cpu_work`.
   - Race check: What if Queue A signals `fence` on CPU *after* Queue B already called `Queue::wait`? In D3D12, `Queue::wait` can be called before `Queue::signal` (wait-before-signal). Wait! GOOD CATCH! If Queue B calls `Wait(fence, V)` *before* Queue A calls `Signal(fence, V)`, then at the time of `Wait`, `cpu_pending` is `0` — if Queue A later defers `Signal(fence, V)` to CPU, Queue B wouldn't have waited on `generation.shared`!
   - **Exact Race-Free Solution**: Check `generation.shared.signaledValue >= value` (already done at line 2058) AND check `fence.fence.asked() >= value` (`ask(value)` is called by `Queue::signal` *before* submitting/deferring!):
     - If `fence.fence.asked() >= value` (the normal signal-then-wait case) AND `fence.fence.cpu_pending() == 0`: the signal for `value` has ALREADY been encoded directly on the GPU (`generation.shared` signaled on GPU, not deferred), so skipping `self.pool.owe` is 100% race-free!
     - If `fence.fence.asked() < value` (wait-before-signal) OR `fence.fence.cpu_pending() != 0`: keep the conservative `self.pool.owe(&mut inflight)` + `inflight.waits.push(...)`.
     - Verify ordering: `Queue::signal` must increment `cpu_pending` *before* updating `asked` (Release), and `Queue::wait` loads `asked` (Acquire) *before* loading `cpu_pending` (Acquire). That makes signal-then-wait 100% lock-free and race-free!
3. **`ClearUav` polish** *(builder-check ruling — our call: cut early `[cmdbuf enqueue]` in `g3.rs` to preserve wire ABI and avoid command-buffer allocation-vs-commit ordering deadlocks across `Queue::open_cmdbuf`, `helper_queue`, and D3D11)*:
   - In `src/dxmt/dxmt_command.metal:32-170`: change `access::read_write` to `access::write` on `clear_texture_*` kernels (writes only — never reads!).
   - In `src/dxmt/src/library/clear_uav.rs`: use `8x8x1` (64 threads = 2 Apple SIMD groups) threadgroup size for 2D / 2DArray / 3D texture clears (keep `32x1x1` for 1D / buffers), and set `tgsize_is_multiple_of_sgwidth = 1` + `immutable_buffers = 0b1` (constant buffer slot) in `allocator.rs:1154-1166`.
   - In `src/d3d12/src/allocator.rs:1174-1175`: in `ClearUav::start_compute_pass()`, when `Flags::CONCURRENT_COMPUTE` is enabled and `alloc.encoder_current` is ALREADY an active `EncoderType::Compute` encoder with no conflicting write to the same target texture/buffer, reuse the active concurrent compute encoder instead of calling `invalidate_current_pass()` for every single `ClearUnorderedAccessView*`! (Still record `alloc.writes(target_key)` and emit a `compute_memory_barrier` if `target_key` was already written in the same encoder.)

#### 5.7 Deferred Wave 2 Minor: `FrameGen` `Depth32Float` Fallback
**Files**: `src/dxmt/src/presenter/framegen.rs`

- In `FrameGen::present_with` (`framegen.rs:1070-1215`):
  - If `backend.new_frame_interpolator(args.device, &info)` returns `None` (even after the existing `ui_format = 0` retry) AND `info.depth_format != WMT_PIXEL_FORMAT_DEPTH32_FLOAT` AND `matches!(depth_fmt, WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8 | WMT_PIXEL_FORMAT_R32_FLOAT)`:
    - Retry `backend.new_frame_interpolator` with `info.depth_format = WMT_PIXEL_FORMAT_DEPTH32_FLOAT` (logging once via `AtomicBool` like `UI_FORMAT_WARNED`).
    - When that fallback succeeds, set `self.depth_fallback = true` and lazily allocate a cached `Depth32Float` scratch texture (`input_width x input_height`, `GPU_PRIVATE`, `ShaderRead`) + private staging buffer (`input_width * input_height * 4` bytes) in `FrameGen` (released on resize/`drain()`).
    - Inside the already-open `begin` blit encoder (`framegen.rs:1140-1143`, before `blit_update_fence(&begin, &fence)`), call a new `Backend::copy_depth_to_d32f(&begin, depth_tex, depth_fmt, &scratch_buf, &scratch_tex, w, h)` that copies plane 0 (`WMT_BLIT_OPTION_DEPTH_FROM_DEPTH_STENCIL` for `Depth32Float_Stencil8`, `WMT_BLIT_OPTION_NONE` for `R32Float`) -> `scratch_buf` -> `scratch_tex`, and pass `scratch_tex` as `depth` to `backend.encode_interpolate` (with `depth_content_offset = (0, 0)` since the region was copied from `(depth_offset_x, depth_offset_y)` or full texture!).
    - Zero runtime overhead on Apple M5 Pro (where `Depth32Float_Stencil8` and `R32Float` succeed on the first try); unit-tested with a mock `Backend` that rejects `Depth32Float_Stencil8` and accepts `Depth32Float`.

---

### Part 2: LLVM 23 `airconv` Shader Codegen Optimizations (`AIRCONV_VERSION: 26 -> 27`)

All changes in Part 2 are gated by a helper `wave3_opt_enabled()` (`std::env::var("DXMT_AIRCONV_WAVE3").as_deref() != Ok("0")`, cached in `LazyLock<bool>`), and `AIRCONV_VERSION` is bumped `26 -> 27` across `airconv_public.h`, `winemetal/sys/src/sm50.rs`, `winemetal/wire/src/lib.rs`, and `winemetal/wire/src/layouts.rs`.

#### 5.8 LLVM 23 `airconv` Pass Pipeline Upgrade
**File**: `src/airconv/src/module.rs`

- Current pipeline (`module.rs:28-48`) runs `early-cse` -> `always-inline,ipsccp,globalopt,mem2reg,deadargelim` -> `instcombine<max-iterations=1;no-verify-fixpoint>,simplifycfg,Lower16BitTexReadPass,SimdgroupImplicitMemBarrierPass`.
- Upgraded Wave 3 pipeline (`PIPELINE_WAVE3`, selected when `wave3_opt_enabled()`):
  - After `deadargelim`, inside `function<eager-inv>(...)`:
    1. `instcombine<max-iterations=2;no-verify-fixpoint>` (collapses DXIL lowering GEPs, `ResRet` insert/extracts, and redundant casts)
    2. `gvn` (eliminates duplicate descriptor table loads, duplicate `in_bounds` checks, and duplicate texture/buffer metadata decodes across branches/diamonds)
    3. `loop-mssa(licm<allowspeculation>)` (hoists invariant descriptor loads, buffer length decodes, and constant math out of UE5 PCF/raymarch/light/Lumen loops!)
    4. `instcombine<max-iterations=1;no-verify-fixpoint>` + `adce` (cleans up dead hoisted/folded instructions)
    5. Existing `simplifycfg<...>`
    6. Existing `air::Lower16BitTexReadPass,air::SimdgroupImplicitMemBarrierPass`
  - **Explicitly omit `slp-vectorizer`** unless benchmarked safe against `airconv`'s Metal AIR backend (LLVM's `slp-vectorizer` can synthesize non-Metal vector widths like `<8 x float>` or `<2 x i64>` that Apple's Metal AIR validator rejects!). Keeping `gvn` + `licm` + 2-iter `instcombine` + `adce` stays 100% AIR-safe and keeps shader compile time snappy.
  - Verify LLVM 23 `PassBuilder` parses `PIPELINE_WAVE3` cleanly in `airconv` unit tests AND verify compiled AIR passes Apple Metal's `newLibraryWithData` + PSO validation on M5 Pro!

#### 5.9 DXIL `buffer_store` Unified Bounds, Aligned `RawBufferLoad`/`Store` Vectorization & Root-Descriptor Bounds Skip
**Files**: `src/airconv/src/dxil/lower_resources.rs`, `src/airconv/src/dxbc/binding_rootsig.rs`

1. **Skip dummy `0xffff_ffff` root-descriptor bounds checks (`lower_resources.rs:262-267`)**:
   - In `access_pointer`: if `metadata.const_u64() == Some(0xffff_ffff)`, return `ptr` directly without emitting `in_bounds(0xffff_ffff, byte_offset, size)` or `select(in_bounds, ptr, null)`. This preserves `GetDimensions` on `buffer.metadata` while completely eliminating bounds ALU on every root SRV/UAV access.
2. **Unify `buffer_store` bounds check (4 -> 1) (`lower_resources.rs:378-397`)**:
   - Mirror `buffer_load`'s E5 pattern: when `!bounds::per_component()` and `mask != 0`, compute `count = 32 - mask.leading_zeros()` and call `access_pointer(&buffer, byte_offset, elem, count)` **once** instead of calling `store_element` (and re-checking bounds) up to 4 times!
3. **Vectorize contiguous `RawBufferLoad` / `RawBufferStore` (`lower_resources.rs:124-149, 331-397`)** *(builder-check ruling — our call: gate on `alignment >= size` passing actual `alignment`, because DXC emits `alignment = 4` for HLSL `ByteAddressBuffer::Load4`/`Store4` and `StructuredBuffer<float4>`/`<float2>`; requiring `alignment >= 16` would leave vectorization nearly dead on UE5)*:
   - Thread `alignment: u32` from `RAW_BUFFER_LOAD` (arg 5) and `RAW_BUFFER_STORE` (arg 9) into `buffer_load` / `buffer_store` (for legacy `BUFFER_LOAD`/`BUFFER_STORE`, pass `alignment = size`).
   - When `wave3_opt_enabled() && !bounds::per_component() && !buffer.global_coherent`:
     - If `mask == 0b1111` (4 contiguous components) and `alignment >= size` (passing actual `alignment`, e.g. `align 4`, `8`, or `16`) and `primitive_bits(tcx, elem) <= 32`:
       - Bitcast `base` to `ptr addrspace(space) <4 x elem>`, emit ONE `b.aligned_load(vec4, vptr, alignment)` (or `b.aligned_store(vec4_val, vptr, alignment)`), and extract/insert the 4 scalars!
     - If `mask == 0b0011` (2 contiguous components) and `alignment >= size` and `primitive_bits(tcx, elem) <= 32`:
       - Bitcast `base` to `ptr addrspace(space) <2 x elem>`, emit ONE `b.aligned_load(vec2, vptr, alignment)` (or `b.aligned_store(vec2_val, vptr, alignment)`).
     - **Mandatory M5 Pro `MTL_DEBUG_LAYER=1` hardware probe**: explicitly test 4-byte-aligned `<4 x f32>` / `<2 x f32>` `device` loads & stores at non-16-byte offsets (`4`, `8`, `12` bytes) AND on out-of-bounds `null` device pointers (fall back to `alignment >= count * size` only if Metal validation or hardware rejects 4-byte-aligned vector accesses).

#### 5.10 Reachability-Scoped `ReadWrite` UAV Texture Fences, `SV_Position`-Only VS Fast-Math & Wave Ballot Deduplication
**Files**: `src/airconv/src/dxil/lower_resources.rs`, `src/airconv/src/dxil/converter.rs`, `src/airconv/src/dxil/lower.rs`, `src/airconv/src/dxil/initialize.rs`

1. **CFG-reachability `air.fence_*` for `ReadWrite` UAV loads (`lower_resources.rs:417-420, 610-613`)**:
   - Currently any UAV that is both read and written anywhere in the shader emits `air.create_texture_fence` before EVERY `TEXTURE_LOAD` and `TYPED_BUFFER_LOAD` (even when all loads happen *before* the single write at the end of a filter/compute kernel!).
   - Fix: Before lowering (during DXIL analysis in `initialize.rs` or a lightweight CFG pre-pass over the entry function before lowering), build a per-UAV-resource set of basic blocks containing a UAV write (`TEXTURE_STORE`, `BUFFER_STORE` on typed buffer, `ATOMIC_BIN_OP`, `ATOMIC_COMPARE_EXCHANGE` on that resource — or any UAV write conservatively if dynamically indexed). Compute the set of basic blocks reachable from those write blocks (standard BFS on CFG successors, tracking intra-block instruction order when a load and write share a block).
   - Emit `air.create_texture_fence` before a `ReadWrite` UAV load **only if** a write/atomic to a potentially-aliasing UAV is reachable *before* that load (either earlier in the same basic block, or in a predecessor block on any CFG path reaching the load, including loop back-edges!).
   - If a shader reads 9–25 texels and writes 1 output texel with no loop-carried read-after-write, **zero** `air.fence_*` instructions are emitted instead of 9–25!
2. **Restrict pre-raster fast-math stripping to `SV_Position` backward slice (`converter.rs:1248-1279`)**:
   - Currently `strip_fast_math_of` strips `ALLOW_REASSOC | ALLOW_CONTRACT | ALLOW_RECIPROCAL` from **every** float instruction in vertex/geometry/hull/domain shaders to keep depth-prepass and base-pass `SV_Position` identical.
   - Fix: For `VERTEX` shaders (when `wave3_opt_enabled()`), walk backward from all `dx.op.storeOutput` instructions targeting the `SV_Position` output signature element (following instruction operands, `phi` nodes, `load`s from local `alloca`s and their `store` values, and any branch conditions feeding control-dependent `phi`/`select`s) to collect the `position_slice: FxHashSet<sys::ValueRef>`.
   - Strip `ALLOW_REASSOC | ALLOW_CONTRACT | ALLOW_RECIPROCAL` ONLY on instructions in `position_slice` (keeping `NO_NANS | NO_INFS` stripped everywhere and compares at `FastMath::NONE` as today).
   - Keep full-shader stripping for `GEOMETRY`/`HULL`/`DOMAIN` (rare in UE5, simpler). This preserves 100% bit-exact `SV_Position` invariance (zero Z-fighting) while restoring FMA contraction and hardware `rcp` to skinning, normals, tangents, UVs, and vertex lighting!
3. **Deduplicate PS wave ballots (`lower.rs:726-780`)** *(builder-check ruling — our call: drop the constant-zero `exp2(0)` gradient skip because static samplers currently load `mip_lod_bias` from the static sampler buffer and UE5 predominantly binds samplers dynamically)*:
   - In `lower.rs`: add a helper `participates_and_lanes()` that computes `helper = simd_is_helper_thread()`, `live = !helper`, `live_ballot = simd_ballot(live)`, `none = (live_ballot == 0)`, `participates = live || none`. For `wave_lanes()`: when `none` is false (99.9%+ of simdgroups), `live_ballot` IS already the exact participating lane mask! Reuse `participates` across multi-use ops (such as `WAVE_ACTIVE_ALL_EQUAL` and `masked` + `wave_lanes` ops) and reuse `live_ballot` when `!none` instead of running redundant `simd_ballot` calls.

#### 5.11 Opt-In `Native16BitShaderOpsSupported` + `airconv` 16-Bit Bug Fixes
**Files**: `src/dxmt/src/settings.rs`, `src/d3d12/src/feature.rs`, `src/airconv/src/air/builder.rs`, `src/airconv/src/dxil/lower_resources.rs`

1. **Opt-in D3D12 feature bit (`feature.rs:401`)**:
   - Wire `Options4::native16_bit_shader_ops_supported = u32::from(settings().flags.contains(Flags::NATIVE_16BIT_OPS))` (default `0`; set `DXMT_D3D12_NATIVE_16BIT=1` to opt in).
2. **Fix `AirBuilder::create_is_nan` for `TyKind::Half` (`air/builder.rs:1557-1569`)**:
   - Currently hardcodes `i32` / `0x7fff_ffff` / `0x7f80_0000`, emitting an invalid `bitcast half to i32` on 16-bit float values.
   - Branch on scalar element type: for `TyKind::Half` (scalar or `<N x half>`), cast to `i16` (`<N x i16>`) and compare `(bits & 0x7fff) > 0x7c00`; keep existing `i32` path for `TyKind::Float`.
3. **Fix signed `i16` UAV store widening (`dxil/lower_resources.rs:455, 629`)**:
   - In `typed_buffer_store` (`line 455`) and `op::TEXTURE_STORE` (`line 629`), when `tex.sample_type == SampleType::Int` and `arg.ty()` is a narrower integer (`TyKind::Int(w)` with `w < 32`), widen via `b.sext(val, element)` instead of `self.cast(val, element)` (which always zero-extends, corrupting negative `int16_t` UAV writes into `+65535`).
4. **Propagate `alignment` on scalar `RawBufferLoad`/`RawBufferStore` (`lower_resources.rs:331-397`)**:
   - Use `b.aligned_load(elem, ptr, alignment.max(1))` / `b.aligned_store(val, ptr, alignment.max(1))` on the scalar path as well (capped to `size` for element offsets or `alignment.min(size)` when not aligned to `size`), ensuring packed 16-bit+32-bit structs (`align 2` or `align 1`) never over-claim alignment.

---

## 6. What's Left to the Builder

- Exact struct field layout / helper placement inside `d3d12`, `dxmt`, and `airconv` (respecting `./tools/audit.sh` — no `pub(crate)`, clean module boundaries).
- Exact verification of `allocator.rs::barrier()` + `OrderState` before relaxing `write_ends(before) -> COMMON` `join = true` in §5.1 (if `OrderState` requires `join` for `COMMON` because of cross-list implicit promotion, keep `join = true` for `COMMON` and capture the win via `MergePlan::crossable` keyed-`Common` filtering + scoped compute barriers + batched enhanced barriers + clear-fold deps!).
- Verifying `ClearUav` with `B8G8R8A8_TYPELESS` lossless compression in §5.4 (if `BGRA8` lacks a same-family uint view in `format.rs`, restrict `TYPELESS` lossless to `R8G8B8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS` — or add the safe clear path).
- Verifying `MTL_DEBUG_LAYER=1` hardware behavior on Apple M5 Pro for:
  1. `TYPELESS` 32-bit UAV lossless clears (`R8G8B8A8_TYPELESS`, `R10G10B10A2_TYPELESS`, `R16G16_TYPELESS`, `B8G8R8A8_TYPELESS`)
  2. 4-byte-aligned `<4 x f32>` / `<2 x f32>` `device` `load`/`store` at non-16-byte offsets (`4`, `8`, `12` bytes) and on `null` device pointer (out-of-bounds safety), plus LLVM 23 `PIPELINE_WAVE3` compiled AIR loading cleanly into `MTLDevice.newLibraryWithData`
  3. `ClearUav` `access::write` + `8x8x1` threadgroup clears on 2D/3D lossless textures
  4. `FrameGen` `Depth32Float` fallback copy path (unit-tested + Metal debug-layer verified)
- Writing focused TDD RED→GREEN unit tests for every behavioral change and running all workspace verification gates (`audit.sh`, `fmt`, `clippy -D warnings`, `dxmt-core`, `d3d12`, `winemetal`, `winemetal --features native`, `airconv`).

---

## 7. Verification & Acceptance Criteria

1. **Automated static & unit gates**:
   - `./tools/audit.sh` clean
   - `cargo +nightly-2026-10-30 fmt --all -- --check` clean
   - `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings` clean
   - `cargo test` green across `dxmt-core`, `d3d12`, `winemetal`, `winemetal --features native`, and `airconv` (including new RED→GREEN regression tests for every Wave 3 task + `FrameGen` `Depth32Float` fallback)
2. **M5 Pro Metal Debug Layer probes** (`MTL_DEBUG_LAYER=1`, zero validation errors):
   - Lossless `TYPELESS` UAV clears, `ClearUav` `access::write` `8x8x1`, `PIPELINE_WAVE3` + vectorized `<4 x f32>` OOB null load/store AIR compilation & execution, and `FrameGen` `Depth32Float` blit fallback.
3. **Native build & staging**:
   - `vm/dxmt-native/build.sh` builds all 5 dylibs cleanly and stages into `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/` (`tools.identity`, `dxmt-translator`, `/Applications/MacNeutron.app` untouched).
4. **Live SMITE 2 validation**:
   - Clean visuals (zero Z-fighting, zero black borders/glitches, zero freezes) after one-time shader cache rebuild (`AIRCONV_VERSION = 27`).
   - `PEX_Timeline` confirms **locked `120 fps`** (`GPUTime < 8.33 ms`, `DelayedTickCount = 0`) across heavy Jungle Practice camera angles.
