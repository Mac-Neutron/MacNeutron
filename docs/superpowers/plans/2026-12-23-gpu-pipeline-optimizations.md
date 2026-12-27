# GPU Pipeline Optimization Audit — Findings & Implementation Plan (Wave 5 candidate)

> **For agentic workers:** This document is a **handoff**. The audit is complete; **Batch A is implemented** (§9 log).
> Continue by: (1) consulting the `advisor` tool (see §7), (2) re-establishing a build/test baseline (§6) if the tree
> moved, then (3) implementing in the batch order of §5 (Batch B next), running the gates after each batch.
> Steps use checkbox (`- [ ]`) syntax for tracking.

**Date:** 2026-12-23
**Status:** Audit complete (two parallel deep-reads of the guest capture path and the host execution/present path, plus
direct verification of every top finding against the working tree). Implementation: **Batches A + B + C complete**
(2026-12-23, see §9); D1/D2 remain with the maintainer pin-bump workflow (§2.3).
**Scope:** `vm/d3d/guest`, `vm/d3d/host`, `vm/metal/guest`, `vm/metal/host`, and notes on the pinned DXMTRS tree
(`build/wine-arm64-src/dxmt` @ `694bf263`).

**Goal:** remove the remaining per-call / per-frame CPU overhead in the D3D12 forwarding pipeline (guest capture →
ring transport → host dispatch → DXMTRS → Metal), complementary to the in-flight Wave 4 work.

---

## 0. Relationship to Wave 4 (do not duplicate)

The uncommitted working tree carries Wave 4 (`docs/superpowers/specs/2026-11-25-dxmtrs-vm-wave4-design.md`, Tasks 1–5):
submit_lock/drain_others skips for `Queue::Signal`/`Wait`, `rings_lock`→rwlock, O(1) fence-relay hashing + relay
linked lists, the guest `CopyDescriptors` `dst_sizes==nullptr` fix + 2-counter CPU-heap drain protocol + packed
atomics, guest proxy caching (PrivateData/GetDesc/SwapChain queries), and DXMT GPU timestamps / MTLSharedEvent
timeline / Null-sentinel drop / cross-list OrderState / lobby clear-fold fix.

**None of the findings below overlap Wave 4's task list** (verified by grep over the design doc). Wave 4 also has
uncommitted edits in `vm/metal/host/src/executor.rs` (+306: blob_hold/Ring Drop, pool_hooks batching) and
`vm/d3d/host/src/events.rs`-adjacent areas — **coordinate edits there with the in-flight work** (see §5.4).

## 1. Pipeline recap (verified)

Every D3D call: COM hook (`vm/d3d/guest/src/proxy/hooks.rs`) → `mn_proxy_record`/`mn_proxy_call`
(`registry.rs:970`, `mod.rs:846`) → `WMTForward(155)`/`mn_d3d_unix_call` (`d3d_unix.rs:1391`) → fast path
(`fast_queued_call`, `d3d_unix.rs:1126`) or generic pack (`mn_wm_pack_call`, `marshal.rs:1157`) → ring
(`transport.rs` `put_with`/`mn_ring_reserve`/`mn_ring_publish`) → host consumer (`vm/metal/host/src/executor.rs`
`consume`/`run`) → DXMTRS → Metal. Drained mode flushes via a trap-blob store (vCPU exit).

## 2. Findings register

Verification key: **V** = directly read and confirmed in the audit session; **R** = reported by the exploration
agents with file:line refs, not individually re-read (re-verify before editing).

### 2.1 Host side (`vm/d3d/host`, `vm/metal/host`)

| ID | V | Where | What / why it costs | Fix direction | Class |
|----|---|-------|---------------------|---------------|-------|
| H4 | V | `vm/metal/host/src/executor.rs:917-926` (`run`), `vm/metal/host/src/ring.rs:245-259` (`MnRingView::done`) | `fence(Ordering::SeqCst)` after **every** ring record, but `done()` only publishes `done_seq`/`tail` on sync records, every 64th record, or when caught up — ~63/64 fences guard a publish that didn't happen. | Make `done()` return whether it published; gate the fence + waiter check on that. **Sound** (see §4.1). Do NOT use the "has waiters ever" flag variant (§4.1). | per-record |
| H1 | V | `vm/d3d/host/src/events.rs:324-355` (`mn_d3d_drawable`), `events.rs:73-91` (`STATE`, `of`) | Global `STATE: Mutex<EventsState>` + linear scan of `state.all` on **every present**; `SeqCst` mirror-slot bump + refcount when a shown-event is armed. | Cache the per-context `Events*` (effectively one context) instead of scanning; atomize the counter path; keep the mutex for arm/disarm only. | per-frame |
| H6 | V | `vm/d3d/host/src/events.rs:467-498` (`mn_d3d_fence_raise`/`set`), `slot_of` at `421-433` | Same global mutex + bucket scan + `SeqCst` refcount per **fence signal**. Wave 4 hashed the fence *relay* path, not these. | Store the mirror slot pointer in the native fence wrapper (or atomic side table) so raising is a lock-free CAS; mutex only for arm/disarm. | per-call |
| H2 | V | `vm/d3d/host/src/dispatch.rs:244-252` (`present`), `vm/metal/host/src/wm/present.rs:378-395` (`mn_wm_on_shown`) | Every native present allocates a fresh `RcBlock` + `addPresentedHandler:` although the block captures only constant-per-context values (`shown` fn + ctx_id). | Cache one block per context; or skip registration when no shown-event is armed AND the drawables mirror is inactive (both no-ops then — `events.rs:333-344`). Careful: the shown mirror counter IS consumed by guest pacing when the mirror is active (§4.2). | per-frame |
| H3 | V | `vm/metal/host/src/wm/dispatch.rs:226-244` (`mn_wm_present_probe_of`), called from `vm/d3d/host/src/dispatch.rs:236-239` | Presenter-fallback path locks global `CTXS` + linear scan on **every present**, *before* the `probing()` env check (`present.rs:435`) that usually makes it a no-op. | Check `probing()` before taking the lock; or stash the `MnWmCtx*` in the `PRESENTER` atomic. | per-frame |
| H5 | V | `vm/metal/host/src/executor.rs:999-1001` (`consume` spin) | `now_ns()` (`clock_gettime`, ~20-25 ns) on **every** spin iteration for up to 200 µs of idle. The spin itself is deliberate (`vm/metal/host/executor.h:28-33`) — don't remove it. | Read the clock every N iterations (e.g. 64) or use `__cntvct_v`. | per-call |
| H8 | R | `vm/d3d/host/src/dispatch.rs:718-721,741`, `vm/d3d/host/src/memory.rs:356-374` | `mn_d3d_memory_begin`/`end` TLS churn on **every** D3D call even when nothing is arena-allocated. | Skip both when `!arena_backed \|\| reply.is_null()`. | per-call (micro) |
| H9 | R | `vm/d3d/host/src/native.rs:176-288` | Identity map is a global `RwLock<HashMap>`; write lock per QI binding (`mn_d3d_identity_add`:261) and release (`_drop`:276), read lock per lookup (`_of`:248). | Shard by pointer hash (blob-table pattern, `executor.rs:287-309`) or fold into the handle table's seqlock chunks. | per-call |
| H7 | R | `vm/d3d/host/src/htable.rs:554-571` (`mn_ht_get`) | Seqlock re-check does a second `Acquire` load of `state` (line ~563). | Downgrade the re-check load to `Relaxed` (the first validated `Acquire` already orders the payload). | per-call (micro) |

### 2.2 Guest side (`vm/metal/guest`, `vm/d3d/guest`)

| ID | V | Where | What / why it costs | Fix direction | Class |
|----|---|-------|---------------------|---------------|-------|
| G1 | V | `vm/metal/guest/src/d3d_unix.rs:1436-1458`, `transport.rs:373-380` (`put`) | Generic (non-fast) path packs params into a TLS `rec` buffer, then `mn_queue` copies `rec` → ring: **2 full memcpys** per call. PSO blobs can be 10s of KB. The fast path already writes straight into the ring via `put_with`'s fill closure. | Reserve-and-pack directly into the ring slot when the packed size is known up front; keep the intermediate buffer where `mn_wm_unwind`/regions need it. | per-call |
| G2 | V | `vm/metal/guest/src/transport.rs:338-370` (`put_with`) | `mn_ring_publish` (Release store to shared `hdr.head` + `parked` check) on **every** record. Consumer side already batches every 64 (`ring.rs:245-259`); producer doesn't. | Batch async publishes to flush/yield points; **sync records must publish immediately**. Riskiest item — see §4.3. | per-call |
| G3 | V(partial) | `vm/metal/guest/src/d3d_unix.rs:1392,1419-1423,1126-1158`, `registry.rs:970-1007` | Stacked per-call overhead: `ensure_init()` atomic check per call; `FAST_CALLS.get_or_init(...).get(id).copied()` (~24-byte copy) per call; recorder-token TLS dance; two passes over the params block in `fast_queued_call`. | Cache the `FastCall` in the generated dispatch entry; fuse the param passes; hoist `ensure_init` behind a relaxed flag. | per-call |
| G4 | V | `vm/metal/guest/src/transport.rs:399-421` (`wait_done`), `738-768` (`mn_notify_wait`) | After the spin budget, **each** iteration: `MN_CTRL_WAIT` ioctl + fence-fd alloc + `poll(…,1000)` + `close(ffd)`. Syscall churn + fd-exhaustion risk with many threads. Same pattern in `mn_notify_wait`. | Persistent per-ring eventfd, or route through the existing notify-blob machinery. | per-frame |
| G5 | V | `vm/metal/guest/src/d3d_unix.rs:845-884` (listener) | `clock_gettime` on **every** listener-loop iteration purely for the 5 s trace interval — ungated even when tracing is off (`TRACE_STATE` is `None`). | Gate on `TRACE_STATE.get().is_some()`. | per-frame |
| G7 | R | `vm/d3d/guest/src/proxy/descriptors.rs:120-133` (`begin/end_global_drain`), `228-282` (`stamp_state`), `284+` (`rollback_stamp`) | `SeqCst` fetch_add/CAS loops per `ExecuteCommandLists`/`Close`/`Reset`/ClearUAV; locked ops are 20-100 ns, worse under FEX. | Audit whether the `EPOCH_SEQ`/`DRAINED_EPOCH` total order is load-bearing (§4.4); downgrade to AcqRel only if provably safe. This is Wave 4's new protocol — touch carefully. | per-frame |
| G8 | R | `vm/d3d/guest/src/proxy/hooks.rs:1494,1564,1594` | 3 redundant `mn_proxy_now_us()` (`clock_gettime`) reads per present when tracing is off. **CORRECTED 2026-12-23:** `t_host` also feeds `mn_proxy_record_present_latency` (`cache.rs:131-185`), which drives `D3D12_BACKOFF` adaptive flood throttling **unconditionally** — skipping it when tracing is off breaks flood protection. | ~~Skip `t_host` when `mn_proxy_tracing() == 0`.~~ Safe revision: gate on `d3d12 && !minimised && !(flags & DXGI_PRESENT_TEST)` and pass `now_after` into an internal `record_present_latency_at` helper (saves 1 clock per active D3D12 present). Do in Batch B with G10 (§9.2). | per-frame (micro) |
| G10 | R | `vm/d3d/guest/src/proxy/cache.rs:230-273` | `mn_proxy_resource_desc_get/set` lock `o.inner` per call though the desc is write-once at creation. | Atomic "known" flag + immutable snapshot. | rare→per-frame |
| G9 | R | `vm/metal/guest/src/types.rs:193-199`, `ring.rs:16-23`, `vm/metal/ring.h:20` | `MnRec` header is 16 B + payload padded to 8 (~15-30% wire overhead on typical 40-100 B records). | Compressible (e.g. 8-byte header) but it is a **wire-format change** — lowest priority, needs both ends + loopback tests. | per-call (bandwidth) |

### 2.3 DXMTRS (`build/wine-arm64-src/dxmt`, pinned external repo)

| ID | V | Where | What / why it costs | Fix direction | Class |
|----|---|-------|---------------------|---------------|-------|
| D1 | V | `src/d3d12/src/queue/merge.rs:1273-1349` (refusal stats), acceptance doc `docs/testing/acceptance-dxmt-gpu-efficiency.md:34-35` | Barrier refusals dominate merge refusals (32.9-35/frame vs 1.9-3.0 merges/frame in SMITE 2). **Verified:** the merge planner already restarts after a refusal (`queue.rs:2388-2431` continues from the next pass with a fresh base) — "resume after refusal" is NOT a lost lever. Wave 4 Task 3.1/3.3 covers part (clear-fold, OrderState). | Run with `DXMT_STATS=1` and read the per-category refusal counters already instrumented at `merge.rs:1315-1345` to see which category dominates now; that decides whether a held-back-barrier rule is worth building. Needs a game run (maintainer). | measurement |
| D2 | V | `src/d3d12/src/queue.rs:3180-3194` (also `3004`, `3326-3327`) | Per-encoder `Vec` allocations (`frag_waits`, `vtx_waits`, `pre_owners`) in the submit loop. | Move to `commit_guard` scratch like `MergePlan` already does. Minor. | per-frame (micro) |

Note: changes in the DXMTRS tree mean a new `DXMT_COMMIT` pin bump (`dxmt/pins`) — a maintainer workflow; do the
edit + build check there, leave commit/push/pin to the user unless asked.

## 3. Already well-optimized (do NOT re-suggest)

Map caching + no-op Unmap (`hooks.rs:568-587,623-639`); fence mirror polling (`hooks.rs:730-743,803-813`,
`cache.rs:635-669`); async Close/Reset ("Optimization #3", `hooks.rs:3078-3423`); GPU-VA/heap-start/descriptor-increment
caching (`hooks.rs:2966-3076`); descriptor span `LAST_SPAN` hint (`descriptors.rs:178-212`); scratch-blob reuse
(`marshal.rs:355-415`); TLS rec/reply buffers (`d3d_unix.rs:1191-1207`); batched autorelease pools
(`executor.rs:948-971,1419-1430`, `marshal.rs:1369-1374`); lock-free handle-table fast path (`htable.rs:554-571`);
per-ring scratch arena with chunk reuse (`marshal.rs:270-282,1016-1037`); inline read-only passthrough
(`marshal.rs:458-463`); seqlock arena snapshot (`memory.rs:412-465`); ring consumer publish batching + correct
park/wake Dekker (`ring.rs:245-271,320-334`); spin/park tuning is deliberate (`executor.h:28-33`); high-priority
MTLCommandQueues (`invoke.rs:78-97,227-235`, commit fd84a98f); guest FastCall packing + present-flood cap
(commits f38605e4, fd84a98f); `ctx_of` caches `*mut Ctx` (`wm/dispatch.rs:84-141`); `mn_d3d_fence_gone` early-exit
(`events.rs:442`); `mn_window_place` main-thread dispatch is correct as-is (`window.rs:134-158`).

## 4. Correctness analyses (load-bearing — re-read before editing)

### 4.1 H4: why publish-gating is sound, and why the flag variant is not

The Dekker pair is `run()`'s `fence(SeqCst)` (`executor.rs:922`) vs `add_waiter`'s `fence(SeqCst)`
(`executor.rs:1676`): consumer stores `done_seq` → fence → loads `nwaiters`; waiter pushes → stores `nwaiters` →
fence → `complete_waiters` re-checks `done_seq` under `wake_lock`. At least one side must see the other's store.
The fence is only semantically needed **when a new `done_seq` is published** — if `done()` published nothing
(non-sync, `pending < 64`, not caught up: `ring.rs:249-253`), there is no new completion to deliver, and waiters
added concurrently re-check the *last published* `done_seq` under the lock. Gating the fence on "did this record
publish" preserves the pair for every publishing record.

The tempting alternative — skip the fence when a per-ring "has waiters ever" flag is false — has a narrow
missed-wakeup race: the consumer's `nwaiters` load can be satisfied before its `done` store is globally visible
(no fence), and the first `add_waiter`'s `complete_waiters` can load the stale `done`; both miss → the waiter is
only recovered by the *next* `run()` on that ring, which may never come if the guest then blocks on the fence
(idle + `WaitForSingleObject`) → hang. Do not use it.

### 4.2 H2: what the shown handler actually feeds

`mn_d3d_drawable(ctx,1)` (from the presented handler) bumps the shown mirror slot and posts the guest shown event
(`events.rs:337-354`). The guest consumes the shown counter in `pace_before` (`vm/d3d/guest/src/proxy/pacing.rs:609-631`)
**whenever the drawables mirror is active** (`p.drawables` non-null), independent of whether the shown event is
armed. So: block caching is always safe; skipping registration is only safe when the mirror is inactive
(`(*e).slots < MN_D3D_MIRROR_DRAWABLES`) AND no shown event is armed.

### 4.3 G2: publish batching hazards

`hdr.head` publication gates the host consumer's `next()` (`ring.rs:194-241`) and the park/wake protocol
(`try_park`/`unpark`, `ring.rs:262-276`; guest side `transport.rs` wake_cb). Batching async publishes must:
keep `MN_REC_SYNC` records publishing immediately; publish at every flush/yield point (`mn_flush`, drained-mode
trap flush `transport.rs:313-321`, thread-exit NOP `transport.rs:432-437`); and not break the guest's own
`wait_done` (which reads `done_seq`, published by the *host* — unaffected) or the host's `seen` catch-up logic.
Stress-test with the loopback gate + multi-thread recorders before landing.

### 4.4 G7: SeqCst audit scope

`begin_global_drain`/`end_global_drain` (`descriptors.rs:120-133`) and `stamp_state`/`rollback_stamp`
(`descriptors.rs:228+`) implement Wave 4's 2-counter epoch protocol (`g_epoch_seq`, `g_drained_epoch`, packed
`(epoch<<16)|tid` heap states). The design doc claims "mathematical race freedom" from the SeqCst total order
across `EPOCH_SEQ`/`DRAINED_EPOCH`/per-heap states. Before downgrading any ordering: enumerate the cross-field
invariants the protocol relies on (drain epoch vs writer/reader stamps vs `MULTI_THREAD_TID` handoff) and prove
each pair only needs AcqRel, or leave it. If in doubt, leave SeqCst — these are per-frame-count calls, not per-record.

## 5. Implementation plan (batch order)

### 5.1 Batch A — trivial, local, no protocol change (do first)
- [x] H4: `done()` returns published-flag; gate fence + waiter check (`executor.rs`, `ring.rs` host)
- [x] H2: cache the presented-handler block per context (`dispatch.rs`, `present.rs`) — implemented as a per-`ctx_id`
      `ShownHandler` cache (NOT skip-registration; see §9.2)
- [x] H3: `probing()` check before `CTXS` lock (`wm/dispatch.rs`)
- [x] G5: gate listener clock reads on `TRACE_STATE` (`d3d_unix.rs`)
- [x] H8: skip memory begin/end when not arena-backed (`dispatch.rs`)
- [x] H5: throttle spin clock reads (`executor.rs`)
- [~] G8: **DROPPED from Batch A** — unsafe as written; `t_host` feeds `mn_proxy_record_present_latency`
      (adaptive `D3D12_BACKOFF` flood control) unconditionally, not just tracing. Re-scope as a 1-call dedup in
      Batch B alongside G10 (§9.2).

### 5.2 Batch B — contained refactors
- [x] H1+H6: per-context `Events*` cache + atomized counter/raise path (`events.rs`) — implemented as the
      advisor-reviewed 3-lock split (`EVENTS_MAP` RwLock / `FENCE_TABLE` RwLock / `RELAY_LOCK` Mutex,
      partial order EM → {FT, RL}), O(1) ctx lookup, exact memory orderings, inline raise/set, out-of-lock
      `relay_alloc` + `RelayTargets::One`, and the `ended` flag for hazard 4 (§9.3)
- [x] H7: `Relaxed` seqlock re-check (`htable.rs`)
- [x] H9: shard the identity map (`native.rs`) — 64 cache-line-aligned shards
- [x] G10: lock-free write-once `GetDesc` (`cache.rs`, `registry.rs`) — `OnceLock`/`AtomicU64` on `MnObj`
- [x] G3: FastCall caching + fused param passes (`d3d_unix.rs`, generated dispatch) — single `UnixInit`
      `OnceLock` borrow + single-handle `fast_queued_call` specialization (no `d3d-gen` changes)

### 5.3 Batch C — protocol-level (design + stress tests first; consider env kill-switches per repo convention)
- [x] G1: direct ring packing for the generic path (`d3d_unix.rs`, `marshal.rs`, `transport.rs`) — landed as the
      advisor-proven two-phase uncommitted peek/commit (`mn_ring_peek_slot`/`mn_ring_commit_slot` +
      `pack_send_proto`), with the `scratch_alloc` re-entrancy fix (deferred blob frees) and the
      `MN_TRANSPORT_DIRECT_PACK` kill-switch (default ON); verified byte-for-byte against the legacy path in unit
      tests and end-to-end through the loopback gate at both polarities (§9.3)
- [x] G4: persistent wait fds / notify-blob routing (`transport.rs` + host ctrl side) — **closed, no change**:
      verified the virtio-gpu fence is genuinely held until completion (not a hot spin), `wait_done` runs 0×/frame
      in drained D3D, and every fix option costs more than it saves (§9.3)
- [x] G2: async publish batching (`transport.rs`, `ring.rs` guest) — §4.3 hazards — **closed, no batching**:
      proven unsound for any `N > 1` (cross-thread `drain_others`, the Wave 4 epoch protocol, `mn_executor_snapshot`,
      `predrain`, the non-drained `gap` test); only the zero-risk drained-publish inline landed (§9.3)
- [x] G7: SeqCst audit → downgrade only if proven (§4.4) — **closed, `SeqCst` stays**: the writer/reader claim is a
      load-bearing Dekker pair and every hot op already emits identical x86-64 code under `AcqRel`; audit recorded
      as a doc comment in `descriptors.rs` (§9.3)
- [x] G9: `MnRec` header compression — only if the wire change is worth it (both ends + loopback) — **deferred
      permanently**: ~80 KB/frame (< 0.004% of bandwidth) for a lockstep wire-ABI break across 10+ files with no
      kill-switch (§9.3)

### 5.4 Coordination notes
- `vm/metal/host/src/executor.rs` and `vm/d3d/host/src/events.rs` carry **uncommitted Wave 4 edits** — re-read the
  current working tree before editing (line numbers in §2 are against the 2026-12-23 tree).
- Guest PE (`mnd3d.dll`) changes need `vm/d3d/build-guest.sh` (llvm-mingw + winemetal.dll import libs); host changes
  need `vm/host/build.sh`. DXMTRS changes need the pin-bump workflow (§2.3).
- Repo convention: runtime optimizations get default-ON env kill-switches where they change semantics (see Wave 4's
  `DXMT_D3D12_*=0` pattern); SAFETY comments on every unsafe block; no new mutable statics without a doc-block
  justification (DXMTRS tree's `docs/CONVENTIONS.md` rules apply there).

## 6. Gates (run after each batch)

Fast (must stay green):
```sh
cargo check --offline --locked -p mn-metal-host -p mn-d3d-host -p mn-metal-guest -p mn-d3d-guest
cargo test --offline --locked -p mn-metal-host   # includes executor_test_suite, executor_queue_test_suite
make -C vm/metal ring-test                        # C test against the guest ring lib
make -C vm/d3d                                    # generated tables + tests (ASan/UBSan)
```
Heavy (before handing off): `vm/d3d/build-guest.sh` (guest PE), `vm/host/build.sh` (host app),
`vm/d3d/gate.sh` (full D3D gate — needs VM + native DXMT builds; maintainer-run).

**Baseline caveat:** the audit session's `cargo check` was interrupted before completing — the pre-existing
baseline (with Wave 4's uncommitted work) is **unknown**. Establish it before the first edit so new failures are
attributable. (`rtk` from the root AGENTS.md is not installed on this machine; use plain commands.)

## 7. Continuing after a restart

- The `advisor` tool (Gemini 4 Neon via the `gemini` plugin, `~/.config/opencode/plugins/advisor.ts`) was **broken
  during the audit** (V1-format tool file in a location V2 doesn't scan) and was **ported to V2 plugin form on
  2026-12-23**; the server inventory shows it `active` (`opencode api get /api/plugin`). It registers a **native**
  tool named `advisor` with `codemode: false` — it will NOT appear in Code Mode `search(...)`; call it as a native
  tool. Per the root AGENTS.md, consult it before implementing (pass file paths + focused questions, e.g. the §4
  analyses and the batch plan).
- If the advisor call is rejected by the harness in a fresh session, verify with
  `opencode api get /api/plugin | grep gemini` and check `~/.local/share/opencode/log/opencode.log` for
  `loading plugin ... advisor.ts`; a `/reload` in the TUI forces a full reload.
- Then: baseline (§6) → Batch A → gates → Batch B → gates → Batch C (design first) → heavy gates → report.

## 8. Audit provenance

Two parallel exploration agents (guest capture path; host execution/present path) on 2026-12-23, followed by direct
verification of H1-H6, G1, G2, G4, G5 and the DXMTRS merge-planner claims against the working tree. Findings marked
**R** in §2 came from the agents with file:line refs and were not individually re-read — re-verify before editing.

## 9. Implementation log

### 9.1 Batch A (2026-12-23) — complete, gates green

**Process:** advisor consulted first (§7 workflow) with the §4 analyses + batch plan; it re-audited all 7 Batch A
items against the live working tree (including uncommitted Wave 4 diffs) before any edit. Baseline established on the
unmodified tree first: `cargo check` (4 crates), `cargo test` (4 crates), `make -C vm/metal ring-test`,
`make -C vm/d3d` — all green pre-edit, so post-edit failures would be attributable.

**Landed (working tree, on top of uncommitted Wave 4 — no commits, matching §5.4):**
- **H4** — `MnRingView::done()` now returns whether it published `done_seq`/`tail` (`vm/metal/host/src/ring.rs`);
  `run()` gates the `SeqCst` fence + `nwaiters` check + `complete_waiters` on that flag (`executor.rs`). §4.1
  soundness argument re-verified by the advisor: every publishing record keeps the Dekker pair with `add_waiter`;
  non-publishing records touch no completion state. Note: live D3D12 rings are drained (`mn_drained()`) and already
  return before the fence — H4/H5 accelerate non-drained winemetal/test rings.
- **H2** — new `ShownHandler` (immutable `RcBlock` wrapper, `unsafe impl Send/Sync` with SAFETY comments) in
  `vm/metal/host/src/wm/present.rs`; per-`ctx_id` cache (`SHOWN_HANDLERS` + `shown_handler_for`/`evict_shown_handler`)
  in `vm/d3d/host/src/dispatch.rs`; `present()` clones the cached block (atomic `_Block_copy`, no heap alloc) and
  calls `addPresentedHandler:` outside the mutex; `context_end` evicts. `mn_wm_on_shown` kept intact (C ABI + lib.rs
  export). Keyed by `ctx_id`, NOT stored on `MnWmCtx`: DXMT's present hook often runs on the presenter thread where
  `CUR.get().c` is null. Skip-registration was rejected (§4.2): the mirror is active in practice, so the skip would
  almost never fire and risks desyncing `presented - shown`.
- **H3** — `probing()` is `pub(super)`; `mn_wm_present_probe_of` early-returns before the `CTXS` lock, and
  `mn_wm_present_probe` early-returns before the `presented` load (both no-op-equivalent).
- **H8** — dispatch gates `mn_d3d_memory_begin`/`_end` on `track_mem = arena_backed && !reply.is_null()`. Re-verified
  independently: `mn_d3d_memory_largest` is only read from `create_stub!` (`native.rs:1383`) and `mn_d3d_memory_want`
  only from `room_for` (`native.rs:1613`) — both arena-rule methods, always tracked; `CALL` baseline is
  `creation=false, need=0`, restored by `memory_end` after every tracked call.
- **H5** — `consume()` arms `idle` lazily on the busy→idle transition (drops the per-record `now_ns()`), reads the
  clock at most every 64 spin iterations, and skips the spin block entirely when `spin_ns == 0` (exact 0-spin
  preserved, without the old per-iteration clock churn).
- **G5** — listener hoists `TRACE_STATE.get().is_some()` out of the loop (`d3d_unix.rs`); `TRACE_STATE` is finalized
  in `ensure_init()` before the listener starts (or `EVENTS_READY` is set), so the hoisted read is stable.

**Dropped:** G8 (§2.2 corrected row) — re-verification showed `t_host` feeds adaptive flood control, not just
tracing. Deferred to Batch B as the safe 1-call dedup with G10.

**New tests (all passing):**
- `ring::tests::ring_done_publish_gating` — 100-record async burst: `done()` false for 1..63/65..99, true at 64 and
  on catch-up (100); sync record publishes immediately.
- `executor::tests::executor_waiter_publish_gating_and_spin_zero_park` — non-drained ring, consumer blocked on
  record 1, 80 queued async records; waiters for seq 30 and 81 fire exactly when records 64/81 publish (H4 Dekker
  path end-to-end via `MN_CTRL_WAIT` + mock fence); then asserts prompt park with `MN_EXECUTOR_SPIN_US=0` (H5).
- `wm::present::tests::shown_handler_clone_shares_block_and_fires` — clone shares the block pointer (no alloc) and
  the block invokes the captured callback with the captured ctx.
- `dispatch::tests::shown_handler_cache_identity_and_eviction` — same `ctx_id` reuses one block; different id gets
  its own; eviction forces reallocation.
- `dispatch::tests::untracked_dispatch_leaves_memory_call_baseline` — async + sync non-arena dispatches reach the
  stub, return 0 (never `MN_D3D_NEED_ARENA`), and leave `CALL` at baseline.

**Gates after Batch A (all green):** `cargo check` (4 crates + `mn-metal-guest --features d3d-unix` and
`d3d-unix,d3d-loopback` — the default gate does NOT compile `d3d_unix.rs`, so always check the feature variants for
guest-side edits); `cargo test` (4 crates: 37+16+2+29 passed, 0 failed, no warnings); `make -C vm/metal ring-test`
(records/park/corrupt ok); `make -C vm/d3d` (up to date — no C-side changes).

**Not run (heavy, maintainer):** `vm/d3d/build-guest.sh`, `vm/host/build.sh`, `vm/d3d/gate.sh`. Note `winemetal.so`
(G5) only takes effect in-VM after an image rebuild; host changes need `vm/host/build.sh` to reach the app binary.

### 9.2 Batch B (2026-12-23) — complete, gates green

**Process:** advisor design review first (it re-audited every Batch B item against the live tree and produced a
per-file implementation plan); items landed in its recommended order H7 → H9 → G10 → G8 → G3 → H1+H6, each with
gates re-run. No env kill-switches (no wire/observable-semantics changes — same convention call as Batch A and
Wave 4's `rings_lock` precedent).

**Landed (working tree, on top of Wave 4 + Batch A — no commits):**
- **H7** — `mn_ht_get` seqlock re-check downgraded `Acquire`→`Relaxed` (`wm/htable.rs`). Soundness: the payload
  load's own `Acquire` already prevents the re-check from being reordered before it; writers invalidate `state`
  (Release) before mutating `obj` on unbind and store `obj` (Release) before publishing `state` on bind — verified
  against `unbind_entry`/`bind_impl`/`pop_pool` before editing.
- **H9** — identity map sharded across 64 cache-line-aligned `RwLock<Option<HashMap>>` shards keyed by pointer
  (`native.rs`, mirrors the executor's `BlobShard`); untouched shards stay allocation-free. Re-verified first:
  `mn_d3d_memory_largest`/`_want`-style caller audit not needed here, but all three entry points confirmed
  key-consistent (obj pointer only).
- **G10** — write-once caches (`frequency`, `desc12`, `desc12_1`, `queue_desc12`, `heap_desc12`, `scaler_desc`)
  moved out of `Mutex<MnObjInner>` onto `MnObj` as `AtomicU64`/`OnceLock` (`registry.rs`, `cache.rs`). First-`set`-wins
  is safe because descs are immutable per COM object; the only cross-writer difference is never-read padding bytes
  (52..56). `gpu_va` invalidation side effects kept unconditional per call.
- **G8 (re-scoped)** — `mn_proxy_record_present_latency` split into a thin C-ABI wrapper + internal
  `record_present_latency_at(host_us, now, …)`; `present`/`present1` gate `t_host` on
  `d3d12 && !minimised && !(flags & DXGI_PRESENT_TEST)`; `finish_present` reads the clock at most once and reuses
  it for the latency record and the tracing phase. Active D3D12 presents go 3→2 clock reads, D3D11/minimised/TEST
  presents 2→0; `D3D12_BACKOFF` flood protection preserved identically.
- **G3** — `ONCE`/`READY`/`SPECIAL_IDS`/`FAST_CALLS` consolidated into one `OnceLock<UnixInit>`; per-call cost is
  now a single acquire load + in-place `FastCall` borrow (no 24-byte copy). `TRACE_STATE` is finalized inside the
  init closure **before** `events()` (listener-safe). `fast_queued_call`: WoW64 flag hoisted per call
  (`proxy_handle_at`), and the dominant `nfields==1 && offs[0]==0` shape validates-then-writes the handle directly
  (no double-write of `dst[0..8]`, no second pass). No `d3d-gen`/`MnWmCall` ABI changes.
- **H1+H6** — `events.rs` rewritten around the advisor-proven 3-lock split: `EVENTS_MAP: RwLock<EventsMap>`
  (O(1) lookup: 64-slot direct-indexed fast table + overflow list), `FENCE_TABLE: RwLock<FenceTable>` (inline
  raise/set under the read lock with **zero refcount churn** — the lock itself keeps the entry's `Events`/mirror
  alive), `RELAY_LOCK: Mutex` (relay list arm/disarm only). Strict partial order `EVENTS_MAP → {FENCE_TABLE,
  RELAY_LOCK}`, never FT+RL simultaneously; all `put_n`/`mn_notifyq_post` calls run lock-free. Memory orderings
  per the advisor's table: mirror counters `Release` (pairs with guest `Acquire` reads in pacing/hooks),
  `mn_d3d_mirror_raise` CAS-success stays `Release` (load-bearing — guest reads GPU-written shared memory right
  after), `refs` Relaxed-inc / AcqRel-dec + `fence(Acquire)` on final drop (std-Arc pattern), `shown_event`
  Relaxed (opaque token; the mirror counter is the load-bearing channel), `LIVE` Relaxed/AcqRel. Relay path:
  lookup+temp-ref under read locks → `relay_alloc` **outside all locks** → `RELAY_LOCK` arm; `RelayTargets::One`
  removes the per-`Queue::Signal` `Vec` heap alloc (~30/frame); `ended` flag (set under `RELAY_LOCK` by
  `events_end`) makes a relay allocated concurrently with teardown unlink cleanly (hazard 4) — optimistic
  load→fetch_add→revalidate was proven **unsound** (preemption UAF) and rejected in favor of this.
  Key discovery that re-scoped H6: `mn_d3d_fence_raise` has **zero production callers** (tests only); the real
  per-fence-signal cost was `mn_d3d_fence_relay` holding the global mutex across three heap allocations while
  colliding with `fire()` and `mn_d3d_drawable`.

**Bug caught by the new tests:** the first `events_attach` overflow-replacement implementation swapped the old
entry out without inserting the replacement (orphaning it) — `drawable_after_events_end_and_attach_replacement`
failed on the first run and the fix is in. (Fast path was correct; production ctx_id is < 64, but the overflow
path is now tested.)

**New tests (all passing, concurrency re-run 3× stable):**
- `native::tests::identity_shards_isolate_keys`, `identity_map_concurrent_add_drop_of` (H9)
- `cache::tests::desc_caches_concurrent_set_get_stress` (G10 — 4 threads hammering set/set/get on one object)
- `cache::tests::record_present_latency_at_matches_wrapper_and_drives_cadence` (G8 — wrapper equivalence +
  deterministic gameplay-cadence control that the internal clock read previously made untestable)
- `events::tests::drawable_after_events_end_and_attach_replacement` (H1 hazards 1 & 3 + overflow path)
- `events::tests::concurrent_drawable_fence_ops_vs_events_end_and_attach` (H1/H6 hazards 2 & 4 — scoped-thread
  hammer of drawable/raise/set/relay/fire/gone vs `events_end` + re-attach, asserting `events_live()==0`)

**Gates after Batch B (all green):** `cargo check` ×4 crates + `mn-metal-guest --features d3d-unix` and
`d3d-unix,d3d-loopback`; `cargo test` ×4 crates (39+20+2+29 passed, 0 failed, no warnings); guest feature test
suites (`d3d-unix,ring`: 14; `d3d-unix,d3d-loopback`: 9); `make -C vm/metal ring-test`; `make -C vm/d3d`.

### 9.3 Batch C (2026-12-23) — complete, gates green

**Process:** advisor design review first (it re-audited all five items against the live tree — including the
libkrun fork's virtio-gpu fence path and the generated `d3d-gen/calls.c` table — and narrowed Batch C to **G1 only**;
its plan is at `~/.gemini/antigravity-cli/brain/46308c8a-96c2-4199-bed7-cb7b7529bcb5/implementation_plan.md`).
D1/D2 (the pinned DXMTRS tree) stay with the maintainer pin-bump workflow (§2.3).

**G1 landed — two-phase uncommitted direct packing (the only sound+valuable Batch C item):**
- **Why option (a):** the `calls.c` audit showed ~0% hot-path coverage for static-size direct packing (option b) —
  every hot pointer-free call is already on `fast_queued_call`, while 100% of hot *generic-path* calls carry
  `WMF_IN` regions (per-draw barriers/state sets, `ExecuteCommandLists`, and 10–128 KiB PSO bytecodes), so only
  packing straight into the ring slot removes a real copy.
- **`ring.rs`:** `RingSlot` + `mn_ring_peek_slot`/`mn_ring_commit_slot` — peek writes *nothing* (no `head`, no
  `hdr.head`, no `MN_OP_WRAP`) and mirrors `mn_ring_reserve`'s placement/fullness rules exactly (single `tail`
  refresh, wrap only when the record cannot fit the lap end, marker iff `wrap_pad >= size_of::<MnRec>()`, the 8-byte
  gap skipped by both sides); commit asserts the head is unmoved, writes the marker + header, advances the head.
  `cap` is masked to a multiple of 8 so `mn_wm_emit`'s `n <= cap - len` check cannot admit a `pad8(n)` overflow.
  Gated `cfg(any(feature = "d3d-unix", test))` — the i686 guest config builds `ring` without `d3d-unix`.
- **`marshal.rs` re-entrancy fix (hazard 1):** `scratch_alloc`'s `mn_blob_free` was the *only* transport call
  reachable on the pack success path (audited: `mn_blob_alloc` is pure ioctl; galloc's ring paths hide behind
  `guest_special`/`mn_galloc`, unreachable at `NO_SLOT`; `mn_ghold` is transport-free). A mid-pack free would be a
  ring call clobbering the uncommitted slot — `Scratch` is now `RefCell` with a `retired: Vec<MnBlob>`; frees are
  deferred to `mn_wm_scratch_done` (which also fixes the latent single-`old`-slot use-after-free for >4 MiB
  multi-growth records). `mn_wm_forget` leaks the retired list (fork semantics preserved).
- **`transport.rs` / `d3d_unix.rs`:** one shared protocol (`pack_send_proto` + `PackDecision`
  {RetryMax, Abort, CommitAsync, CommitSync}) with per-config hooks: production (`mn_pack_send` over `ThreadRing`:
  trap-flush/yield on full, `publish_ring`, drained flush+`done_seq` or `wait_done`), loopback (over the new
  `mn_loopback_ring` accessor in `loopback.c` + `mn_flush`), and the test sink (real peek/commit + simulated reply).
  The generic path packs into the slot via a closure that preserves the exact legacy semantics: FOREIGN reporting,
  `pack_async` promotion, trace counters, `MN_D3D_NEED_ARENA` retry (up to 8), `mn_wm_unwind` exactly once (the new
  `packed` flag distinguishes pack-failure — already unwound by `pack_inner` — from host-status failure), and the
  post-unpack fence/pieces/map fixups. `REFUSED`/`LOCAL` now early-return before touching buffers/ring.
- **Adaptive capacity + one-shot retry:** initial `min_cap` = `pad8(params_size)` (exact for pointer-free calls,
  precomputed per call id at init) or `.max(4096)` for pointer-bearing calls; `BUFFER_TOO_SMALL` retries once at
  `MN_REC_MAX` (re-peeking the fresh head — the failed pack's unwind may have moved it via deferred frees).
- **Kill-switch:** `MN_TRANSPORT_DIRECT_PACK` (default ON; only an explicit leading `0` disables — repo convention).
  `d3d-unix` now implies `ring` (every real config already had it; removes all cfg duplication).
- **G2 micro-cleanup landed:** `publish_ring` inlines the drained `head.store(Release)` (the `mn_ring_publish(None)`
  wrapper's wake machinery was dead weight per record).

**Closed with verified evidence (no code change beyond the above):**
- **G2 batching — NO-GO:** drained mode already skips the wake machinery (`wake = None` → one Release store per
  record); deferring `hdr.head` across `mn_queue`/`mn_send` is unsound for any `N > 1` — it breaks cross-thread
  `drain_others` (worker A's unpublished draws vanish when worker B submits), the Wave 4 two-counter
  descriptor/allocator epoch protocol, `mn_executor_snapshot`'s deferred handle release (UAF window), `predrain`
  overlap, and the non-drained `gap` test (causal-blind producer → lost wakeups).
- **G4 — DEFER:** traced end-to-end (`transport.rs` → libkrun fork `worker.rs`/`virtio_gpu.rs`/`rutabaga_dxmt` →
  `executor.rs`): the host *holds* the virtio-gpu fence until `done_seq` advances, so `poll(ffd, 1000)` genuinely
  sleeps (NOT a hot spin); every `ctrl(..., FENCE_FD_OUT)` is paired with `close(ffd)` (≤1 transient fd/thread,
  capped at 63 by `IDX_USED`); `wait_done` runs 0×/frame in drained D3D and `mn_notify_wait` on ~1 listener thread.
  `eventfd` is impossible cross-VM; `usleep` only adds latency; `drm_syncobj` saves <0.1 ms/sec and needs FEX ioctl
  validation + an EROFS rebuild. Recorded here so it is not revisited as a suspected hot spin.
- **G7 — `SeqCst` stays:** the `writer_state`/`reader_state` claim-then-load is a Dekker/SB pair (downgrade = both
  sides observe 0 → concurrent host descriptor RAR violation); `EPOCH_SEQ` vs `hdr.head` needs Store-Load ordering;
  and every hot op is a `load`/`fetch_add`/`CAS` emitting identical x86-64 code under `AcqRel` (0 ns savings).
  Audit recorded as a doc comment above `begin_global_drain` in `descriptors.rs`.
- **G9 — DEFERRED PERMANENTLY:** dropping `seq` (16 B → 8 B) saves ~80 KB/frame (< 0.004% of M5 Pro bandwidth),
  0 syscalls/locks/fences, and breaks the guest↔host wire ABI in lockstep across 10+ files (mandatory EROFS
  rebuild, no kill-switch) while losing wire `seq` self-checking.

**New tests (all passing; concurrency re-run 3× stable):**
- `ring::tests::peek_writes_nothing_and_commit_roundtrips`, `peek_commit_wrap_marker_and_8byte_gap`,
  `peek_abort_leaves_ring_untouched_and_full_ring_is_none`, `peek_refreshes_stale_seen_from_tail` (G1 primitives)
- `marshal::tests::scratch_alloc_defers_blob_free_until_scratch_done` (deferred frees + `mn_wm_forget`)
- `d3d_unix::tests::direct_pack_matches_legacy_byte_for_byte` — full-path parity (direct vs `FORCE_LEGACY`) across
  7 shapes × flag combos, byte-for-byte modulo documented volatile ranges (handle-out, scratch blob ids)
- `d3d_unix::tests::direct_pack_wrap_boundary_and_abort_invariants` — wrap at room 8/16/64/88/96/4096 (marker vs
  8-byte gap vs exact-fit), the `MN_REC_MAX` retry via `on_full` drain, invalid-handle abort invariants, and
  scratch-spill + scratch-growth (retire path) under direct packing
- `d3d_unix::tests::direct_pack_concurrent_recorders_keep_ring_integrity` — 4 threads × 100 calls (fast/generic
  async/retry-sized/sync/submit mix) into per-thread rings starting at different near-lap-end positions: exact
  op/len/seq order, payload spot-checks, zero broken rings
- The test shim's `mn_call_flush` now commits `op | MN_REC_SYNC` + payload like production (it previously skipped
  the ring write), so the legacy path's ring output is comparable — and `mn_d3d_arg_async_fast_and_slow_paths`
  was updated to the faithful record sequence (sync records now visible; stronger coverage).

**Gates after Batch C (all green):** `cargo check` ×4 crates + `mn-metal-guest --features d3d-unix` and
`d3d-unix,d3d-loopback` (0 warnings) + cross-target `x86_64`/`i686` linux checks (0 warnings); `cargo test` ×4
crates (90 passed) + guest feature suites (`wm-core,ring`: 16; `d3d-unix,ring`: 22; `d3d-unix,d3d-loopback`: 22);
`make -C vm/metal ring-test`; `make -C vm/d3d`; **`loopback-gate.sh` at both kill-switch polarities
(`MN_TRANSPORT_DIRECT_PACK=1` and `=0`): all 33 D3D12/D3D11/D3D10 programs byte-identical**.

**Follow-up noted (pre-existing, out of scope):** a pointer region whose `count × size` overflows `u32` makes
`region_len` return `u64::MAX`, which reaches `scratch_alloc` → `mn_blob_alloc(u64::MAX)` (debug panic / release
wrap) in *both* the legacy and direct paths — a `len > MN_REC_MAX` guard returning `BUFFER_TOO_SMALL` would fix it.

### 9.4 Next up

D1/D2 (DXMTRS tree: `DXMT_STATS=1` refusal breakdown, `queue.rs` scratch `Vec`s) need the maintainer pin-bump
workflow (§2.3). Heavy gates (`vm/d3d/build-guest.sh`, `vm/host/build.sh`, `vm/d3d/gate.sh`) remain
maintainer-run; note the guest `winemetal.so`/`mnd3d.dll` changes (G1/G3/G5/G8/G10) reach the VM only after an
image rebuild, and a live SMITE 2 A/B trace comparing `MN_TRANSPORT_DIRECT_PACK=1` vs `=0` is the recommended
post-landing validation.