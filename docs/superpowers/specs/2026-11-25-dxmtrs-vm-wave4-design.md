# DXMTRS + VM Bridge Wave 4 Optimization Design (Measured-Data Strike)

**Date:** 2026-11-25
**Status:** Revised after Builder Check Review (all 12 Critical, 9 Major, and 5 Minor findings resolved)
**Target:** Lock **120 fps (`GPUTime < 8.33 ms`, `RenderThreadTime < 8.33 ms`)** across Lobby and heavy Jungle Practice angles in SMITE 2 (UE5.5 D3D12, `MACNEUTRON_VM_D3D=forward`, `MACNEUTRON_DLSS=1`, DLSS Balanced `1485x836 -> 2560x1440`, `FloatRGBA`, 18-core Apple M5 Pro, macOS 27.2) with **zero Linux VM EROFS disk-image rebuilds**.

---

## 1. Live Measured Baseline (`DXMT_STATS=1` + `MACNEUTRON_VM_D3D_TRACE=1`)

From the 1-minute SMITE 2 capture (`10,710` frames; `/tmp/dxmt-stats/stats.txt`, `traces/d3d-guest.1716.txt`, `traces/d3d-host.txt`, `PEX_Timeline_b592ecaf`):

| Metric | Lobby (`112–113 fps`) | Jungle Practice Heavy (`114–115 fps`) |
|---|---:|---:|
| `GPUTime` (UE5) | `8.90–9.15 ms` (`+0.57–0.82 ms` over 8.33) | `8.53–8.80 ms` (`+0.20–0.47 ms` over 8.33) |
| `RenderThreadTime` (UE5) | `9.42–9.78 ms` (`+1.09–1.45 ms` over 8.33) | `9.31–9.95 ms` (`+0.98–1.62 ms` over 8.33) |
| `RHIThreadTime` (UE5) | `7.31–7.79 ms` | `6.63–6.88 ms` |
| `command buffers committed` | **`39.0 / frame`** (`9.6` exec, `28.6` signal, `1` present) | **`42.2 / frame`** (`10.6` exec, `30.5` signal, `1` present) |
| `fence signals deferred to the CPU` | **`22.5 / frame`** (`79%`) | **`24.1 / frame`** (`79%`) |
| `fence signals forwarded to the GPU event` | **`1.0 / frame`** | **`1.0 / frame`** |
| `encoder full joins` / `free to overlap` | **`103.7 / frame`** / `4.1 / frame` (`120.0` render passes) | **`65.1 / frame`** / `5.0 / frame` (`48.1` render passes) |
| `encoder fence waits` | **`241.1 / frame`** | **`106.3 / frame`** |
| `null encoders` | **`57.3 / frame`** | **`70.9 / frame`** |
| `clear folds refused (barrier)` | **`7.0 / frame`** (`8.5` clear passes) | `1.1 / frame` |
| `upscale input/output copied` | `0` / `0` | `0` / `0` |
| `Present` + pacing (`mn-d3d: presents`) | `0.18 ms/frame` (`display 0.00–0.02 ms`) | `0.18 ms/frame` |
| Total MMIO traps (`# exits` + `# submits`) | **`490.3 / frame`** (`182.3` exits + `308.0` `MN_REC_SUBMIT`) | **`490.3 / frame`** (`~58,900/sec`) |

**Key conclusions:**
1. Present pacing (`0.18 ms`) and MetalFX copies (`0`) are already solved.
2. Three measured bottlenecks explain both the remaining `~0.5 ms` `GPUTime` gap and `~1.2 ms` `RenderThreadTime` gap:
   - **Bottleneck 1 (DXMT)**: `42.2` `MTLCommandBuffer` commits/frame (`30.5` from `Queue::Signal` alone) + `24.1/f` CPU-deferred fence signals + `1.0/f` `custom_resolves` GPU-to-GPU hold + `350,000–429,496 ms` timestamp wraparound.
   - **Bottleneck 2 (DXMT)**: `65.1–103.7` full GPU frontier joins/frame (driven by dummy `Null` command-list sentinels + overly broad `join = true` barriers) + `7.0/f` Lobby clear folds blocked by `Aliasing(NULL, X)` / `UAV(NULL)`.
   - **Bottleneck 3 (`vm/d3d` + `vm/metal`)**: `490.3` synchronous VM exits/frame including `308.0` global `submit_lock` + `drain_others` drains/frame (driven by a bug in `proxy.cpp:1773` where `dst_sizes == nullptr` forces submit, CPU-only descriptor heap handoffs, global `rings_lock` mutex on every trap, O(N) `events.c` scans, and uncached `GetPrivateData`/`SwapChain` queries).

---

## 2. Hard Invariants & Scope Constraints

1. **Zero Linux VM disk-image (`base.erofs` / `wine.erofs`) rebuilds**:
   - **Track 1 (DXMT)**: native macOS dylibs rebuilt via `vm/dxmt-native/build.sh` and staged to `~/Library/Application Support/MacNeutron/vm/dxmt/`.
   - **Track 2 (`vm/d3d` + `vm/metal` Tier 1 + Tier 2)**:
     - Tier 1 (`macneutron-vm` host): rebuilt locally via `vm/host/build.sh` and staged into `~/Library/Application Support/MacNeutron/vm/macneutron-vm.app`.
     - Tier 2 (`mnd3d.dll` guest PE only): **zero changes to `winemetal.so` or `d3d-gen/calls.c` / `ifaces.c` / `convert32.c`** — only `vm/d3d/guest/proxy.cpp` + `wrap` annotations in `rules.txt` (verified in `gen.py:607-608, 866-935, 1031-1081, 1430-1431` not to alter `calls.c`/`ifaces.c`/`convert32.c`), built locally with `llvm-mingw` via `vm/d3d/build-guest.sh` and staged alongside updated `prefix.sh` in `~/Library/Application Support/MacNeutron/vm/share/bin/mn-d3d/` via a 3-line hook in host-staged `vm/guest/run-game.sh`.
2. **Zero wire ABI breaks** in `dxmt/src/winemetal/wire` and `vm/d3d` `d3d-gen/{calls,ifaces,convert32}.c`.
3. **Zero `MTL_DEBUG_LAYER=1` errors or warnings**, verified by live M5 Pro probes.
4. **Zero deadlocks** under `vm/d3d`'s 0-exit guest `mirror_blob` polling (`ID3D12Fence::GetCompletedValue`) or multi-queue fence signaling.
5. **100% bindless D3D12 soundness** (no GPU data races on descriptor-table / bindless SRV, CBV, index/vertex/indirect buffer, or UAV accesses).
6. **Runtime kill-switches** (all default ON, disableable with `=0`) for every Wave 4 DXMT feature:
   - `DXMT_D3D12_GPU_TIMESTAMPS=0` (`Flags::GPU_TIMESTAMPS = 1 << 22`)
   - `DXMT_D3D12_SIGNAL_TIMELINE=0` (`Flags::SIGNAL_TIMELINE = 1 << 23`, gated to `#[cfg(not(windows))]` where `wmt_native_notify_shared_event` is available)
   - `DXMT_D3D12_ORDER_PRECISE=0` (`Flags::ORDER_PRECISE = 1 << 24`)
7. **No git commits yet** (user requested committing & pushing after Project 1 + Project 2 both finish).

---

## 3. Track 1 — DXMT Architecture (`build/wine-arm64-src/dxmt`)

### Task 1: 100% GPU `ResolveQueryData(TIMESTAMP)` + Timestamp Wraparound Fix

**Goal:** Drop `#fence signals deferred to the CPU` from `24.1/f` → `0.0/f`, drop `custom_resolves` GPU-event hold (`queue.rs:2142`) to `0.0/f`, and eliminate the `350,000–429,496 ms` unsigned 32-bit `GPUTime` wraparound.

#### 1.1 GPU Timestamp Resolution (`Flags::GPU_TIMESTAMPS`, default ON)
Keep the shared per-queue `MTLCounterSampleBuffer` ring (preserving `render pass merges` and avoiding `LoneReason::CounterBuffer`/`Several` blits), and replace CPU `waiting_thread_loop` counter resolution with an on-GPU `WmtcmdBlitResolvecounters` + 1-thread compute scatter into `heap.results`:

1. **Metal kernel (`src/dxmt/dxmt_command.metal`)**:
   - Add `struct TimestampScatterEntry { uint32_t ring_slot; uint32_t dst_slot; uint64_t dst_gpu_addr; };` (16 bytes, `#[repr(C)]`) and kernel:
     ```metal
     struct TimestampScatterEntry {
       uint32_t ring_slot;
       uint32_t dst_slot;
       uint64_t dst_gpu_addr;
     };

     [[kernel]] void dxmt_scatter_timestamps(
         device const uint64_t* ring_resolved [[buffer(0)]],
         device const TimestampScatterEntry* entries [[buffer(1)]],
         device uint64_t* last_ts [[buffer(2)]],
         constant uint32_t& count [[buffer(3)]])
     {
       uint64_t prev = *last_ts;
       for (uint32_t i = 0; i < count; ++i) {
         uint64_t v = ring_resolved[entries[i].ring_slot];
         if (v == ~0ULL || v < prev) {
           v = prev;
         } else {
           prev = v;
         }
         if (entries[i].dst_gpu_addr != 0ULL) {
           *((device uint64_t*)(entries[i].dst_gpu_addr + (uint64_t)entries[i].dst_slot * 8ULL)) = v;
         }
       }
       *last_ts = prev;
     }
     ```
   - Compile into `dxmt_command.metallib` (`vm/dxmt-native/build.sh` / `src/dxmt/build.rs`) and cache a lazy `MTLComputePipelineState` on `Device` via `Library::function("dxmt_scatter_timestamps")` + `MTLDevice_newComputePipelineState` (matching `winemetal/sys/src/decls.rs:42, 203`).

2. **QueryHeap & Device scratch (`d3d12/src/query_heap.rs`, `d3d12/src/device.rs`)**:
   - `heap.results` (`d.count * 8` bytes, `STORAGE_MODE_SHARED`, zero-initialized) is already allocated for `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` (`query_heap.rs:367-388`) and `MTLDevice_newBuffer` populates `info.gpu_address` (`winemetal/unix/src/g2.rs:473, 492`). Save `pub results_gpu_address: u64 = info.gpu_address` and `pub count: u32 = d.count` on `QueryHeap`.
   - Add a device-owned 16-byte `STORAGE_MODE_PRIVATE | HAZARD_TRACKING_MODE_UNTRACKED` dummy scratch buffer (`dummy_timestamp_fill: OnceLock<Option<Obj>>`) used by `list/copy.rs:1060-1077` (`end_timestamp`) when `fold_timestamps == false` so `heap.results[0]` is never clobbered.

3. **Dynamic Queue Ring Capacity & GPU Resources (`queue.rs`, `queue/timestamp.rs`)**:
   - Raise target ring capacity to `RING_TIMESTAMPS = 8192`, falling back to `TIMESTAMPS_PER_BUFFER = 4096` if `MTLCounterSampleBuffer_newTimestampBuffer` returns 0.
   - Store `ring_cap: u32` dynamically on `TimestampState` and `InflightCommandBuffer` — replace EVERY hardcoded `TIMESTAMPS_PER_BUFFER` on the queue ring path (`queue/timestamp.rs:248`, `queue.rs:375, 377, 797`) with `ring_cap`!
   - Allocate lazily alongside the shared ring:
     - `ring_resolved: Option<Obj>` (`ring_cap * 8` bytes, `STORAGE_MODE_PRIVATE | HAZARD_TRACKING_MODE_UNTRACKED`) — target of `WmtcmdBlitResolvecounters`.
     - `monotonic_ts: Option<Obj>` (8 bytes, `STORAGE_MODE_PRIVATE | HAZARD_TRACKING_MODE_UNTRACKED`, zero-filled once on first use via blit fill).
   - **No shared `scatter_buf` reuse / no VM guest arena pressure**:
     - For batches with `entries.len() <= 256` (`<= 4096` bytes — covers >99.9% of flushes), pass `entries` inline via `WmtcmdComputeSetbytes` (`setBytes:length:atIndex:`, zero buffer/arena allocation!).
     - For batches with `entries.len() > 256`, allocate a fresh host-malloc-backed `STORAGE_MODE_SHARED` buffer (`info.memory != NULL`, bypassing the finite VM guest arena at `winemetal/unix/src/g2.rs:467`) and push its `Obj` into `inflight.retained` (and its backing `Vec<u8>` into `inflight.retained_host_bufs` or drop after CB retires) so multiple flushes per CB never overwrite or UAF!

4. **Recording `EndQuery(TIMESTAMP)` & `ResolveQueryData(TIMESTAMP)` (`list/copy.rs`, `encoder.rs`)**:
   - In `end_timestamp` (`list/copy.rs:1060-1077`): fill the 16-byte device-owned scratch buffer instead of `heap.results[0]`, and attach `results_obj: Option<Obj>` + `results_gpu_address: u64` + `results_key: usize` onto `EncoderSample` so `Queue::execute` knows the exact target `heap.results` buffer and can retain it.
   - In `resolve_query_data` (`list/copy.rs:1169-1242`):
     - Applies ONLY when `settings().enabled(Flags::GPU_TIMESTAMPS)` AND `query_type == D3D12_QUERY_TYPE_TIMESTAMP` AND `!heap.counters.is_empty()` AND `heap.results.is_some()`. (Leave `OCCLUSION`, `BINARY_OCCLUSION`, `PIPELINE_STATISTICS`, and `D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP` where `counters.is_empty()` completely unchanged!)
     - Skip the CPU `timestamp_resolves` / `custom_resolves` branch entirely!
     - Do **NOT** emit blanket `alloc.barrier(true, &[])` (ordering is tracked precisely via `OrderState` on `results_key`).
     - Mark the blit encoder `query_resolve_only = true`, add `results_key` to `BlitEncoderData::reads`, retain `Obj::retain(results_handle)` on `BlitEncoderData::retained_objs` (transferred to `inflight.retained` at execute time — prevents UAF if `QueryHeap` is dropped while a `ResolveQueryData` blit is in flight!), emit bulk `WmtcmdBlitCopyFromBufferToBuffer` copying `[start_index * 8 .. (start_index + num_queries) * 8)` from `heap.results` into `dst_handle + aligned_destination_buffer_offset`, and for every `job_aliases` slot with `alias < heap.count` emit an 8-byte `WmtcmdBlitCopyFromBufferToBuffer` from `heap.results[u64::from(alias) * 8]` (full flat `alias`, NOT `% TIMESTAMPS_PER_BUFFER`!) to `dst_handle + aligned_destination_buffer_offset + u64::from(slot) * 8`.

5. **Execute-time GPU ring flush (`queue.rs`)**:
   - Track `flushed_cursor: u64` (initialized to `self.timestamps.ring_next` at CB open), `pending_scatter: Vec<PendingScatter>` (`ring_slot, dst_slot, dst_gpu_addr, results_handle, results_key, results_obj`), and `sample_fences: Vec<u16>`.
   - **Ring-full deadlock guard**: Before allocating a ring slot, if `ring_next.wrapping_sub(ring_done) >= u64::from(ring_cap).saturating_sub(64)`:
     - First wait for previously committed CBs (`ring_done < inflight.sample_first`) on `pool.ring_cv`.
     - If the *current uncommitted CB* itself already holds `>= ring_cap - 64` samples, call `flush_ring_to_results()`, commit the current CB, open a fresh CB, and then wait for `ring_done` so we never deadlock waiting on ourselves!
   - **Call `flush_ring_to_results()` at ALL 3 required points**:
     1. Immediately before encoding `commit.merge.deferred` inside the `EncoderType::Render` arm (`queue.rs:1432`) if any deferred blit has `query_resolve_only == true` and `!pending_scatter.is_empty()`.
     2. Immediately before encoding an `EncoderType::Blit` encoder (`queue.rs:1463`) with `query_resolve_only == true` and `!pending_scatter.is_empty()`.
     3. At the end of `Queue::execute` **AFTER** `flush_pending(..., &LoneReason::End)` (`queue.rs:2104`) if `!pending_scatter.is_empty()` (guarantees cross-CB and cross-queue `ResolveQueryData` always see fresh `heap.results`).
   - **`flush_ring_to_results()` implementation**:
     1. Resolve `[flushed_cursor, ring_next)` modulo `ring_cap` (1 `WmtcmdBlitResolvecounters` command, or 2 if it wraps past `ring_cap`) inside a `MTLBlitCommandEncoder`:
        - Allocates a fence `blit_fence` via `OrderState` waiting on deduplicated `sample_fences` (targeted, NOT a full join!), encodes `WmtcmdBlitResolvecounters` into `ring_resolved` at `dst_offset = start * 8`, updates `blit_fence`, ends encoding.
     2. Run `dxmt_scatter_timestamps` inside a `MTLComputeCommandEncoder` (encoded via `WmtcmdCompute*` + `MTLComputeCommandEncoder_encodeCommands`):
        - Allocates `scatter_fence` via `OrderState` waiting on `blit_fence` **PLUS** any prior `last_blit_reader[results_key]` / `last_writer[results_key]` for every touched `results_key` (prevents WAR overwrite of `heap.results` if a prior `ResolveQueryData` blit in the same CB is still reading it!).
        - Calls `WmtcmdComputeUseresource(results_handle, WMT_RESOURCE_USAGE_WRITE)` for every unique `results_handle` touched in this batch, and pushes each unique `results_obj` into `inflight.retained`.
        - Binds `ring_resolved` (`buffer(0)`), `entries` (`WmtcmdComputeSetbytes` at `buffer(1)` when `<= 256`, else host-malloc `Obj` via `WmtcmdComputeSetbuffer`), `monotonic_ts` (`buffer(2)`), `count: u32` (`WmtcmdComputeSetbytes` at `buffer(3)`).
        - Dispatches `(1, 1, 1)` threadgroups × `(1, 1, 1)` threads, updates `scatter_fence`, ends encoding.
        - Updates `OrderState`: records `last_writer[results_key] = scatter_fence` (and clears `last_blit_reader[results_key]`) for every touched `results_key`, so subsequent `ResolveQueryData` blits in the SAME or a LATER CB wait cleanly on `scatter_fence`!
     3. Sets `flushed_cursor = ring_next`, clears `pending_scatter` and `sample_fences`.
   - **CB retirement (`waiting_thread_loop`, `queue.rs:371-414`)**:
     - Under `GPU_TIMESTAMPS`, we do NOT call `self.pool.owe(&mut inflight)` (keeping `cpu_work == 0`!), and `waiting_thread_loop` skips `MTLCounterSampleBuffer_resolveCounterRange` and `qv.store(...)` when `inflight.gpu_timestamps == true`, **while STILL advancing `self.pool.ring_done` and notifying `self.pool.ring_cv`** so ring capacity is reclaimed on retirement!
   - **Fallback (`DXMT_D3D12_GPU_TIMESTAMPS=0`)**:
     - Split `pool.resolves_in_flight: AtomicU32` from deferred signals so `queue.rs:2144` does not self-perpetuate `cpu_work > 0` across subsequent `Queue::Signal`s.
     - Split `#fence signals forwarded to the GPU event` (`queue.rs:2142`) vs `#cpu fence signals forwarded to the GPU event` (`fence.rs:263`).

#### 1.2 Timestamp Wraparound Fix (`350,000–429,496 ms`)
1. **Suppress `early` vertex fence across timestamp ends (`queue.rs:1337-1345`)**: if a render pass attaches `end_of_fragment_sample_index != DONT_SAMPLE`, force `early = NO_FENCE` (`group_wait = fence`) so the next pass's `start_of_vertex` cannot sample before this pass's fragment stage finishes.
2. **Order `take_start` after preceding encoder (`queue.rs:1158`, `queue/timestamp.rs:221`)**: whenever `take_start` attaches a folded timestamp from `pending_samples`, add `prev_encoder_fence` to the current encoder's waits (targeted single-fence wait, NOT a full join) so an overlapping pass cannot sample `EndQuery` before the preceding pass completes.
3. **Monotonicity + `MTLCounterErrorValue` (`~0ULL`) sanitization**: enforced in `dxmt_scatter_timestamps` (GPU path) AND in `waiting_thread_loop` (`queue.rs:405-411`, CPU fallback path).
4. **Ring headroom**: `RING_TIMESTAMPS = 8192` + deadlock-safe mid-execute flush/commit/wait.

---

### Task 2: Per-Queue `MTLSharedEvent` Timeline + Zero-CB `Queue::Signal` + Empty-List Skip

**Goal:** Drop `#command buffers committed` from `42.2/f` → `~11–12/f` (`-72%`) with **zero deadlock risk** under guest 0-exit `mirror_blob` polling, **zero multi-signaler deadlocks**, and **zero `MTL_DEBUG_LAYER=1` violations**.

#### 2.1 Empty-List `ExecuteCommandLists` Skip (`queue.rs:775-783`)
Before calling `open_cmdbuf`: if `!commit.open && commit.pending_waits.is_empty()` and every list in `lists` has zero non-null encoders and zero `timestamp_resolves`, return immediately without opening/committing an empty `MTLCommandBuffer`.

#### 2.2 Native-Only `MTLSharedEvent` Callback Export (Zero Wire ABI Change)
- In `winemetal/unix/src/native_win32.rs` and `winemetal/sys/src/lib.rs` (under `#[cfg(not(windows))]`, matching `wmt_native_new_compute_pipeline_state` at `winemetal/sys/src/lib.rs:59-64` — **zero changes to `winemetal/wire`!**):
  - Export `wmt_native_notify_shared_event(shared: u64, listener: u64, value: u64, cb: extern "C" fn(*mut c_void), ctx: *mut c_void)` invoking Metal's `-[MTLSharedEvent notifyListener:atValue:block:]` directly on a dedicated `QOS_CLASS_USER_INTERACTIVE` serial `MTLSharedEventListener` dispatch queue (created once via `MTLSharedEventListener_alloc_init` or a native helper `wmt_native_new_shared_event_listener`).
  - Gate `Flags::SIGNAL_TIMELINE` to `#[cfg(not(windows))]` (under Wine PE it defaults OFF cleanly).
  - Bonus: invoking `advance_shared` directly on the `UserInteractive` Metal listener queue avoids an extra `CFRunLoop` hop before `events.c`'s relay fires!

#### 2.3 Per-Queue Timeline Event & `Arc<GenerationInner>` (`dxmt/src/fence.rs`, `d3d12/src/queue.rs`)
1. **Refactor `Fence::Generation` (`dxmt/src/dxmt/src/fence.rs:45-48`)**:
   - Wrap internals in `#[derive(Clone)] pub struct Generation(Arc<GenerationInner>)` so ALL clones share one `signal_lock: Mutex<u64>` and one `timeline_aliases: Mutex<TimelineAliasState>`!
   - `Generation::advance_shared(&self, value: u64)`:
     - Locks `signal_lock`; if `value > *guard`, sets `*guard = value`, calls `MTLSharedEvent_signalValue(self.shared.handle(), value)`, and prunes any timeline aliases with `alias_val <= value`.
     - **Route ALL `shared` signals through `advance_shared`**: `waiting_thread_loop` (`queue.rs:483`), CPU `Fence::signal` (`dxmt/src/dxmt/src/fence.rs:155-162`), and timeline callbacks!
     - When `Flags::SIGNAL_TIMELINE` is ON, skip `self.forward(&generation, value)` in CPU `Fence::signal` (no helper-queue CB commit needed since `Queue::Wait` waits on `generation.shared` / `timeline` directly!).
   - **`TimelineAliasState` with multi-signaler deadlock guard**:
     - Stores `entries: SmallVec<[(u64, Arc<Obj>, u64); 8]>` (`(fence_val, queue_timeline, target_t)`).
     - `record_timeline_alias(fence_val, timeline, target_t)`: prunes already-completed entries (`signaledValue >= target_t`), appends `(fence_val, timeline, target_t)`.
     - `lookup_timeline_alias(wait_val) -> Option<(Arc<Obj>, u64)>`:
       - Prunes completed entries first.
       - **Single-signaler guard**: verifies that ALL remaining live entries in `entries` belong to ONE single `timeline.handle()`! If two or more distinct queues have pending signals on this `Generation`, returns `None` (caller safely waits on `generation.shared` — mathematically preventing cross-queue multi-signaler deadlocks!).
       - Otherwise returns the entry with smallest `alias_val >= wait_val`.
2. **Per-queue state (`Queue` / `CommitState`)**:
   - `timeline: Option<Arc<Obj>>`: one `MTLSharedEvent` created once per real `Queue` (`mtl_queue.is_some()`, staying `None` in unit tests with `mtl_queue = None`).
   - `timeline_value: u64` inside `CommitState` (starts at `0`).
   - At the end of EVERY committed CB (`ExecuteCommandLists`, `Queue::present_frame`, and the `pending_waits` fallback in `Queue::signal`), if `timeline.is_some()`, increment `commit.timeline_value += 1` (`T`) and encode `MTLCommandBuffer_encodeSignalEvent(cb, tl.handle(), T)` right before `MTLCommandBuffer_commit`.
   - **Drain `commit.pending_waits` in ALL 3 commit paths**:
     1. `Queue::execute` (after `open_cmdbuf`),
     2. **`Queue::present_frame` (`queue.rs:2235`)** right after `open_cmdbuf` and BEFORE encoding the present pass (fixes torn/unsynchronized `Queue::Wait` + `Present`!),
     3. `Queue::signal` fallback when `!commit.pending_waits.is_empty()`.
3. **`Queue::signal(fence, value)` fast path (`queue.rs:2120-2161`)**:
   - Acquire `commit = lock(&self.commit)`.
   - If `settings().enabled(Flags::SIGNAL_TIMELINE)` and `let Some(tl) = &self.timeline` and `!commit.open` and `self.pool.cpu_work.load(Ordering::Acquire) == 0` and `commit.pending_waits.is_empty()`:
     - Let `generation = fence.fence.ask(value)` and `t = commit.timeline_value`.
     - If `t == 0` or `MTLSharedEvent_signaledValue(tl.handle()) >= t`:
       - Call `generation.advance_shared(value)` immediately (**0 CBs, 0 listeners, instant completion!**).
     - Else:
       - Call `generation.record_timeline_alias(value, Arc::clone(tl), t)`.
       - Register a 1-shot `wmt_native_notify_shared_event(tl.handle(), listener, t, on_timeline_fire, ctx)` carrying `(Arc<Obj>, Generation, u64)` so `on_timeline_fire` calls `generation.advance_shared(value)` and drops the box cleanly!
     - Release `commit`, return `S_OK` — **0 `MTLCommandBuffer`s created or committed!**
   - If `SIGNAL_TIMELINE` is ON and `!commit.pending_waits.is_empty()` and `cpu_work == 0`:
     - Open 1 CB, drain `commit.pending_waits`, encode `queue.timeline = ++T`, commit CB, then attach `generation` to `(tl, T)` via the same path above (so `generation.shared` is never concurrently signaled by GPU & CPU).
   - Otherwise (`SIGNAL_TIMELINE=0` or `cpu_work != 0` or `timeline.is_none()`): preserve Wave 3 behavior (routing deferred completion through `generation.advance_shared(value)`).
4. **`Queue::wait(fence, value)` (`queue.rs:2164-2194`)**:
   - Check `MTLSharedEvent_signaledValue(generation.shared.handle()) >= value` → `#queue waits already met`, return `S_OK`.
   - When `SIGNAL_TIMELINE` is ON and `let Some(my_tl) = &self.timeline`:
     - Check `generation.lookup_timeline_alias(value)`:
       - If `Some((tl, t))`:
         - **Same-queue elision**: if `tl.handle() == my_tl.handle() && t <= commit.timeline_value`, elide completely (serial queue guarantees order!).
         - Else if `MTLSharedEvent_signaledValue(tl.handle()) >= t`: already met, return `S_OK` (**0 GPU wait**).
         - Else push `(tl, t)` onto `commit.pending_waits` (**100% GPU-to-GPU wait, 0 CPU round-trip!**).
       - If `None` (wait-before-signal, multi-signaler, or CPU `Fence::Signal`): push `(Arc::clone(&generation.shared), value)` onto `commit.pending_waits`.

---

### Task 3: Cross-List Bindless-Sound `OrderState` + Drop `Null` Sentinel + Lobby Clear Fold Fix

**Goal:** Drop `#null encoders` from `70.9/f` → `0.0/f`, drop `#clear folds refused (barrier)` in Lobby from `7.0/f` → `0.0/f`, and slash `#encoder full joins` from `65.1/f` (JP) & `103.7/f` (Lobby) → `~5–15/f` while staying **100% bindless D3D12 sound**.

#### 3.1 Lobby Clear Fold Fix (`list/barrier.rs`, `queue/merge.rs`, `descriptor_heap.rs`, `encoder.rs`)
- Separate aliasing barriers into `sub.barrier_aliasing: Vec<(u32, *const c_void, *const c_void)>` and stop pushing `ptr::null()` into `sub.barrier_names` for `UAV(NULL)` (`list/barrier.rs:288-293`) and **non-global** `Aliasing(before, after)` where `!(before.is_null() && after.is_null())` (`barrier.rs:319-320`).
- **Enhanced `GlobalBarrier` guard (`barrier.rs:236`)**: keep `Aliasing(NULL, NULL)` (`legacy_global_barrier`) as opaque/blocking (still pushes `ptr::null()` or `BarrierOpacity::Always`), never misclassifying it as a single-resource aliasing barrier!
- **Thread `placed_heap: *const c_void`**: copy `Resource::placed_heap` (null for committed resources) into `RenderTargetDesc` (`descriptor_heap.rs:176-184`) and `ClearEncoderData` (`encoder.rs:183-193`) so `clear_target()` can compare placed heaps accurately.
- **Update `MergePlan::resolve_crossable` (`queue/merge.rs:278-291`)**: also check `sub.barrier_aliasing` for any aliasing barrier targeting `src`/`dst` (or `(NULL, src/dst)`) so removing `ptr::null()` from `barrier_names` cannot let a resolve fold across an aliasing barrier!
- In `clear_target()` (`queue/merge.rs:975-1060`):
  - Track `skipped_other_clears: bool` and placed-heap pointers of any skipped clears.
  - Global `UAV(NULL)` between `Clear(T)` and `Render(T)` (with zero intervening GPU encoders): **always safe to fold**.
  - Non-global `Aliasing(before, after)` between `Clear(T)` and `Render(T)`: **safe to fold** when `!skipped_other_clears`, OR when `T.placed_heap.is_null()` (committed resource) / does not match any skipped clear's `placed_heap`.

#### 3.2 Drop Dummy `Null` Sentinel Cleanly Across All 5 `Allocator` Sites (`allocator.rs`, `list/state.rs`, `list/submission.rs`, `list/upscale.rs`)
1. **Explicit `recording: bool` on `Allocator`** (replaces `!self.encoder_last.is_null()` is-recording checks at `allocator.rs:348, 538, 565`, `list/state.rs:711`).
2. **`encoder_lists: Vec<*mut EncoderData>`** storing the first real encoder per recorded list (or null if empty), walking starting from `cur = head` in `destroy_encoders` (`allocator.rs:356-370`) without dropping a dummy `Box<EncoderData>` header.
3. **`encoder_first: *mut EncoderData` on `Allocator`**: initialized to null on `start_record`, set to `enc` when the first real encoder attaches (`attach_encoder`), and assigned to `list.submission.entry = first` inside `submission::finish()` (`list/submission.rs:24`)!
4. **Null-guard `encoder_last`**: guard `invalidate_current_pass` (`allocator.rs:589`) when `encoder_last.is_null()`, and allow `decide_inner` (`allocator.rs:830`) to run on encoder #1 when `encoder_last.is_null()` (removing `prev_kind == EncoderType::Null` from forcing `enc.join = true` when `Flags::ORDER_PRECISE` is enabled).
5. **Leading clears in `fold_clears` (`allocator.rs:590-635`)**: handle `clears_from.is_null()` (= chain starts at `encoder_first`); when unlinking a leading clear, update `self.encoder_first` (and `self.encoder_lists.last_mut()` if already pushed) cleanly!
6. **Fix `writes_unknown` false positives**:
   - `SimpleCommandContext::start_render_pass` (`allocator.rs:1376`): call `self.writes(...)` inside **BOTH** `set_color_attachment` (`1424`) AND `set_depth_stencil_attachment` (`1452+`), then set `writes_unknown = false`.
   - `TemporalUpscale` (`list/upscale.rs:547`) and `TemporalDenoisedUpscale` (`list/upscale.rs:1127`): already call `alloc.writes(...)` — set `base.writes_unknown = false` and expose their explicit input texture resource keys to `OrderState`.

#### 3.3 Cross-List Bindless-Sound `OrderState` (`queue/order.rs`, `list/barrier.rs`, `queue.rs`, `encoder.rs`)
When `Flags::ORDER_PRECISE` is enabled (default ON):
1. **Per-encoder metadata (`encoder.rs`, `list/state.rs`, `list/copy.rs`, `list/upscale.rs`)**:
   - `EncoderClass`: `Render = 0`, `RenderUav = 1`, `Compute = 2`, `Blit = 3` (4 classes).
   - `RenderEncoderData::dsv_read: *const c_void` (populated when `OMSetRenderTargets` / `BeginRenderPass` binds a read-only DSV).
   - `BlitEncoderData`: `reads: [*const c_void; 8]`, `read_count: u8`, **`reads_unknown: bool`** (overflow fallback if a batched blit reads >8 distinct resources or an untracked source).
   - Read explicit source resource keys directly from `ResolveEncoderData`, `TemporalUpscaleEncoderData`, and `TemporalDenoisedUpscaleEncoderData` in `OrderState` (plus `heap.results` key for `ResolveQueryData(TIMESTAMP)`).
2. **Ordered barrier log (`list/barrier.rs`, `encoder.rs`)**:
   - Record lightweight `BarrierEvent` items in `Submission::barrier_events` (indexed by `barrier_call: u32`) in exact command-list order:
     - `Transition { call, key: usize, before: u32, after: u32 }`
     - `Uav { call, key: usize }` (`key == 0` for global UAV barrier)
     - `Opaque { call }` (`Aliasing` including `GlobalBarrier`, `END_ONLY`, `ALLOW_SIMULTANEOUS_ACCESS`, `key.is_null()` transition, `COMMON -> write`)
3. **Queue-persistent transitive DAG `OrderState` (`queue/order.rs`)**:
   - Raise `FENCE_COUNT = 512` (`FENCE_COUNT_U16 = 512`).
   - Track monotonic `fence_seq: u64` (starts at `1`), `last_join_seq: u64` (starts at `1`), and `slot_seq: [u64; FENCE_COUNT]` (initialized to `0`).
   - **Fence-slot wraparound guard (O(1) & exact)**: before allocating `slot = next_fence` (and `early_slot` if applicable), if `slot_seq[slot] >= last_join_seq` (or `slot_seq[early_slot] >= last_join_seq`), force `join = true`!
   - **Transitive coverage frontier (`FrontierEntry { fence: u16, seq: u64, cov: [u64; 4] }`)**:
     - When encoder `cur` waits on fence `w` currently in `frontier`, `cur` merges `cov[k] = cov[k].max(w.cov[k])` for all 4 `EncoderClass`es and removes `w` from `frontier`, keeping `frontier` tiny (only concurrent DAG leaves!) while preserving exact class-filtered transitive coverage by induction!
   - **Persistent bindless-sound dependency maps** (cleared ONLY on full join — NEVER cleared by a single non-join consumer!):
     - `last_writer: FxHashMap<usize, FenceRef>` — last encoder writing resource `R`.
     - `last_dsv_reader: FxHashMap<usize, SmallVec<[FenceRef; 4]>>` — exact read-only DSV readers of `R` since `last_writer[R]`.
     - `last_blit_reader: FxHashMap<usize, SmallVec<[FenceRef; 4]>>` — exact non-bindless blit/resolve/upscale readers of `R` since `last_writer[R]`.
     - `pending_war: FxHashMap<usize, SmallVec<[FenceRef; 8]>>` — targeted WAR fences consumed ONLY by an encoder whose `writes` contains `R` (or `writes_unknown` / full join).
     - **`active_raw: FxHashMap<usize, FenceRef>`** — persistent RAW map: inserted on `Write -> shader-bindable Read` (`PIXEL_SRV | NON_PIXEL_SRV | VERTEX_AND_CONSTANT_BUFFER | INDEX_BUFFER | INDIRECT_ARGUMENT | SHADING_RATE_SOURCE | COMMON`; NOT pure `COPY_SOURCE`/`RESOLVE_SOURCE`/`DEPTH_READ`). Removed ONLY on full join OR when `R` transitions out of read back into write! Every `RENDER`/`RENDER_UAV`/`COMPUTE` (and `BLIT` with `reads_unknown`) waits on all fences in `active_raw`; non-bindless `BLIT` (`!reads_unknown`) only waits on `last_writer[r]` for its explicit `cur.reads`.
     - **`active_uav_raw: FxHashMap<usize, SmallVec<[FenceRef; 4]>>`** — persistent UAV-writer map (key `0` for global UAV barrier, key `R` for `UAV -> Read` or per-resource UAV barrier). Removed ONLY on full join (or for `R != 0`, when `R` leaves read / transitions back to write). Waited on by `RENDER`/`RENDER_UAV`/`COMPUTE` (and `BLIT` if `reads_unknown` or `R` in `cur.reads`).
     - **`active_uav_war: FxHashMap<usize, SmallVec<[FenceRef; 4]>>`** — persistent reader-before-UAV map (`Read -> UAV` transitions). Removed ONLY on full join (or for `R != 0`, when `R` leaves `UAV`). Waited on ONLY by `COMPUTE` or `RENDER_UAV` encoders!
   - **Complete D3D12 Read -> Write (WAR) state coverage**:
     - `DEPTH_READ` only: `last_dsv_reader.remove(&key)`
     - `COPY_SOURCE | RESOLVE_SOURCE` only: `last_blit_reader.remove(&key)`
     - `PIXEL_SRV | INDEX_BUFFER | SHADING_RATE_SOURCE`: frontier entries with `cov[Render] > lw_seq || cov[RenderUav] > lw_seq`
     - `NON_PIXEL_SRV | VERTEX_AND_CONSTANT_BUFFER | INDIRECT_ARGUMENT`: frontier entries with `cov[Compute] > lw_seq || cov[Render] > lw_seq || cov[RenderUav] > lw_seq`
     - Mixed read bitmasks: union of all matching subsets!
     - On transition to known non-UAV write (`RT | DEPTH_WRITE | COPY_DEST | RESOLVE_DEST`): insert into `pending_war[key]` AND remove `key` from `active_raw` & `active_uav_raw`!
     - On transition to `UAV`: insert into `active_uav_war[key]` AND remove `key` from `active_raw` & `active_uav_raw`!
   - **Cross-list native tracking**: remove `m_list != i => strict = true` (`queue.rs:1248`) and `f.clear_list != i => folded_join = true` (`queue.rs:1065`) under `Flags::ORDER_PRECISE`, because `OrderState` tracks all dependencies natively across command lists and `ExecuteCommandLists` boundaries!
   - **On full join (`join == true`)**:
     - Wait on every fence currently in `frontier` (transitively covers all prior encoders since `last_join_seq`).
     - Clear `frontier`, `last_writer`, `last_dsv_reader`, `last_blit_reader`, `pending_war`, `active_raw`, `active_uav_raw`, `active_uav_war`.
     - Set `last_join_seq = new_seq` (the join encoder's own seq), then record the join encoder's own `frontier` entry, `last_writer`, `last_dsv_reader`, `last_blit_reader`!

---

## 4. Track 2 — `vm/d3d` & `vm/metal` Tier 1 + Tier 2 (Zero EROFS Rebuild!)

### Task 4: Host `macneutron-vm` Contention & Submit-Drain Fixes (Tier 1)
1. **Skip `submit_lock` + `drain_others` on `Queue::Signal` (`31.7/f`) and `Queue::Wait` (`12.6/f`)**:
   - In `vm/metal/host/executor.h` & `executor.c:563-590`: add `int (*needs_drain_others)(uint32_t op)` on `mn_executor_hooks` (NULL = default `1`).
   - Check `needs_drain_others(op)` **BEFORE** acquiring `submit_lock` (`executor.c:563`)!
   - Still bracket the call with `in_queue_op = 1` / `queue_op_end` so concurrent non-queue `drain_others(r, include_queue_ops=0)` (e.g. `CreateRenderTargetView`, `executor.c:533-548`) sees `q->in_queue_op == 1` and does not spuriously block on `q->drain`.
   - In `vm/d3d/host/dispatch.c`: implement `mn_d3d_needs_drain_others(op)` returning `0` for `ID3D12CommandQueue::Signal` and `ID3D12CommandQueue::Wait` (and `1` for everything else).
   - Saves **`44.3/f` (5,300/s)** global `submit_lock` + `drain_others` serializations!
2. **Eliminate global `rings_lock` mutex contention on every trap (`490/f` = 59k/s)**:
   - In `vm/metal/host/executor.c`: replace `pthread_mutex_t rings_lock` with `pthread_rwlock_t rings_lock` across all 6 sites (`460` `attach`, `471` `stop` = wrlock; `529` `drain_others`, `613` `mn_executor_trap`, `790` `mn_executor_snapshot`, `801` `mn_executor_passed` = rdlock).
3. **O(1) `vm/d3d/host/events.c` + UAF-safe fast-skip `end()` + `dispatch.c` precomputed table**:
   - Replace linear global `fences` walk in `mn_d3d_fence_relay` (`events.c:333-351`) & `mn_d3d_event_relay_multi` (`events.c:308-312`) with 256-bucket hash chains (`fence_bucket(obj)`).
   - Convert `e->relays` (`events.c:226-235`) to a doubly-linked list (`prev`/`next`) for O(1) `disarm_locked`.
   - In `end()` (`events.c:262-269`): make `r->e` `_Atomic(struct mn_event *)` and fast-skip `pthread_mutex_lock(&lock)` when `atomic_load_explicit(&r->e, memory_order_acquire) == NULL`.
   - **UAF safety ordering**: in `mn_d3d_events_end` (`events.c:113`), save `struct relay *next = r->next;` and clear `r->prev = r->next = NULL` **BEFORE** `atomic_store_explicit(&r->e, NULL, memory_order_release)`; in `disarm_locked`, finish ALL pointer unlinking **BEFORE** storing `r->e = NULL`!
   - In `dispatch.c:435-437`: precompute `static uint8_t has_handle_out[MN_D3D_CALLS]` in `init_tables()`.

### Task 5: Guest PE `mnd3d.dll` Fixes, Race-Free CPU-Heap Tracking & Proxy Caching (Tier 2 — Zero EROFS Rebuild)
*(Strictly `proxy.cpp` + `wrap` entries in `rules.txt` + `prefix.sh` / `run-game.sh` override — verified `d3d-gen/{calls,ifaces,convert32}.c` remain **100% byte-for-byte identical**!)*

1. **Fix `CopyDescriptors` `dst_sizes == nullptr` bug + Race-Free 2-Counter Packed-Atomic CPU-Heap Dirty Tracking (`vm/d3d/guest/proxy.cpp:1685-1800`)**:
   - **Bug fix (`proxy.cpp:1773`)**: change `dst && dst_sizes ? span_of(dst[i].ptr, dst_sizes[i], type) : nullptr` to `dst ? span_of(dst[i].ptr, dst_sizes ? dst_sizes[i] : 1, type) : nullptr`, and skip `count == 0` ranges (and early-return on `CopyDescriptorsSimple` when `num == 0`) instead of forcing `MN_D3D_ARG_HANDOFF`.
   - **2-counter monotonic drain protocol (eliminates all TOCTOU races!)**:
     - Global `std::atomic<uint64_t> g_epoch_seq{1}` and `std::atomic<uint64_t> g_drained_epoch{0}` (plus compact per-thread `uint16_t my_tid()` with `0xFFFF` reserved as `MULTI_THREAD`).
     - Inside `mn_d3d_call_with` (covering EVERY `MN_REC_SUBMIT` / `MN_D3D_ARG_HANDOFF` / `ExecuteCommandLists`!):
       - **Before** issuing the handoff/submit: `uint64_t my_ep = g_epoch_seq.fetch_add(1, std::memory_order_seq_cst);`
       - **After** the handoff/submit returns (all guest rings drained as of `my_ep`): CAS-raise `g_drained_epoch` monotonically to `max(cur, my_ep)` (`release`).
   - **Packed single-atomic per-heap state on `heap_span`**:
     - `std::atomic<uint64_t> writer_state{0}` and `std::atomic<uint64_t> reader_state{0}`, each packing `(epoch << 16) | tid` (48-bit epoch, 16-bit tid; `0xFFFF` = `MULTI_THREAD`).
     - Helper `needs_handoff(packed, my_tid)`: unpack `(ep, tid)`; returns `ep > g_drained_epoch.load(acquire) && tid != my_tid` (automatically true when `tid == 0xFFFF`!).
     - Helper `stamp(state, my_tid)`: load `ep = g_epoch_seq.load(seq_cst)`, CAS-loop updating `state` to `(ep, (old_ep > drained && old_tid != my_tid) ? MULTI_THREAD : my_tid)` (never lowering `epoch`).
   - **Exact call-site rules**:
     - CPU-only `CreateCBV` / `CreateSRV` / `CreateUAV` / `CreateSampler`: check `needs_handoff(span->reader_state, my_tid)` -> if true pass `MN_D3D_ARG_HANDOFF` else `flags = 0` (async); **AFTER** `mn_d3d_call_with` queues the record (releasing ring `head`), call `stamp(span->writer_state, my_tid)`.
     - `CopyDescriptors` / `CopyDescriptorsSimple`:
       - For EVERY `src` range: if `src_span` is null OR shader-visible (non-CPU-only), set `handoff = true`; else if `needs_handoff(src_span->writer_state, my_tid)`, set `handoff = true`.
       - For EVERY `dst` range: if `dst_span` is null, set `handoff = true`; else if `dst_span` is CPU-only and `needs_handoff(dst_span->reader_state, my_tid)`, set `handoff = true`.
       - Issue `mn_d3d_call_with(..., handoff ? MN_D3D_ARG_HANDOFF : 0)`.
       - **AFTER** queuing: `stamp(src_span->reader_state, my_tid)` for every CPU-only `src`, AND `stamp(dst_span->writer_state, my_tid)` for every CPU-only `dst`!
     - Wrap `ID3D12GraphicsCommandList::ClearUnorderedAccessViewUint` & `ClearUnorderedAccessViewFloat`: check `needs_handoff(cpu_uav_span->writer_state, my_tid)` AND preserve `mn_d3d_record`'s `rec->recorder` handoff check (ORing `MN_D3D_ARG_HANDOFF` if either is true!), then `stamp(cpu_uav_span->reader_state, my_tid)` after queuing.
   - **Impact**: Eliminates **`~185–200` `MN_REC_SUBMIT` global-lock traps/frame** with mathematical race freedom!

2. **Guest Proxy Caching (`vm/d3d/rules.txt` `wrap` + `vm/d3d/guest/proxy.cpp`)** — eliminates **`22.6` synchronous VM exits/frame**:
   - **Unified Root-`mn_obj` `PrivateData` across ALL 6 interfaces**:
     - Wrap `ID3D12Object`, `IDXGIObject`, `ID3D11Device`, `ID3D11DeviceChild`, `ID3D10Device`, `ID3D10DeviceChild` (`GetPrivateData`, `SetPrivateData`, `SetPrivateDataInterface` — zero `calls.c` change) all operating on a single `PrivateData` map stored on the **root `mn_obj`** (preserving COM identity across companion proxies!).
     - Match `dxmt/src/util/src/private_data.rs:56-124` semantics exactly: `data == nullptr` erases (`S_OK` if existed, `S_FALSE` if not — check exact DXMT return code!); `GetPrivateData` with `size == nullptr` -> `E_INVALIDARG`; missing -> `*size = 0, DXGI_ERROR_NOT_FOUND`; short buffer -> `*size = needed, DXGI_ERROR_MORE_DATA`; interface entries `AddRef` on store & get, and **`Release` outside `o->m`** on overwrite, erase, and `mn_obj` destruction!
   - **`ID3D12CommandQueue::GetDesc` (`1.0/f`)**:
     - Use widl aggregate-return ABI: `static D3D12_COMMAND_QUEUE_DESC *STDMETHODCALLTYPE queue_desc(mn_proxy *This, D3D12_COMMAND_QUEUE_DESC *ret)` (matching `resource_desc` at `proxy.cpp:1638`), lazy-caching the first host call (preserves `NodeMask = 1`).
   - **D3D11 + D3D12-Safe `IDXGISwapChain` Caching**:
     - Also wrap `D3D11CreateDeviceAndSwapChain` (`proxy.cpp:877`) so D3D11 swapchains initialize cache metadata cleanly; distinguish D3D12 vs D3D11 via `o->pace && o->pace->queue != nullptr`.
     - `IDXGISwapChain::GetBuffer` (`2.0/f`): guard `out == nullptr` (`E_INVALIDARG`); on cache hit serve via `mn_px_QueryInterface(cached_proxy, riid, out)` (handles companion IIDs and `E_NOINTERFACE` properly!). Swap cached backbuffer vector into a local & `Release` **outside `o->m`** BEFORE forwarding `ResizeBuffers` / `ResizeBuffers1` and on `mn_obj` destroy!
     - `IDXGISwapChain3::GetCurrentBackBufferIndex` (`2.0/f`) + `IDXGISwapChain::GetLastPresentCount` (`1.0/f`):
       - D3D11: `GetCurrentBackBufferIndex()` always returns `0`; `Present` increments `present_count` only when `SUCCEEDED(hr) && !(flags & DXGI_PRESENT_TEST) && hr != DXGI_STATUS_OCCLUDED` (`0x087A0001`).
       - D3D12: `Present` / `Present1` increments `present_count` only when `SUCCEEDED(hr) && !(flags & DXGI_PRESENT_TEST)` and `GetCurrentBackBufferIndex = present_count % buffer_count` (NOT reset on resize).
       - `ResizeBuffers` / `ResizeBuffers1`: honor `count == 0` (= keep current `buffer_count`), and update `buffer_count` ONLY when `SUCCEEDED(hr) && count != 0`!
     - `IDXGISwapChain::GetFullscreenState` (`1.0/f`):
       - Handle individually nullable `pFullscreen` and `ppTarget`.
       - Start unknown; **only cache windowed (`!fullscreen`) state** (avoids `IDXGIOutput` refcount hazards & Alt+Tab auto-exit races!), and invalidate to unknown on `SetFullscreenState`, `ResizeTarget`, and whenever `replay()` runs actions!

3. **Zero-EROFS Staging Hook (`vm/d3d/guest/prefix.sh`, `vm/guest/run-game.sh`)**:
   - In `vm/d3d/guest/prefix.sh`: change line 11 to `mn_d3d_root=${MN_D3D_ROOT:-/opt/mn-wine/lib/wine/mn-d3d}` and line 35 match pattern to `*/mn-d3d/*`.
   - In `vm/guest/run-game.sh:147`: if `/mnt/share/bin/mn-d3d/prefix.sh` and `/mnt/share/bin/mn-d3d/x86_64-windows/mnd3d.dll` exist, run `MN_D3D_ROOT=/mnt/share/bin/mn-d3d . /mnt/share/bin/mn-d3d/prefix.sh`; otherwise fall back to `/opt/mn-wine/lib/wine/mn-d3d/prefix.sh`.
   - Stage locally built `build/vm-work/d3d-guest/{x86_64-windows,i386-windows}/*.dll` + `vm/d3d/guest/prefix.sh` into `~/Library/Application Support/MacNeutron/vm/share/bin/mn-d3d/` (recursively APFS-cloned into `runs/<appid>/bin/` by `vm/run-guest.sh:26-30` and `crates/macneutron-core/src/vm_setup.rs:185-192`).

---

## 5. Verification Plan

1. **DXMT automated checks**: `audit.sh`, `cargo +nightly-2026-10-30 fmt --all -- --check`, `cargo clippy --workspace --exclude mtld3d-tests --all-targets -- -D warnings`, all unit tests (`dxmt-core`, `d3d12`, `airconv`, `winemetal`, `winemetal --features native`), plus new unit tests for:
   - GPU timestamp scatter + deferred-merge flush + alias resolution + monotonicity/wraparound clamping + ring-full mid-execute guard + `DXMT_D3D12_GPU_TIMESTAMPS=0` fallback,
   - `Queue::timeline` multi-signal coalescing + cross-queue `Queue::Wait` alias + multi-signaler fallback + same-queue elision + `present_frame` pending-wait drain + wait-before-signal + lower-reset `Generation` isolation + empty-list skip,
   - Cross-list transitive-DAG `OrderState` persistent `active_raw`/`active_uav_raw`/`active_uav_war` (proving multi-consumer bindless soundness!) + all D3D12 WAR read states + fence-slot wraparound guard + `Null`-sentinel removal (empty lists, leading clear fold, double-record guard) + Lobby `Aliasing(NULL, X)` / `UAV(NULL)` clear fold + `GlobalBarrier` `Aliasing(NULL, NULL)` opacity.
2. **Live M5 Pro `MTL_DEBUG_LAYER=1` GPU probe (`wave4_gpu_probe.mm`)**:
   - Exercises real `WmtcmdBlitResolvecounters` + `dxmt_scatter_timestamps` + `QueryHeap` drop-while-inflight + multi-flush CB,
   - Exercises real `Queue::timeline` 3x back-to-back `Queue::Signal` + cross-queue `Queue::Wait` + wait-before-signal + lower-reset,
   - Exercises cross-list `OrderState` overlap + Lobby `Aliasing(NULL, X)` clear fold — asserting **0 Metal Debug Layer warnings/errors** and **exact expected buffer contents & monotonic timestamps**!
3. **`vm/d3d` + `vm/metal` automated checks**:
   - Verify `git diff` / `diff` on generated `d3d-gen/{calls,ifaces,convert32}.c` is **empty** (proving zero `winemetal.so` ABI drift!).
   - Run `sh vm/d3d/build-guest.sh` (`convert32-test` + x86_64/i686 PE build), `sh vm/d3d/loopback-gate.sh` (native loopback tests for `CopyDescriptors` with `dst_sizes == NULL`, 2-counter CPU-heap dirty tracking, 6-interface root-`mn_obj` `PrivateData`, D3D11/D3D12 `SwapChain` caching, `Queue::GetDesc`, `events.c` hash/doubly-linked/UAF-safe `end()` relays, `needs_drain_others` + `rwlock`), and `sh vm/host/build.sh` (`macneutron-vm.app` build + tests).
4. **Live SMITE 2 staging & A/B verification**:
   - Back up Wave 1 `macneutron-vm.app` and original `run-game.sh` to `/tmp/mn-vm-host-wave1/`.
   - Stage Wave 4 `p` DXMT dylibs + Wave 4 `macneutron-vm.app` + Wave 4 `run-game.sh` + Wave 4 `mnd3d.dll` & `prefix.sh` (`~/Library/Application Support/MacNeutron/vm/share/bin/mn-d3d/`).
   - Verify in live SMITE 2 (`PEX_Timeline` confirming locked **120 fps** in both Lobby and heavy Jungle Practice with **0** wraparound spikes!).
