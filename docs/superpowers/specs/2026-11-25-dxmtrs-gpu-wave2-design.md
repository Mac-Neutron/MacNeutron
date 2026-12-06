# DXMTRS Wave 2 GPU Optimizations (Host-Only Native D3D12 Stack)

Date: 2026-11-25
Status: Ready for user approval (builder-checked)
Scope: Project 1 of 2 (GPU optimization first; MacNeutron `vm/` Rust port follows as Project 2)

---

## 1. Intent and the Why

SMITE 2 (`AppID 2437170`, UE5 D3D12, `MACNEUTRON_VM_D3D=forward`, `MACNEUTRON_DLSS=1`, 18-core Apple M5 Pro) previously suffered 5,000 ms freezes and slow presents, which are now eliminated (`0` freezes, `0` slow presents > 4 ms). Wave 1 host VM and DXMTRS optimizations also restored CPU frame times (`Game = 5.1 ms`, `Render = 3.25 ms`, `RHI = 4.03 ms` on light camera angles) and brought lobby performance back to the Nov 4 baseline (`108–109 fps`, `GPUTime = 9.33–9.55 ms`).

In Jungle Practice, however, the game is now **100% GPU-bound**: `GPUTime` sits at `8.8–9.8 ms` (`105–115 fps`), just above the `8.33 ms` budget needed to lock at the `120 fps` cap.

Rather than rolling back our major stack upgrades (Rust `DXMTRS`, LLVM 23 `airconv`, Metal 3.2, Wave 4 D3D12 features), the goal is to **optimize forward** by unlocking six concrete, high-impact Apple Silicon TBDR / Metal execution wins already partially scaffolded in the Rust `d3d12` / `dxmt` / `winemetal` codebase.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Reduce SMITE 2 Jungle Practice `GPUTime` from `8.8–9.8 ms` to `< 8.33 ms`, sustaining a locked `120 fps` cap across normal camera angles.
- Ship all six host-side GPU optimizations together in one clean, test-backed pass, each gated by a runtime `DXMT_D3D12_*` environment variable escape hatch (default ON) so any individual optimization can be toggled off for A/B isolation or troubleshooting without rebuilding.
- Maintain zero regressions across all `d3d12`, `dxmt-core`, and `winemetal` unit tests, `tools/audit.sh`, `cargo fmt`, `cargo clippy --workspace --exclude mtld3d-tests -- -D warnings`, and `d3d12_hazards` / `execute_commits_at_once` semantics.
- Deploy strictly to host native DXMT dylibs under `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/` without rebuilding the Linux guest VM image or invalidating SMITE 2's shader cache.

### Non-Goals
- **No rollback** of Rust `DXMTRS`, LLVM 23 `airconv` pass pipeline, Metal 3.2, or Wave 4 features.
- **No guest VM image rebuild** and no changes to the guest Windows PE `winemetal.dll` wire ABI.
- **No `DXMT_D3D12_MEMORYLESS`** enablement (ruled out: unsafe for multi-pass/shader-readable depth targets and ~0 ms gain on UE5 `SceneDepthZ`).
- **No MacNeutron `vm/` C/C++/ObjC-to-Rust port** in this spec (explicitly deferred to Project 2 after Project 1 is live-verified).
- **No Git commits or pushes** during this pass (user requested committing and pushing everything after both Project 1 and Project 2 are complete).

### Anti-Goals (Failure Conditions Even If FPS Rises)
- Any visual corruption, flickering, stale depth/decal/translucency artifacts, or Metal API validation errors in SMITE 2.
- GPU hangs, fence deadlocks, or hazard regressions in overlap mode or concurrent compute mode.
- Breaking `execute_commits_at_once` (immediate `ExecuteCommandLists` commit contract from commit `217d9b16`) or cross-queue `Wait`/`Signal` ordering.
- Breaking `WMTComputePipelineInfo`'s 32-byte wire layout (`winemetal/wire/src/layouts.rs:69-77`) or invalidating cached SMITE 2 shaders (`dxmt-translator` stays untouched).
- Breaking `tools/audit.sh` (e.g., forbidden `#[allow]`, `OnceLock` outside allowlist, `msg_send!`, or missing `derive_inventory` / layout checks).

---

## 3. Constraints

1. **Host-only native build**: Changes live in `/Users/chad/Documents/MacProton/build/wine-arm64-src/dxmt` (`src/d3d12`, `src/dxmt`, `src/winemetal`) and are built via `vm/dxmt-native/build.sh`. `winemetal.dll` inside the guest VM is NOT rebuilt; wire structs in `winemetal/wire` must remain byte-for-byte compatible.
2. **Existing uncommitted Wave 1 work**: Both `MacProton` and `dxmt` working trees contain live-verified Wave 1 changes. Build directly on top of them without reverting Wave 1 or touching `/Applications/MacNeutron.app`.
3. **Shader cache preservation**: Do not touch `dxmt-translator` or change shader IR/metallib output; all six optimizations operate at the Metal encoding, pipeline descriptor, texture allocation, and synchronization layers so existing cached shaders benefit immediately.
4. **DXMT repository conventions**: Must pass `tools/audit.sh`, `cargo fmt --check`, `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings`, and all unit tests in `d3d12`, `dxmt-core`, `winemetal`, and `winemetal-unix`.
5. **Runtime escape hatches**: Every one of the six optimizations defaults to ON and can be individually disabled via an environment variable parsed in `dxmt_core::settings::Settings` (or `queue::order::serial_from_env` for overlap) following existing `DXMT_D3D12_*` conventions.

---

## 4. Approaches Considered

### Approach A — Staged Split (Wave 2A low-risk first, Wave 2B overlap + concurrent compute second)
- **What**: Land items 1, 4, 5, 6 first, measure SMITE 2 `PEX_Timeline`, then land items 2 and 3 if `GPUTime` is still above `8.33 ms`.
- **Trade-off**: Slightly simpler initial triage if a visual bug occurs, but requires two full build/deploy/game-launch cycles and delays the single largest expected GPU win (encoder overlap + merge-with-overlap, est. `−1.0 to −2.5 ms`).

### Approach B — Single Combined Pass with Per-Feature Escape Hatches (Picked)
- **What**: Design, implement, unit-test, and deploy all six host-only optimizations together, with one `DXMT_D3D12_*` env flag per optimization so any individual feature can be turned off at launch without rebuilding if visual or stability testing flags an issue.
- **Trade-off**: Larger single implementation diff, mitigated by strong unit tests per subsystem (merge, order, barrier, queue signal, lossless, compute PSO) and instant runtime bisectability via env vars.
- **Why picked**: User explicitly selected **Approach B** to get the full combined GPU-time headroom (`−3.2 to −8.9 ms` gross theoretical, targeting `< 8.33 ms` real wall-clock GPU time) in one verification cycle while keeping A/B isolation trivial.

### Approach C — Stats-First Diagnostic Spike
- **What**: Do a `DXMT_STATS=1` capture pass in SMITE 2 before implementing any optimization to rank exact counters.
- **Trade-off**: Adds an extra game launch cycle; unnecessary since all six code paths are already verified active on UE5 D3D12 (`SceneDepthZ`, `ResolveQueryData` / timestamps, MetalFX temporal scaler, compute dispatches, `serial = true` default, `same_target` refusal rules).

---

## 5. Detailed Design (The Six Optimizations)

### Optimization 1: Wave 4 E8 TBDR Render-Pass Merging + Standalone Resolve Folding
**Target files**: `src/d3d12/src/encoder.rs`, `src/d3d12/src/list/clear.rs`, `src/d3d12/src/list/barrier.rs`, `src/d3d12/src/queue/merge.rs`, `src/d3d12/src/queue.rs`
**Escape hatch**: Existing `DXMT_D3D12_MERGE=0` disables all merging; add `DXMT_D3D12_MERGE_EXTENDED=0` (default ON, `Flags::MERGE_EXTENDED`) to restrict merging back to legacy `same_target` rules.

#### Problem
`same_target()` (`queue/merge.rs:483-534`) refuses to merge adjacent render passes whenever:
- Any color slot has `b.load_action == DONT_CARE`, `b.store_action == DONT_CARE`, or `b.resolve_attachment.is_some()` (inline MSAA resolve).
- Depth or stencil differs in `dsv_readonly_flags` or transitions between `STORE` (writable depth pass) and `DONT_CARE` (read-only DSV pass or explicit ending discard).
- A standalone `EncoderType::Resolve` immediately follows the render pass that wrote its MSAA source.

Each refused merge forces Apple Silicon's TBDR GPU to flush tile memory to DRAM and reload it in the next render encoder.

#### Design
1. **Distinguish explicit ending discard from implicit RO-DSV `DONT_CARE`**:
   - Add `pub dsv_explicit_discard: u8` to `RenderEncoderData` (bit 0 = depth, bit 1 = stencil; initialized to `0`).
   - In `list/clear.rs::end_render_pass`, when applying `rp_state.dsv_ending_discard`, record the corresponding bits in `render.dsv_explicit_discard`.
2. **Track running merged attachment state across multi-pass merges (`A + B + C ...`)**:
   - In `MergePlan::plan_merge`, track running per-slot terminal/store state (for 8 color slots + depth + stencil) updated as each pass `next` merges into `info: &mut WMTRenderPassInfo`:
     - **Color slot `i`**:
       - Same attachment (`attachment`, `level`, `slice`, `depth_plane`).
       - Prior merged state must NOT already be terminal (`resolve_attachment.is_some()` or explicitly discarded with `store_action == DONT_CARE`).
       - `next.colors[i].load_action` may be `LOAD` or `DONT_CARE` (NOT `CLEAR`).
       - `next.colors[i].store_action` may be `STORE`, `DONT_CARE`, `MULTISAMPLE_RESOLVE`, or `STORE_AND_MULTISAMPLE_RESOLVE`.
       - On merge: update `info.colors[i].store_action` (and if `next` has `resolve_attachment`, copy `resolve_texture`, `resolve_level`, `resolve_slice`, `resolve_depth_plane` into `info.colors[i]`), and mark slot `i` terminal if `next` resolved or discarded it so no subsequent pass with `LOAD` can merge after it (a subsequent pass with `DONT_CARE` load after a `DONT_CARE` store is permitted only if not resolved; simplest safe rule: mark both resolve and discard terminal for further merges).
     - **Depth & Stencil planes (independently for bit 0 / bit 1)**:
       - Same attachment (`attachment`, `level`, `slice`, `depth_plane`) and same `dsv_planar_flags`; **relax `a.dsv_readonly_flags == b.dsv_readonly_flags`** when `MERGE_EXTENDED` is enabled.
       - Prior merged plane must NOT have been explicitly discarded (`!prior_explicit_discard`).
       - `next` load action may be `LOAD` or `DONT_CARE` (NOT `CLEAR`).
       - Effective `store_action` update on `info`:
         - If `next` explicitly discards the plane (`(next.dsv_explicit_discard & bit) != 0`): set `info.{depth,stencil}.store_action = DONT_CARE` and mark plane terminal (`prior_explicit_discard = true`).
         - Else if `next` writes the plane (`next.store_action == STORE`): set `info.{depth,stencil}.store_action = STORE`.
         - Else (`next` is read-only on this plane, `store_action == DONT_CARE` without explicit discard): preserve the running `info.{depth,stencil}.store_action` (`STORE` stays `STORE` so prior depth writes are flushed to RAM at the end of the merged pass; `DONT_CARE` stays `DONT_CARE` if all merged passes were RO-DSV).
3. **Hazard guard for writable DSV + SRV depth-sampling passes and resolve barriers (Critical UE5 Decal/Translucency & Bindless-SRV invariants)**:
   - On Apple Silicon TBDR, if Pass A writes `SceneDepthZ` and Pass B binds `SceneDepthZ` as both RO-DSV **and** a pixel-shader SRV (`Texture2D SceneDepthTexture`), merging A + B without storing `SceneDepthZ` would make Pass B's SRV sample read stale DRAM instead of tile memory.
   - Record transition barrier state pairs on `Submission` (`barrier_transitions: Vec<(u32, *const c_void, u32, u32)>` = `(call, key, state_before, state_after)` in `list/barrier.rs`, alongside `barrier_opaque` for UAV/aliasing/split-end/`COMMON`/simultaneous barriers).
   - In `MergePlan::crossable` (for render-to-render merges), if any crossing `(after, until]` contains a transition where `state_after` includes any non-attachment read state (`PIXEL_SHADER_RESOURCE | NON_PIXEL_SHADER_RESOURCE | COPY_SOURCE | RESOLVE_SOURCE | INDIRECT_ARGUMENT`) or `COMMON`, and `self.writes_key(&base.base, &next.base, key)` is true, **refuse the merge** (`CROSS_WRITE`).
   - Conversely, pure `DEPTH_WRITE -> DEPTH_READ` transitions (no `PIXEL_SHADER_RESOURCE` bit) are hardware-coherent in TBDR tile memory and merge freely.
4. **Fold trailing standalone `EncoderType::Resolve` *(our call: track barrier states so real D3D12 `dst -> RESOLVE_DEST` transitions fold safely)***:
   - In `plan_merge`, when `MERGE_EXTENDED` is enabled and `cursor` is `EncoderType::Resolve`:
     - Check `resolve.src` matches one of `base`'s color attachments (`attachment`, `level`, `slice`, `depth_plane`) whose current `info.colors[slot].resolve_texture == 0` and was not already explicitly discarded.
     - Check `fits_samples(&resolve.base, ...)` and verify intervening barriers `(after, until]`:
       - Refuse on any `barrier_opaque` entry (with `why >= ALWAYS` or `uav_writes`), any `writes_unknown` / `deferred_write`, or any unknown (`key.is_null()`) barrier.
       - For barriers naming `resolve.src`: allow only `RENDER_TARGET -> RESOLVE_SOURCE` (refuse if `state_after` includes any shader-read or copy bit).
       - For barriers naming `resolve.dst`: allow **only** transitions to `RESOLVE_DEST` whose `state_before` is strictly non-shader-readable (e.g., `COPY_SOURCE`, `COPY_DEST`, `RESOLVE_SOURCE`, `RESOLVE_DEST`, `PRESENT` — i.e., `state_before` has zero `PIXEL_SHADER_RESOURCE | NON_PIXEL_SHADER_RESOURCE | UNORDERED_ACCESS | DEPTH_READ | RENDER_TARGET | DEPTH_WRITE | VERTEX_AND_CONSTANT_BUFFER | INDEX_BUFFER | INDIRECT_ARGUMENT` bits and is not `COMMON`). This lets standard D3D12 resolve barriers fold safely while guaranteeing `base` could not have sampled `dst` as a bindless SRV.
     - Attach `resolve.dst` into `info.colors[slot]` (`resolve_texture`, `resolve_level`, `resolve_slice`, `resolve_depth_plane`), upgrade `info.colors[slot].store_action` to `WMT_STORE_ACTION_STORE_AND_MULTISAMPLE_RESOLVE`, push `cursor` to `self.merged`, and `break` (resolve terminates the render pass).
     - Update the `skipped` stats counter in `queue.rs:763-769` to handle `EncoderType::Resolve` explicitly instead of counting it as a timestamp blit.
   - Update `queue/merge/tests.rs` (including the existing `same_target_rejects_resolve_or_mismatched_store_action` test) to verify both legacy rejection (when `MERGE_EXTENDED` is off or when `A` already resolved/discarded) and extended merging + SRV hazard refusal + standalone resolve folding (both allowed `PRESENT -> RESOLVE_DEST` and refused `PIXEL_SHADER_RESOURCE -> RESOLVE_DEST`).

---

### Optimization 2: Encoder Overlap Default ON + Merge-With-Overlap + Dedicated `pre_tail` Fence
**Target files**: `src/d3d12/src/queue/order.rs`, `src/d3d12/src/queue/merge.rs`, `src/d3d12/src/queue.rs`
**Escape hatch**: `DXMT_D3D12_SERIAL=1` or `DXMT_D3D12_OVERLAP=0` forces strict serial mode (overlap is now default ON).

#### Problem
1. `serial_from_env` (`queue/order.rs:46-48`) defaults to `serial = true`, forcing every Metal encoder in a command buffer to wait on the previous encoder's completion even when they operate on independent resources.
2. `MergePlan::crossable` (`merge.rs:124`) and `MergePlan::plan_merge` (`merge.rs:221`) bail out when `!serial`, forcing an artificial trade-off between encoder overlap and render-pass merging.
3. In `queue.rs:1105-1122`, when a render pass has an indirect-draw `pre_tail` compute resolve pass, both `encode_indirect_resolve` and the render pass itself update the same `fence` index.

#### Design
1. **Flip default to overlap ON**:
   - Change `serial_from_env(overlap, serial)` to: `overlap == Some("0") || serial == Some("1")`.
   - Keep `list/barrier.rs` conservative (`join = true` on UAV/Aliasing/`COMMON`/simultaneous-access/split-end barriers) — do **not** weaken barrier-to-join classification.
2. **Enable render-pass merging in overlap mode (`!serial`)**:
   - Remove `if !serial { return CROSS_OVERLAP; }` in `merge.rs:124-126` and `(!base_ref.base.join && !serial) ||` in `merge.rs:221`.
   - Track the command list index alongside each merged encoder (e.g., `merged: Vec<(*mut EncoderData, usize)>` or a parallel `merged_lists: Vec<usize>`).
   - Before calling `commit.order.order(Some(cur_ref), strict)` in `queue.rs:1105`:
     - If **any** merged encoder `m` (including folded timestamp/resolve encoders) has `m.join == true` **or** came from a different command list (`m_list != i`), upgrade `strict = true` (forces a full frontier join so all prior work finishes before the merged render pass starts).
     - After `commit.order.order(Some(cur_ref), strict)` returns `fence`, if `!strict` (same-list non-join merged pass):
       - Collect the set of intra-merge positions (`{base.position}` plus `m.position` for every `m` in `merged`).
       - For every merged `m` in `merged` (all guaranteed in list `i` since cross-list upgraded `strict = true`): iterate `m.deps[0..m.dep_count]`. For each `dep`: if `dep >= commit.order.list_join` and `dep` is **not** an intra-merge position, look up `dep_fence = commit.order.list_fences[dep as usize]` and push it into `commit.order.waits` if not already present (`!waits.contains(&dep_fence)`).
       - Note on `early` fence: if `strict` is true and `!serial`, `order()` only allocates `early` when `draws(base)`. For safety when `merged` is non-empty and any merged `m` carries external work or `!draws(base)`, suppress `early` (or compute `any_draws` across `base` and `merged` while ensuring `early` is only emitted when every merged render pass shares the same vertex/fragment stage contract — simplest safe rule: suppress `early` whenever `!merged.is_empty()` and any merged `m` was non-render or had `m.join`, or suppress `early` whenever any merged `m` had external `deps`; `order()` already emits `early = NO_FENCE` when `!join`).
     - In `queue.rs:751-771`, skipped merged encoders already map `commit.order.list_fences[m.position] = fence`, so any later encoder depending on a merged pass waits on the combined pass's `fence`.
3. **Dedicated fence for `pre_tail` indirect-draw resolve**:
   - Add `OrderState::alloc_pre_fence(&mut self) -> u16` (or call `order(None, false)` / `alloc_fence` respecting ring wraparound `fence_group[f] + 1 >= group` -> join).
   - When `!data.pre_tail.is_null() && !dumping`: encode `encode_indirect_resolve` with `pre_fence` (waiting on `commit.order.waits` and updating `pre_fence`), then set `commit.order.waits = [pre_fence]` for the render pass, which updates `fence`. Never alias `pre_fence` and `fence`.

---

### Optimization 3: Concurrent Compute Encoders (`MTLDispatchTypeConcurrent`) + In-Encoder `memoryBarrier`
**Target files**: `src/d3d12/src/queue.rs`, `src/d3d12/src/list/barrier.rs`, `src/d3d12/src/allocator.rs`, `src/dxmt/src/settings.rs`
**Escape hatch**: `DXMT_D3D12_CONCURRENT_COMPUTE=0` (default ON, `Flags::CONCURRENT_COMPUTE`) reverts compute encoders to `MTLDispatchTypeSerial` (`concurrent = false`).

#### Problem
`winemetal` already supports `MTLDispatchTypeConcurrent` (`g3.rs:199-201,568-571`) and `WMT_COMPUTE_COMMAND_MEMORY_BARRIER` (`g3/compute.rs:282-286`), but `d3d12/src/queue.rs:1412-1424` hardcodes `concurrent = false` for every D3D12 compute encoder. In UE5, consecutive independent compute dispatches inside the same compute encoder (culling, Hi-Z, shadow tiles, Lumen/lighting bins, post-process prep) are forced to serialize at every dispatch boundary.

#### Design
1. **Enable `MTLDispatchTypeConcurrent` on compute encoders**:
   - In `queue.rs:1412-1424`, pass `concurrent = settings().enabled(Flags::CONCURRENT_COMPUTE)` to `MTLCommandBuffer_computeCommandEncoder` and `MTLCommandBuffer_computeCommandEncoderWithSampleBuffers`.
2. **Emit `WmtcmdComputeMemoryBarrier` on in-encoder hazards**:
   - Scope: `WMT_BARRIER_SCOPE_BUFFERS | WMT_BARRIER_SCOPE_TEXTURES` (verify constant names in `winemetal_wire`).
   - **Site A — D3D12 `ResourceBarrier` / `Barrier` (`list/barrier.rs`)**:
     - When `concurrent_compute` is enabled and `alloc.encoder_current` is an active `EncoderType::Compute`, if a `ResourceBarrier` call contains any non-read-only barrier (any `UAV` barrier, any `ALIASING` barrier, any `END_ONLY` split barrier, or any `TRANSITION` where `!(read_only(before) && read_only(after))` — i.e., any barrier that did not hit `continue` on `BEGIN_ONLY` or `read_only && read_only`), emit one `WmtcmdComputeMemoryBarrier { scope: BUFFERS | TEXTURES }` into the active compute encoder!
     - Note: in `list/barrier.rs::barrier` (Enhanced Barriers), legacy conversion calls `resource_barrier` per converted barrier. Coalesce consecutive barriers inside the same `ResourceBarrier` / `Barrier` call so at most ONE `WmtcmdComputeMemoryBarrier` is emitted per barrier call when no dispatch occurred in between (track a `compute_needs_barrier` / `has_dispatched_since_barrier` flag on `ComputeEncoderData` or emit once at the end of `resource_barrier` / `barrier` if a dispatch occurred since the last barrier).
   - **Site B — Compute `ExecuteIndirect` resolver (`allocator.rs:936-962`)**:
     - Immediately after the resolver dispatch at `allocator.rs:936-945` and before `WMT_COMPUTE_COMMAND_EXECUTE_COMMANDS_IN_BUFFER` at `allocator.rs:955`, emit `WmtcmdComputeMemoryBarrier` (`BUFFERS`) so the ICB populated by the resolver dispatch is guaranteed visible to `executeCommandsInBuffer` under `MTLDispatchTypeConcurrent`!
   - **Site C — Internal compute helpers (`ClearUnorderedAccessView*` etc.)**:
     - Verify whether any internal multi-dispatch compute helper assumes serial dispatch within one compute encoder; if so, emit `WmtcmdComputeMemoryBarrier` between dependent dispatches.

---

### Optimization 4: GPU-Direct Non-Readback Fence Signals (Safe `Arc<QueryValues>` + Decoupled Ring Sampling)
**Target files**: `src/d3d12/src/query_heap.rs`, `src/d3d12/src/encoder.rs`, `src/d3d12/src/list/copy.rs`, `src/d3d12/src/queue.rs`, `src/d3d12/src/queue/timestamp.rs`, `src/dxmt/src/settings.rs`
**Escape hatch**: `DXMT_D3D12_GPU_FENCE_SIGNAL=0` (default ON, `Flags::GPU_FENCE_SIGNAL`) restores the legacy behavior where `ring_sampling` increments `cpu_work` and defers all `MTLSharedEvent` signals to the host CPU completion thread.

#### Problem
Every frame in SMITE 2 records GPU timestamps via the shared `MTLCounterSampleBuffer` ring (`ring_sampling`). Currently, every ring sample calls `self.pool.owe(&mut inflight)` (`queue.rs:927,1054,1259,1277,1365,1383,1460,1540,1828`), which increments `self.pool.cpu_work`. Consequently, `Queue::signal` (`queue.rs:1843`) sees `owes == true` on virtually **every** `Signal` call and defers `MTLSharedEvent` signaling to the host `waiting_thread_loop` (adding `waitUntilCompleted` wakeup + thread scheduling + CPU signal roundtrip latency on every frame fence, even when no `ResolveQueryData` readback is pending).

However, `QueryHeap` currently owns `values: Vec<u64>` directly (`query_heap.rs:50`), and `InflightCommandBuffer.sample_values` stores raw `*mut u64` pointers into `heap.values` relying on deferred fence signals to keep the heap alive and to serialize cross-queue `EndQuery` → `ResolveQueryData`. Simply removing `pool.owe` without fixing `QueryHeap` ownership and cross-queue sync would introduce a single-queue UAF (destroying an unresolved `QueryHeap` after a GPU-direct fence fires) and a cross-queue data race (`Queue A: EndQuery + Signal` → `Queue B: Wait + ResolveQueryData`).

Meanwhile, we must **preserve** both `execute_commits_at_once` (commit `217d9b16`) and `execute_allocates_as_cpp` (zero steady-state heap allocations per `ExecuteCommandLists`).

#### Design *(our call: refcounted atomic `QueryValues` with per-heap pending counter rather than GPU `resolveCounters` blits)*
1. **Refcounted atomic `QueryValues` store (`query_heap.rs`, `encoder.rs`, `list/copy.rs`)**:
   - Replace `QueryHeap.values: Vec<u64>` with `values: Arc<QueryValues>`, where `QueryValues` holds:
     - `slots: Box<[AtomicU64]>` (exact same length as before, allocated once at `CreateQueryHeap`),
     - `pending: Mutex<u32>` + `cv: Condvar` (or `AtomicU32` fast-path + `Mutex`/`Condvar` slow-path when `pending > 0`) tracking how many in-flight ring-sampled command buffers across **all** queues still owe writes to this heap.
   - Store `(Arc<QueryValues>, u32 /* slot_index */)` on `EncoderSample` (or keep `value_index: u32` + retain unique `Arc<QueryValues>` handles on `Submission` and `InflightCommandBuffer`'s reused `Vec<Arc<QueryValues>>`, keeping steady-state `execute` allocation-free!).
   - Also hold `Arc<QueryValues>` on `TimestampResolve` / `InflightResolve` (eliminating raw `values: *const u64` pointers completely).
2. **Per-heap pending accounting for UAF + cross-queue safety (`queue.rs`, `queue/timestamp.rs`)**:
   - When `ring_sampling` records samples for a slot targeting a `QueryValues`, retain that `Arc<QueryValues>` once in `inflight.sample_heaps` (deduplicated per slot in a reused `Vec`) and increment `qv.pending` by `1` per retained slot entry.
   - In `waiting_thread_loop` (lines 338–382, which already run outside `if inflight.owes_cpu`):
     - Resolve the ring range and store each value via `qv.slots[slot_idx].store(val, Ordering::Release)`.
     - Decrement `qv.pending` for each entry in `inflight.sample_heaps` and notify `qv.cv.notify_all()` when `pending` reaches `0`, then clear `inflight.sample_heaps` (dropping the `Arc` references cleanly only **after** all writes finish).
   - Before executing each `InflightResolve` in `waiting_thread_loop`: if `r.query_values` is present and `r.query_values.pending > 0`, wait on `r.query_values.cv` until `pending == 0`, then load from `slots[idx].load(Ordering::Acquire)`.
3. **Decouple `ring_sampling` from `cpu_work` (`queue.rs`)**:
   - Track `owes_cpu` / `cpu_work` **only** for slots that must finish CPU work before a later `MTLSharedEvent` becomes visible:
     1. `!sub.timestamp_resolves.is_empty()` (`ResolveQueryData` copying into a CPU-readable `READBACK` / `CUSTOM` buffer — `queue.rs:738`),
     2. `Queue::wait` (`inflight.waits` — cross-queue `MTLSharedEvent` ordering when an upstream queue may have deferred CPU resolves — `queue.rs:1896`),
     3. `Queue::signal` when `owes == true` (`inflight.signals` — `queue.rs:1857`).
   - When `Flags::GPU_FENCE_SIGNAL` is enabled, do **not** call `self.pool.owe(&mut inflight)` at the `ring_sampling`-only call sites.
4. **Why this is 100% memory-safe and race-free**:
   - **Single-queue UAF impossible**: Even if the app calls `QueryHeap::Release()` immediately after a GPU-direct fence fires, `inflight.sample_heaps` holds `Arc<QueryValues>` alive until `waiting_thread_loop` finishes storing every timestamp.
   - **Cross-queue race impossible**: If Queue A runs `EndQuery(heap)` + GPU-direct `Signal(F, V)` and Queue B runs `Wait(F, V)` + `ResolveQueryData(heap)`, Queue B's `waiting_thread_loop` waits until `heap.values.pending == 0` (guaranteed to finish once Queue A's GPU cmdbuf completes and retires — zero deadlock because Queue A's cmdbuf does not depend on Queue B).
   - **Zero GPU overhead**: Avoids `MTLBlitCommandEncoder.resolveCounters` (which would add GPU blit passes) while eliminating CPU completion-thread roundtrips on every non-readback `Queue::signal`.
   - **`execute_commits_at_once` and `execute_allocates_as_cpp` preserved**: Immediate commit on `ExecuteCommandLists` is unchanged, and `InflightCommandBuffer`'s `Vec`s retain capacity across `clear_for_reuse()`.

---

### Optimization 5: Typed 32-bit UAV Lossless Compression + MetalFX Fast-Path (Dummy Blits & Depth Copy)
**Target files**: `src/dxmt/src/resource/texture_info.rs`, `src/dxmt/src/library/clear_uav.rs`, `src/d3d12/src/resource.rs`, `src/d3d12/src/device/temporal.rs`, `src/d3d12/src/list/upscale.rs`, `src/d3d12/src/queue.rs`, `src/dxmt/src/settings.rs` (plus `src/dxmt/dxmt_command.metal` only if fallback single-pass depth shader is needed)
**Escape hatches**:
- `DXMT_D3D12_UAV_LOSSLESS=0` (default ON, `Flags::UAV_LOSSLESS`) reverts typed 32-bit UAVs to uncompressed.
- `DXMT_D3D12_UPSCALE_FAST=0` (default ON, `Flags::UPSCALE_FAST`) restores MetalFX dummy sync blits and legacy `Depth32Float` staging copy.

#### Part 5A — Typed 32-bit UAV Lossless Compression *(our call: include `RG11B10_FLOAT` by routing lossless `ClearUavUint` through the native float view)*
- **Problem**: `dxmt_core::resource::texture_info::lossless` (`texture_info.rs:82-89`) unconditionally disables `WMT_TEXTURE_FLAG_LOSSLESS` on every 32-bit non-`R32` UAV texture (`RGBA8`, `BGRA8`, `RG11B10F`, `RGB10A2`), which are UE5's primary SceneColor / Velocity / GBuffer / Lighting UAV targets — forfeiting Apple GPU hardware bandwidth compression.
- **Why it existed + internal `ClearUav` trap**:
  1. When a 32-bit texture is created as `TYPELESS` (or castable to `R32_*`), a shader may write it through an `R32_*` view, corrupting lossless tile compression metadata (`setCompressionMode:1`).
  2. Additionally, DXMT's own `ClearUnorderedAccessViewUint` (`src/dxmt/src/library/clear_uav.rs:118-131`) internally casts `RG11B10_FLOAT` and `RGB9E5_FLOAT` textures to an `R32_UINT` view to write packed bits — which would corrupt lossless compression on `RG11B10_FLOAT` if left as-is!
- **Design**:
  1. **Typed 32-bit UAV eligibility (`d3d12/src/resource.rs::populate_texture_info_opt`)**:
     - When `Flags::UAV_LOSSLESS` is enabled, `settings().d3d12_compression == Compression::Default`, `uav == true`, `desc.format` is **typed** (`(fmt_desc.flag & MTL_DXGI_FORMAT_TYPELESS) == 0`), `info.pixel_format != WMT_PIXEL_FORMAT_RGB9E5_FLOAT`, and `!castable_formats_disable_lossless(desc.format, castable_formats)` (no cross-family casts possible under D3D12 rules): allow `WMT_TEXTURE_FLAG_LOSSLESS` (including `RG11B10_FLOAT`, `RGBA8_*`, `BGRA8_*`, `RGB10A2_*`).
     - Preserve existing `lossless()` behavior for D3D11, `TYPELESS` D3D12 UAVs, `RGB9E5_FLOAT`, and when `DXMT_D3D12_COMPRESSION=0` or `rt`.
  2. **Lossless-safe `ClearUnorderedAccessViewUint` on `RG11B10_FLOAT` (`src/dxmt/src/library/clear_uav.rs::begin_texture_u32`)**:
     - When `view_format == WMT_PIXEL_FORMAT_RG11B10_FLOAT` **and** `(texture.info().flags & WMT_TEXTURE_FLAG_LOSSLESS) != 0`: unpack the 11-bit (`r & 0x7ff`), 11-bit (`g & 0x7ff`), and 10-bit (`b & 0x3ff`) unsigned floating-point channel bit patterns (`e5m6` / `e5m5`, bias 15) to `[f32; 4]` (with `a = 0.0`) and dispatch via the native `RG11B10_FLOAT` float clear pipeline (`self.set_texture_pipeline(ctx, texture, view, false)` without re-typing `view` to `R32_UINT`)!
     - Every finite `RG11B10_FLOAT` bit pattern (including `0`, denormals, normals, and `+Inf`) round-trips bit-identically through `texture2d<float, access::write>`, while uncompressed textures (and all D3D11 callers) keep the existing `R32_UINT` path untouched.
  3. **Same-family UNORM→UINT views (`RGBA8_UNORM` → `RGBA8_UINT`, `RGB10A2_UNORM` → `RGB10A2_UINT`)**:
     - Same-layout pixel format families share Apple Silicon lossless tile compression compatibility; verify `ClearUnorderedAccessViewUint` round-trip correctness on lossless `RGBA8_UNORM`, `RGB10A2_UNORM`, and `RG11B10_FLOAT` textures directly on the M5 Pro GPU during QA. If hardware validation shows any issue with same-family UNORM→UINT writes under `setCompressionMode:1`, route lossless UNORM clears through the native float clear pipeline (`(c & mask) as f32 / mask as f32`) as well.

#### Part 5B — Eliminate MetalFX `begin`/`end_enc` Dummy `scratch_fill` Blit Encoders
- **Problem**: `queue.rs:1552-1605` and `1747-1795` bracket every `MTLCommandBuffer_encodeTemporalScale` / `encodeTemporalDenoisedScale` call with TWO extra `MTLBlitCommandEncoder` passes (`begin` and `end_enc`), each performing a dummy 4-byte `scratch_fill` solely to bridge `OrderState`'s fence ring with `scaler.fence`.
- **Design**:
  - Recall `MTLFXTemporalScalerBase.fence` semantics: MetalFX waits on `scaler.fence` at the start of its first internal encoder and updates `scaler.fence` at the end of its last internal encoder.
  - When `Flags::UPSCALE_FAST` is enabled:
    - **Case 1 (Zero dummy blits — common case)**: `commit.order.waits.len() == 1`, the upscale encoder is a full `join` (or `commit.order.frontier` contains only `fence` after `order()`), `first.start_of_encoder_sample_index == DONT_SAMPLE`, and `last.end_of_encoder_sample_index == DONT_SAMPLE`.
      - Wait: instead of allocating a separate `fence` via `order()` and burning `begin`/`end_enc`, reuse the single wait fence handle `wait_idx = commit.order.waits[0]` directly as the `fence` passed to `encodeTemporalScale` / `encodeTemporalDenoisedScale`, and update `OrderState` (`frontier = [wait_idx]`, `group_wait = wait_idx`, `fence_group[wait_idx] = group`, `list_fences[pos] = wait_idx`) — **both `begin` and `end_enc` disappear completely!**
      - Guard: only reuse `wait_idx` when `join == true` (so `frontier` was drained and no sibling encoder in the same group concurrently waits on `wait_idx` expecting pre-upscale completion!).
    - **Case 2 (Eliminate `end_enc` even when `begin` is needed)**: When `begin` is required (e.g., `waits.len() > 1`, `!join`, or `first.start_of_encoder_sample_index != DONT_SAMPLE`), have `begin` update `commit.order.fence_handles[fence]` directly instead of `scaler_fence`, pass `commit.order.fence_handles[fence]` to `encodeTemporalScale`, and **skip `end_enc` completely** whenever `last.end_of_encoder_sample_index == DONT_SAMPLE`!
    - **Case 3 (End timestamp attached)**: Only emit `end_enc` when `last.end_of_encoder_sample_index != DONT_SAMPLE`.

#### Part 5C — Eliminate MetalFX 2-Pass 4.9 MB Depth Copy (`D32_FLOAT_S8X24_UINT`)
- **Problem**: UE5's `SceneDepthZ` is `DXGI_FORMAT_R32G8X24_TYPELESS` (`WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8`). Currently `device/temporal.rs:375-379` forces `info.depth_format = WMT_PIXEL_FORMAT_DEPTH32_FLOAT`, causing `readable(&depth, info.depth_format)` (`list/upscale.rs:337`) to fail every frame and trigger a 2-pass `copy_reinterpret` (`Depth32Float_Stencil8 -> 4.9 MB temp staging buffer -> Depth32Float`) before every upscale!
- **Design (Zero-Copy First, Single-Pass Fallback)**:
  1. **Zero-copy direct depth**: In `device/temporal.rs::create_temporal_scaler` (and denoised scaler), when `Flags::UPSCALE_FAST` is enabled and the input depth format maps to `WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8`, attempt `acquire_temporal_scaler` with `depth_format = WMT_PIXEL_FORMAT_DEPTH32_FLOAT_STENCIL8` first.
     - If MetalFX succeeds (expected on macOS Apple Silicon — verify at build/test time with both `MTLFXTemporalScaler` and `MTLFXFrameInterpolator`!), `readable(&depth, info.depth_format)` returns `true` whenever `depth` has `SHADER_READ` usage and **100% of the depth copy + blit encoder + 4.9 MB temp buffer is eliminated**!
  2. **Automatic fallback**: If `acquire_temporal_scaler` returns `None` for `Depth32Float_Stencil8` (or if `MTLFXFrameInterpolator` rejects `Depth32Float_Stencil8` when framegen is active, or if an app passes `R32_TYPELESS`/`R32_UINT`/`R32_FLOAT` into a `Depth32Float` scaler):
     - Fall back cleanly to `depth_format = WMT_PIXEL_FORMAT_DEPTH32_FLOAT` (or `WMT_PIXEL_FORMAT_R32_FLOAT` if MetalFX accepts `R32Float` for compute write).
     - When a depth copy IS still required (fallback path or missing `SHADER_READ`), replace the 2-pass staging-buffer `copy_reinterpret` with a single-pass GPU copy (1-pass compute kernel writing `R32Float` or 1-pass fullscreen depth-write render pass writing `Depth32Float`) if fallback is exercised in SMITE 2; if zero-copy `Depth32Float_Stencil8` succeeds on M5 Pro, keep the fallback minimal and clean (no unnecessary dead shader code).
     - **Note for builder**: Verify `MTLFXTemporalScalerDescriptor` + `MTLFXFrameInterpolatorDescriptor` acceptance of `MTLPixelFormatDepth32Float_Stencil8` directly on the M5 Pro during implementation before writing any fallback shader.

---

### Optimization 6: Compute PSO `maxTotalThreadsPerThreadgroup = X * Y * Z`
**Target files**: `src/winemetal/unix/src/g4.rs`, `src/winemetal/sys/src/lib.rs`, `src/d3d12/src/pipeline/compute.rs`, `src/dxmt/src/settings.rs`
**Escape hatch**: `DXMT_D3D12_MAX_THREADS_HINT=0` (default ON, `Flags::MAX_THREADS_HINT`) skips setting `maxTotalThreadsPerThreadgroup`.

#### Problem
Apple's Metal shader compiler defaults `MTLComputePipelineDescriptor.maxTotalThreadsPerThreadgroup` to `1024` (maximum hardware threadgroup size) even when an HLSL compute shader declares `[numthreads(8, 8, 1)]` (64 threads) or `[numthreads(64, 1, 1)]`. Because the compiler assumes up to 1024 threads may coexist in one threadgroup, it aggressively limits per-thread registers and/or spills registers to device memory, reducing SIMD occupancy and ALU throughput on Apple Silicon.

#### Design
1. **Zero wire ABI break**: Keep `WMTComputePipelineInfo` strictly 32 bytes (`winemetal/wire/src/layouts.rs:69-77` untouched).
2. **Native-only `winemetal` entry point**:
   - In `src/winemetal/unix/src/g4.rs`, factor the descriptor setup out of `mtl_device_new_compute_pipeline_state` into a shared helper `create_compute_pso(device, info, max_threads: u32) -> (u64, u64)`.
   - When `max_threads > 0`, call `descriptor.setMaxTotalThreadsPerThreadgroup(usize::try_from(max_threads.min(1024)).unwrap_or(1024))` (note: check `device.maxThreadsPerThreadgroup` or clamp safely to `1..=1024`, and only set when `max_threads <= 1024` — if `X * Y * Z == 0` or `> 1024`, leave Metal's default untouched).
   - Export `#[unsafe(no_mangle)] pub unsafe extern "C-unwind" fn wmt_native_new_compute_pipeline_state(device: u64, info: *const WMTComputePipelineInfo, max_threads: u32, err_out: *mut u64) -> u64` in `g4.rs` (matching `native_win32.rs`'s `wmt_native_*` native export pattern).
   - Declare `wmt_native_new_compute_pipeline_state` in `src/winemetal/sys/src/lib.rs` inside the existing `#[cfg(not(windows))] unsafe extern "C-unwind"` block (and add the corresponding ABI check / stub in `winemetal/unix` and `d3d12` unit tests).
3. **Call site in `d3d12/src/pipeline/compute.rs`**:
   - Compute `total_tg = threadgroup_size.width * threadgroup_size.height * threadgroup_size.depth`.
   - When `Flags::MAX_THREADS_HINT` is enabled and `total_tg` is in `1..=1024` (and `#[cfg(not(windows))]`), call `wmt_native_new_compute_pipeline_state` for both the primary compute PSO (`initialize_compute`) and the lazy ICB compute PSO (`icb_pso_handle`).
   - When disabled (or on Windows PE target), call `MTLDevice_newComputePipelineState` as before.
   - Because this operates at `MTLComputePipelineDescriptor` creation time on already-compiled AIR metallibs, **zero shader cache invalidation** occurs.

---

## 6. Verification Criteria

1. **Static & lint gates (DXMTRS)**:
   - `tools/audit.sh` passes with 0 errors.
   - `cargo fmt --all -- --check` passes.
   - `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings` passes with 0 warnings.
2. **Unit tests (DXMTRS)**:
   - `cargo test -p d3d12` (all existing + new Wave 2 tests covering extended render-pass merging, SRV depth hazard refusal, resolve folding, overlap+merge fence dependency union & intra-merge exclusion, `pre_tail` distinct fence, concurrent compute `memoryBarrier` emission, GPU-direct fence signal vs `ResolveQueryData` deferral, typed vs typeless 32-bit UAV lossless, MetalFX fence fast-path, `maxTotalThreadsPerThreadgroup` clamping/forwarding).
   - `cargo test -p dxmt-core` and `cargo test -p winemetal` and `cargo test -p winemetal-unix --features native`.
3. **Host native build & deploy**:
   - `vm/dxmt-native/build.sh` builds cleanly into native macOS dylibs (`d3d12.dylib`, `dxmt.dylib`, `winemetal.dylib`, etc.).
   - Copy updated `dxmt/*.dylib` into `/Users/chad/Library/Application Support/MacNeutron/vm/dxmt/` (leaving `tools.identity`, `dxmt-translator`, and `/Applications/MacNeutron.app` untouched).
4. **Live SMITE 2 verification (Jungle Practice)**:
   - Visual check: zero corruption on decals, translucency, shadows, UI, MSAA resolves, or MetalFX upscaling.
   - Telemetry check (`PEX_Timeline_*.csv`):
     - `0` stalls/freezes.
     - Jungle Practice `GPUTime < 8.33 ms`, sustaining `120 fps` cap across normal views.
   - If any visual glitch or unexpected GPU time appears, bisect cleanly using the six `DXMT_D3D12_*` escape hatches.

---

## 7. What's Left to the Builder

- Exact struct field layout / helper decomposition inside `d3d12/src/queue/{merge,order}.rs`, `d3d12/src/list/barrier.rs`, and `winemetal/unix/src/g4.rs` (including whether `MergePlan` stores `(ptr, list_idx)` tuples or a parallel `Vec<usize>`).
- Exact `Flags` bit assignments in `dxmt_core::settings::Flags` (widening `u16` to `u32` if flag count exceeds 16, keeping `settings/tests.rs` updated).
- Checking on the live M5 Pro whether `MTLFXTemporalScalerDescriptor` + `MTLFXFrameInterpolatorDescriptor` accept `MTLPixelFormatDepth32Float_Stencil8` directly, and only adding a single-pass depth copy shader in `dxmt_command.metal` if the zero-copy path is rejected on M5 Pro.
- Checking whether `ClearUnorderedAccessView*` or other internal compute encoders in `d3d12` issue multi-dispatch dependent chains within one compute encoder (and inserting `WmtcmdComputeMemoryBarrier` if any do).
- Checking whether `MTLDevice.maxThreadsPerThreadgroup` or `1024` is the exact clamp bound (note: on Apple Silicon GPUs `maxThreadsPerThreadgroup` is `1024` across all M-series chips, and D3D12 `D3D11_CS_THREAD_GROUP_MAX_THREADS_PER_GROUP` is `1024`).
- Deciding exact unit test structure and helper fixtures across `queue/merge/tests.rs`, `queue/order/tests.rs`, `queue/tests.rs`, `list/barrier/tests.rs`, `resource/tests.rs`, and `pipeline/compute/tests.rs`.
