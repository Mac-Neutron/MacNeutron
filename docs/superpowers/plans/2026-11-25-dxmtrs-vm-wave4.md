# DXMTRS + VM Bridge Wave 4 Implementation Plan

> **For agentic workers:** Track 1 (`build/wine-arm64-src/dxmt`) and Track 2 (`MacProton/vm/{metal,d3d,guest}`) modify completely disjoint trees and execute in parallel. Every Critical/Major/Minor finding from the Builder Check Review is mandatory. Do NOT run `git commit` or `git push`.

**Goal:** Eliminate the 3 live-measured SMITE 2 bottlenecks (`42.2` CBs/f + `24.1/f` CPU-deferred fences + timestamp wraparound; `65–104/f` full GPU joins + `71/f` null encoders + `7/f` Lobby refused clear folds; `490/f` VM exits + `308/f` global `submit_lock` drains) to achieve locked 120 fps (`GPUTime < 8.33 ms`, `RenderThreadTime < 8.33 ms`) with **zero Linux VM EROFS disk-image rebuilds**.

**Design Spec:** [2026-11-25-dxmtrs-vm-wave4-design.md](file:///Users/chad/Documents/MacProton/docs/superpowers/specs/2026-11-25-dxmtrs-vm-wave4-design.md)

---

## Track 1: DXMT (`build/wine-arm64-src/dxmt`)

### Step 1.0: Wave 4 Kill-Switch Flags (`src/dxmt/src/settings.rs`)
- Add 3 flags to `Flags`:
  - `GPU_TIMESTAMPS = 1 << 22` (`DXMT_D3D12_GPU_TIMESTAMPS`, default ON unless `"0"`)
  - `SIGNAL_TIMELINE = 1 << 23` (`DXMT_D3D12_SIGNAL_TIMELINE`, default ON on `#[cfg(not(windows))]` unless `"0"`, OFF on `#[cfg(windows)]`)
  - `ORDER_PRECISE = 1 << 24` (`DXMT_D3D12_ORDER_PRECISE`, default ON unless `"0"`)
- Add unit tests in `src/dxmt/src/settings.rs` (or its `tests` module) verifying defaults and `=0` overrides.

### Step 1.1 (Task 1): 100% GPU `ResolveQueryData(TIMESTAMP)` + Wraparound Fix
**Files:**
- `src/dxmt/dxmt_command.metal` (+ `src/dxmt/src/library.rs`)
- `src/d3d12/src/device.rs`
- `src/d3d12/src/query_heap.rs`
- `src/d3d12/src/encoder.rs`
- `src/d3d12/src/list/copy.rs`
- `src/d3d12/src/queue/timestamp.rs`
- `src/d3d12/src/queue.rs`

**Implementation checklist:**
1. **`dxmt_command.metal` + `library.rs`**:
   - Add `struct TimestampScatterEntry { uint32_t ring_slot; uint32_t dst_slot; uint64_t dst_gpu_addr; };` and `[[kernel]] void dxmt_scatter_timestamps(...)` using C-style `(device uint64_t*)` cast, `dst_gpu_addr != 0ULL` guard, and `v == ~0ULL || v < prev` monotonicity clamping.
   - Add helper on `dxmt_core::library::Library` (or `Device`) to lazily compile & cache the `dxmt_scatter_timestamps` `MTLComputePipelineState` via `MTLDevice_newComputePipelineState`.
2. **`query_heap.rs` + `device.rs`**:
   - Store `pub results_gpu_address: u64` (from `info.gpu_address` populated by `MTLDevice_newBuffer`) and `pub count: u32` on `QueryHeap`.
   - Add lazy device-owned 16-byte `STORAGE_MODE_PRIVATE | HAZARD_TRACKING_MODE_UNTRACKED` scratch buffer for `end_timestamp` dummy fills when `!fold_timestamps`.
3. **`queue/timestamp.rs` + `queue.rs`**:
   - Dynamic `ring_cap: u32` (target `8192`, fallback `4096`) on `TimestampState` and `InflightCommandBuffer`; replace EVERY hardcoded `TIMESTAMPS_PER_BUFFER` on the queue ring path with `ring_cap`.
   - Lazily allocate `ring_resolved: Option<Obj>` (`ring_cap * 8`, `PRIVATE | UNTRACKED`) and `monotonic_ts: Option<Obj>` (8 bytes, `PRIVATE | UNTRACKED`, zero-filled once via blit on first use).
   - Add `flushed_cursor: u64`, `pending_scatter: Vec<PendingScatter>`, `sample_fences: Vec<u16>` on `CommitState` / `TimestampState`.
   - Implement `flush_ring_to_results()`:
     - Resolve `[flushed_cursor, ring_next)` mod `ring_cap` (1 or 2 `WmtcmdBlitResolvecounters` calls) in a blit encoder waiting on deduplicated `sample_fences` (targeted, NOT full join!).
     - Encode `dxmt_scatter_timestamps` compute encoder via `WmtcmdCompute*` + `MTLComputeCommandEncoder_encodeCommands`:
       - Wait on `blit_fence` + any `OrderState` `last_blit_reader[results_key]` / `last_writer[results_key]` for every touched `results_key` (WAR protection!).
       - Call `WmtcmdComputeUseresource(results_handle, WMT_RESOURCE_USAGE_WRITE)` for every unique `results_handle` and push unique `results_obj` into `inflight.retained`.
       - For `count <= 256` (`<= 4096 B`), pass entries inline via `WmtcmdComputeSetbytes` (zero buffer allocation); for `count > 256`, allocate a fresh host-malloc-backed `STORAGE_MODE_SHARED` buffer (`info.memory != NULL`, bypassing VM guest arena) retained on `inflight` until CB retirement!
       - Update `OrderState`: `last_writer[results_key] = scatter_fence` (and clear `last_blit_reader[results_key]`).
   - Invoke `flush_ring_to_results()` at ALL 3 points:
     1. Before encoding `commit.merge.deferred` in `EncoderType::Render` arm (`queue.rs:1432`) if any deferred blit has `query_resolve_only`.
     2. Before encoding `EncoderType::Blit` (`queue.rs:1463`) if `query_resolve_only`.
     3. End of `Queue::execute` **AFTER** `flush_pending(..., &LoneReason::End)` (`queue.rs:2104`).
   - Deadlock-safe ring-full guard: if `ring_next - ring_done >= ring_cap - 64`, first wait for already-committed CBs (`ring_done < inflight.sample_first`); if the current uncommitted CB holds `>= ring_cap - 64` samples, call `flush_ring_to_results()`, commit current CB, open a fresh CB, then wait on `ring_cv`.
   - In `waiting_thread_loop` (`queue.rs:371-414`): when `inflight.gpu_timestamps == true`, skip `MTLCounterSampleBuffer_resolveCounterRange` and `qv.store(...)`, **but ALWAYS advance `self.pool.ring_done` and notify `ring_cv`**; never call `self.pool.owe(&mut inflight)` under `GPU_TIMESTAMPS`.
   - CPU fallback (`DXMT_D3D12_GPU_TIMESTAMPS=0`): split `resolves_in_flight` from deferred signals so `cpu_work > 0` does not cascade; sanitize `u64::MAX` / non-monotonic values in `waiting_thread_loop`; split GPU-event-forwarded stats cleanly.
4. **`list/copy.rs`**:
   - In `end_timestamp`: use device scratch buffer for dummy fill; attach `results_obj`, `results_gpu_address`, `results_key` to `EncoderSample`.
   - In `resolve_query_data`: when `Flags::GPU_TIMESTAMPS && query_type == TIMESTAMP && !heap.counters.is_empty() && heap.results.is_some()`:
     - Do NOT push `timestamp_resolves` or set `custom_resolves`, do NOT emit blanket `alloc.barrier(true, &[])`.
     - Mark `query_resolve_only = true`, record `results_key` in `BlitEncoderData::reads`, retain `Obj::retain(results_handle)` on `BlitEncoderData` -> `inflight.retained`.
     - Emit bulk `WmtcmdBlitCopyFromBufferToBuffer` + per-alias 8-byte copies using full flat `alias * 8` (bounds-checked `alias < heap.count`, NOT `% TIMESTAMPS_PER_BUFFER`!).
   - Leave `OCCLUSION`/`BINARY_OCCLUSION`/`PIPELINE_STATISTICS`/`COPY_QUEUE_TIMESTAMP` untouched.
5. **Wraparound fixes**:
   - In `queue.rs:1337-1345`: suppress `early` vertex fence (`early = NO_FENCE`, `group_wait = fence`) whenever a render pass has `end_of_fragment_sample_index != DONT_SAMPLE`.
   - In `queue.rs:1158` / `queue/timestamp.rs:221`: whenever `take_start` folds a pending sample onto an encoder, wait on `prev_encoder_fence` (single-fence wait, NOT full join).

### Step 1.2 (Task 2): Per-Queue `MTLSharedEvent` Timeline + Zero-CB `Queue::Signal` + Empty-List Skip
**Files:**
- `src/winemetal/unix/src/native_win32.rs`
- `src/winemetal/sys/src/lib.rs`
- `src/dxmt/src/fence.rs`
- `src/d3d12/src/queue.rs`

**Implementation checklist:**
1. **Native-only shared-event callback export (zero wire ABI change)**:
   - In `winemetal/unix/src/native_win32.rs`: add `#[unsafe(no_mangle)] pub unsafe extern "C" fn wmt_native_notify_shared_event(shared: u64, value: u64, cb: extern "C" fn(*mut c_void), ctx: *mut c_void)` (using a lazily created `OnceLock` `MTLSharedEventListener` backed by a `QOS_CLASS_USER_INTERACTIVE` serial `dispatch_queue_t`, calling `-[MTLSharedEvent notifyListener:atValue:block:]`).
   - Declare in `winemetal/sys/src/lib.rs` under `#[cfg(not(windows))]` (alongside `wmt_native_new_compute_pipeline_state`).
2. **`Fence::Generation` (`src/dxmt/src/fence.rs`)**:
   - Refactor `Generation` into `#[derive(Clone)] pub struct Generation(Arc<GenerationInner>)` holding `shared: Obj`, `gpu: Obj`, `signal_lock: Mutex<u64>`, and `timeline_aliases: Mutex<TimelineAliasState>`.
   - Implement `Generation::advance_shared(&self, value: u64)` (strictly monotonic under `signal_lock`, prunes `alias_val <= value`).
   - Implement `record_timeline_alias(value, Arc<Obj>, target_t)` and `lookup_timeline_alias(wait_val) -> Option<(Arc<Obj>, u64)>` with the **single-signaler guard** (if >1 distinct `timeline.handle()` has pending aliases on this `Generation`, return `None`).
   - Route CPU `Fence::signal` through `generation.advance_shared(value)`, and skip `self.forward()` when `Flags::SIGNAL_TIMELINE` is enabled!
3. **`Queue` (`src/d3d12/src/queue.rs`)**:
   - Add `timeline: Option<Arc<Obj>>` on `Queue` (created via `MTLDevice_newSharedEvent` only when `mtl_queue.is_some()` — keeps `None` in unit tests!) and `timeline_value: u64` on `CommitState`.
   - Empty-list skip at top of `Queue::execute`: if `!commit.open && commit.pending_waits.is_empty()` and all lists have 0 non-null encoders and 0 `timestamp_resolves`, return immediately.
   - Encode `MTLCommandBuffer_encodeSignalEvent(cb, tl.handle(), ++commit.timeline_value)` right before `MTLCommandBuffer_commit` on EVERY committed CB (`execute`, `present_frame`, `signal` fallback).
   - Drain `commit.pending_waits` via `MTLCommandBuffer_encodeWaitForEvent` in **ALL 3** commit paths (`execute`, **`present_frame` right after `open_cmdbuf`**, `signal` fallback)!
   - `Queue::signal`: when `SIGNAL_TIMELINE` is ON, `timeline.is_some()`, `!commit.open`, `cpu_work == 0`, `pending_waits.is_empty()`:
     - If `t == 0 || signaledValue(tl) >= t`: `generation.advance_shared(value)` immediately (0 CBs).
     - Else: `record_timeline_alias(value, tl, t)` + `wmt_native_notify_shared_event(tl, t, on_timeline_fire, ctx)` (0 CBs!).
     - If `!pending_waits.is_empty() && cpu_work == 0`: open 1 CB, drain `pending_waits`, signal `tl = ++T`, commit, attach listener to `(tl, T)`.
   - `Queue::wait`: check `signaledValue(shared) >= value`; under `SIGNAL_TIMELINE`, check `lookup_timeline_alias(value)`: elide if same queue & `t <= commit.timeline_value`, elide if `signaledValue(tl) >= t`, else push `(tl, t)` to `pending_waits` (or `(shared, value)` if `None`).
   - Route `waiting_thread_loop` (`queue.rs:483`) through `d.generation.advance_shared(d.value)`.

### Step 1.3 (Task 3): Cross-List Bindless-Sound `OrderState` + Drop `Null` Sentinel + Lobby Clear Fold
**Files:**
- `src/d3d12/src/descriptor_heap.rs`
- `src/d3d12/src/encoder.rs`
- `src/d3d12/src/allocator.rs`
- `src/d3d12/src/list/state.rs`
- `src/d3d12/src/list/submission.rs`
- `src/d3d12/src/list/barrier.rs`
- `src/d3d12/src/list/copy.rs`
- `src/d3d12/src/list/upscale.rs`
- `src/d3d12/src/queue/merge.rs`
- `src/d3d12/src/queue/order.rs`
- `src/d3d12/src/queue.rs`

**Implementation checklist:**
1. **Lobby clear fold fix**:
   - Thread `placed_heap: *const c_void` from `Resource` -> `RenderTargetDesc` -> `ClearEncoderData`.
   - Separate non-global aliasing barriers (`!(before.is_null() && after.is_null())`) into `sub.barrier_aliasing`; keep `GlobalBarrier` (`Aliasing(NULL, NULL)`) opaque/blocking! Stop pushing `ptr::null()` into `sub.barrier_names` for `UAV(NULL)` and non-global `Aliasing(before, after)`.
   - Update `MergePlan::resolve_crossable` to check `sub.barrier_aliasing` for `src`/`dst`.
   - Update `clear_target()` in `queue/merge.rs` to allow folding across `UAV(NULL)` and safe non-global `Aliasing` (checking `skipped_other_clears` + `placed_heap` non-overlap).
2. **Drop `Null` sentinel safely across all 5 `Allocator` sites**:
   - Add `recording: bool` and `encoder_first: *mut EncoderData` on `Allocator`; change `encoder_lists: Vec<*mut EncoderData>`; assign `list.submission.entry = first` in `submission::finish()`.
   - Null-guard `invalidate_current_pass` and run `decide_inner` even when `encoder_last.is_null()`; handle leading clears (`clears_from.is_null()`) in `fold_clears` updating `encoder_first` and `encoder_lists.last_mut()`.
   - Fix `writes_unknown`: record `self.writes(...)` in BOTH `set_color_attachment` & `set_depth_stencil_attachment` in `SimpleCommandContext::start_render_pass`; set `base.writes_unknown = false` in `TemporalUpscale` & `TemporalDenoisedUpscale`.
3. **Bindless-sound transitive-DAG `OrderState`**:
   - Raise `FENCE_COUNT = 512`; add `fence_seq`, `last_join_seq`, `slot_seq: [u64; FENCE_COUNT]` with exact O(1) slot-wraparound full-join guard (`slot_seq[slot] >= last_join_seq`).
   - Add `EncoderClass` (`Render`, `RenderUav`, `Compute`, `Blit`), `RenderEncoderData::dsv_read`, `BlitEncoderData::{reads: [*const c_void; 8], read_count: u8, reads_unknown: bool}`, and read explicit sources from `ResolveEncoderData` / `TemporalUpscale*EncoderData`.
   - Record ordered `BarrierEvent`s (`Transition`, `Uav`, `Opaque`) in `Submission::barrier_events`.
   - Implement transitive `FrontierEntry { fence, seq, cov: [u64; 4] }` + persistent resource-keyed maps (`last_writer`, `last_dsv_reader`, `last_blit_reader`, `pending_war`, `active_raw`, `active_uav_raw`, `active_uav_war`) — NEVER clearing `active_*` on a single non-join consumer!
   - Include ALL D3D12 read states in WAR (`DEPTH_READ`, `COPY_SOURCE`, `RESOLVE_SOURCE`, `PIXEL_SRV`, `NON_PIXEL_SRV`, `VERTEX_AND_CONSTANT_BUFFER`, `INDEX_BUFFER`, `INDIRECT_ARGUMENT`, `SHADING_RATE_SOURCE`).
   - Under `Flags::ORDER_PRECISE`, remove `m_list != i => strict = true` (`queue.rs:1248`) and `f.clear_list != i => folded_join = true` (`queue.rs:1065`).

### Step 1.4: Track 1 Verification
- Run `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer sh ./tools/audit.sh` (use `--update-derives` if needed).
- Run `cargo +nightly-2026-10-30 fmt --all -- --check`.
- Run unit tests for `dxmt-core`, `d3d12`, `winemetal` (and `winemetal --features native`), adding comprehensive unit tests for Tasks 1, 2, and 3!

---

## Track 2: `vm/d3d`, `vm/metal`, `vm/guest` (`MacProton`)

### Step 2.1 (Task 4): Host `macneutron-vm` Contention & Submit-Drain Fixes (Tier 1)
**Files:**
- `vm/metal/host/executor.h`
- `vm/metal/host/executor.c`
- `vm/d3d/host/dispatch.c`
- `vm/d3d/host/events.c`

**Implementation checklist:**
1. **`executor.h` + `executor.c`**:
   - Add `int (*needs_drain_others)(uint32_t op);` to `struct mn_executor_hooks` (NULL => default `1`).
   - In `executor.c:563-590`: check `needs_drain_others(op)` **BEFORE** acquiring `submit_lock`; when `0`, skip `submit_lock` and `drain_others`, while still bracketing with `in_queue_op = 1` / `queue_op_end` so concurrent `drain_others(r, include_queue_ops=0)` doesn't spuriously block!
   - Convert `rings_lock` from `pthread_mutex_t` to `pthread_rwlock_t` across ALL 6 lock sites (`460` wrlock, `471` wrlock; `529`, `613`, `790`, `801` rdlock) + init/destroy.
2. **`dispatch.c`**:
   - Implement `mn_d3d_needs_drain_others(uint32_t op)` returning `0` for `ID3D12CommandQueue::Signal` and `ID3D12CommandQueue::Wait` (wire into `mn_executor_hooks`).
   - Precompute `static uint8_t has_handle_out[MN_D3D_CALLS]` in `init_tables()`.
3. **`events.c`**:
   - 256-bucket hash chains (`fence_bucket(obj)`) for `fences` lookup in `mn_d3d_fence_relay` & `mn_d3d_event_relay_multi`.
   - Doubly-linked `e->relays` (`prev`/`next`) for O(1) `disarm_locked`.
   - Make `r->e` `_Atomic(struct mn_event *)` with fast-skip in `end()` when `atomic_load_explicit(&r->e, memory_order_acquire) == NULL`.
   - **UAF safety ordering**: in `mn_d3d_events_end`, save `next = r->next` and zero `r->prev = r->next = NULL` **before** `atomic_store_explicit(&r->e, NULL, memory_order_release)`; in `disarm_locked`, finish all unlinking **before** storing `r->e = NULL`.

### Step 2.2 (Task 5): Guest PE `mnd3d.dll` Fixes, Race-Free CPU-Heap Tracking, Proxy Caching & Zero-EROFS Hook (Tier 2)
**Files:**
- `vm/d3d/rules.txt` (**ONLY `wrap` additions — MUST NOT alter `d3d-gen/{calls,ifaces,convert32}.c`!**)
- `vm/d3d/guest/proxy.cpp` (+ `vm/d3d/guest/mnd3d.h` if needed for internal helpers)
- `vm/d3d/guest/prefix.sh`
- `vm/guest/run-game.sh`
- `vm/d3d/tests/loopback.cpp` (or loopback test suite)

**Implementation checklist:**
1. **`CopyDescriptors` bug fix + 2-counter packed-atomic CPU-heap tracking (`proxy.cpp`)**:
   - Fix `proxy.cpp:1773`: `dst ? span_of(dst[i].ptr, dst_sizes ? dst_sizes[i] : 1, type) : nullptr`; skip `count == 0` ranges; early-return `CopyDescriptorsSimple` when `num == 0`.
   - Implement `g_epoch_seq` (`fetch_add(1, seq_cst)` BEFORE handoff/submit in `mn_d3d_call_with`), `g_drained_epoch` (monotonically raised to `my_ep` AFTER return), compact `uint16_t my_tid()` (`0xFFFF = MULTI_THREAD`), and packed `std::atomic<uint64_t> writer_state / reader_state` on `heap_span`.
   - Update `create_cbv`/`create_srv`/`create_uav`/`create_sampler`, `copy_descriptors`/`copy_descriptors_simple` (handling BOTH `src` and `dst` CPU-only heaps + shader-visible `src` handoff), AND wrap `ID3D12GraphicsCommandList::ClearUnorderedAccessViewUint`/`Float` (preserving `mn_d3d_record`'s `rec->recorder` check ORed with CPU UAV heap dirty check!).
2. **Root-`mn_obj` `PrivateData` across all 6 interfaces (`rules.txt` + `proxy.cpp`)**:
   - Add `wrap` for `GetPrivateData`, `SetPrivateData`, `SetPrivateDataInterface` on `ID3D12Object`, `IDXGIObject`, `ID3D11Device`, `ID3D11DeviceChild`, `ID3D10Device`, `ID3D10DeviceChild`.
   - Share one store on the root `mn_obj`, matching `dxmt/src/util/src/private_data.rs:56-124` exactly, releasing overwritten/erased/destroyed COM interfaces **outside `o->m`**.
3. **`ID3D12CommandQueue::GetDesc` (`rules.txt` + `proxy.cpp`)**:
   - Add `wrap`, implement widl aggregate-return signature `static D3D12_COMMAND_QUEUE_DESC *STDMETHODCALLTYPE queue_desc(mn_proxy *This, D3D12_COMMAND_QUEUE_DESC *ret)` lazy-caching the first host call.
4. **D3D11 + D3D12-safe `IDXGISwapChain` caching (`rules.txt` + `proxy.cpp`)**:
   - Add `wrap` for `GetBuffer`, `GetCurrentBackBufferIndex`, `GetLastPresentCount`, `GetFullscreenState` (and `D3D11CreateDeviceAndSwapChain` if not already wrapped).
   - Distinguish D3D12 vs D3D11 via `o->pace && o->pace->queue != nullptr`.
   - `GetBuffer`: null-guard `out`; serve hits via `mn_px_QueryInterface(cached_proxy, riid, out)`; swap & release cached buffers **outside `o->m`** BEFORE `ResizeBuffers`/`ResizeBuffers1` and on `mn_obj` destroy.
   - `Present`/`Present1`/`ResizeBuffers`/`ResizeBuffers1`: honor `count == 0`, update `buffer_count` only when `SUCCEEDED(hr) && count != 0`, increment `present_count` only when `SUCCEEDED(hr) && !(flags & DXGI_PRESENT_TEST)` (and `hr != DXGI_STATUS_OCCLUDED` for D3D11); D3D11 `GetCurrentBackBufferIndex()` always returns `0`.
   - `GetFullscreenState`: support nullable `pFullscreen`/`ppTarget`; start unknown; cache **only windowed (`!fullscreen`) state**; invalidate on `SetFullscreenState`, `ResizeTarget`, and `replay()`.
5. **Zero-EROFS staging hook (`prefix.sh`, `run-game.sh`)**:
   - `vm/d3d/guest/prefix.sh`: `mn_d3d_root=${MN_D3D_ROOT:-/opt/mn-wine/lib/wine/mn-d3d}` and match `*/mn-d3d/*`.
   - `vm/guest/run-game.sh:147`: prefer `/mnt/share/bin/mn-d3d/prefix.sh` (with `MN_D3D_ROOT=/mnt/share/bin/mn-d3d`) when `/mnt/share/bin/mn-d3d/x86_64-windows/mnd3d.dll` exists.

### Step 2.3: Track 2 Verification
- Regenerate `vm/d3d` generated sources and verify **zero diff** on `d3d-gen/calls.c`, `d3d-gen/ifaces.c`, and `d3d-gen/convert32.c`!
- Add unit/loopback tests for every Track 2 change and run:
  - `sh vm/d3d/build-guest.sh`
  - `sh vm/d3d/loopback-gate.sh`
  - `sh vm/host/build.sh`

---

## Final Integration, Review & Live Verification (Main Orchestrator)
1. Run whole-branch Wave 4 code review subagent (`research`) across both repos, fix any Critical/Major/Minor findings.
2. Personally run ALL automated gates (DXMT `audit.sh`, `fmt`, `clippy`, all cargo tests; `vm/d3d` zero-diff check on `calls.c`/`ifaces.c`/`convert32.c`, `build-guest.sh`, `loopback-gate.sh`, `vm/host/build.sh`).
3. Build & run live M5 Pro `MTL_DEBUG_LAYER=1` probe (`wave4_gpu_probe.mm`) verifying 0 Metal Debug Layer warnings/errors.
4. Build Wave 4 `p` DXMT dylibs (`MACNEUTRON_PROFILE=p sh vm/dxmt-native/build.sh`), back up live `macneutron-vm.app` and `run-game.sh`, stage all 4 artifacts (`dxmt/*.dylib`, `macneutron-vm.app`, `run-game.sh`, `share/bin/mn-d3d/{prefix.sh,x86_64-windows/*.dll,i386-windows/*.dll}`).
5. Hand off to user for live SMITE 2 120 fps test!
