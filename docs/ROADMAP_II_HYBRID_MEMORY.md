# VODKA Roadmap II — Hybrid Memory Architecture

## Objective

Reduce avoidable CPU↔GPU transfers and synchronization while preserving the existing title-memory, aliasing, and submission-order guarantees. The implementation is an independent adaptation of public hybrid-memory concepts; it does not copy Kelvaroq source.

## Audited baseline

The current VODKA implementation already provides:

- Per-pool and per-location memory accounting in `hostmem.rs`, with budget and placement decisions in `cardmem.rs`.
- Device-local DEFAULT allocations, CPU-visible GPU_UPLOAD allocations when D3D12 OPTIONS16 reports `GPUUploadHeapSupported`, PC-visible UPLOAD/READBACK allocations, and CUSTOM L0 shared allocations.
- A card-memory budget with a target margin and conservative placement cap.
- Per-page dirty journals, optional 4 KiB sub-page tracking, region epochs, and clean-span/chunk skipping in `watch.rs` and `shadow/cold_skip.rs`.
- Shadow-copy refresh, GPU-write flight tracking, and merge-back that stores only GPU-changed runs.
- Guarded direct-write paths for the fed heap and buffer objects. Their cut/fence/epoch logic is correctness-critical; direct mode is not universally faster and remains opt-in.
- Asynchronous residency for eligible committed read-only textures.

The fed graphics heap is mixed at the pool level: CPU announcements feed bytes the GPU reads, while shader-written ranges stay in the card-side buffer and are not read back by the title. Its direct path therefore keeps the existing per-stripe submission-cut and epoch checks; a pool label must not replace those range-level rules.

The first implementation step adds conservative access-pattern labels to the existing memory pools and includes them in memory diagnostics. The next slice classifies uploaded buffer objects from their lifecycle: an object is CPU-write/GPU-read only while it remains in the uploaded-object class; if its first exit reason is a CPU read lock, it is GPU-write/CPU-read; any other first exit reason remains mixed. The exit is sticky because later uses are mirrored rather than re-entering the uploaded-object class. The optional GPU_UPLOAD allocation holds the same per-object eligibility lock from its final class check through allocation or fallback, so a first class exit cannot race a stale eligibility sample and create an obsolete mapped copy. The direct-write entry point holds that lock through the mapped store and its write-combining drain; the first class-exit transition takes the same lock before changing state, and stale copies use the queued path. Descriptor invalidation runs after the eligibility lock is released. The lock is enabled only for objects created while `LARP_OBJECT_DIRECT` is enabled; the default mode retains the original atomic-only class-exit path. A concurrent regression exercises all four first-exit reasons, and separately verifies that the default-off transition does not wait on the optional mutex. The optional direct mapped allocation now requires the CPU-write/GPU-read class, card-memory budget headroom, device GPU_UPLOAD support, a successful mapping, and the existing submission-safety checks. Diagnostics distinguish queued closes caused by submission/cut ordering from closes queued because the object already left its uploaded class. This is a conservative eligibility guard, not an automatic enablement of direct mode.

## Resource-level access map

| Resource family | Observed data flow | Policy consequence |
|---|---|---|
| Uploaded buffer objects | CPU writes feed GPU reads while the object remains in the class. A first exit caused by a CPU read lock proves GPU-write/CPU-read; any other first exit reason stays mixed because later use is mirrored. | Only the in-class CPU-write/GPU-read state is eligible for the opt-in GPU_UPLOAD copy. Other states are mirrored or treated as mixed. |
| Fed graphics heap | CPU-announced ranges feed GPU reads; shader-written ranges stay in the card-side buffer and are not copied back to title memory. | Mixed at pool level. Keep the existing per-stripe pending-copy, submission-cut, and epoch rules for direct writes. |
| Readback buffers | GPU writes into READBACK resources. Title-facing read locks are nonblocking and consume the newest copy already landed; per-object transfer buffers are reused only after the last submission that used them has completed. | GPU-write/CPU-read; preserve the nonblocking read semantics and fence-aware buffer reuse. |
| Staging arenas | CPU fills upload pieces; submissions copy them to card memory. An arena rewinds only after it has no waiting pieces and its highest consuming submission has finished. | CPU-write/GPU-read; keep the existing submission-based retirement and idle trimming. |
| Generic shadow copies | CPU refreshes changed title-memory ranges; GPU may read and write the copies; the merge path preserves concurrent CPU writes by applying only GPU-changed runs. | Mixed at whole-resource level. Keep existing dirty journals, snapshots, and merge semantics. |
| GPU-owned/alias copies | The copy may be GPU-read or GPU-written, while host-side placement and aliasing determine who can see the same bytes. | Mixed unless a specific resource/range has stronger evidence; do not infer direct-map eligibility from a pool label. |

The audit deliberately leaves mixed families on their existing paths. Their synchronization and alias rules already carry finer-grained truth than a single allocation-wide access label. A mapped GPU_UPLOAD allocation also has a process-wide side effect: VODKA's host code documents that vkd3d-proton may place subsequent ordinary UPLOAD heaps in system memory after the first GPU_UPLOAD heap is made, moving scratch and draw-constant traffic off the card's ReBAR path. This is another reason both direct modes remain opt-in and must be measured in isolation.

## Existing profiling surfaces

Roadmap II does not need a second dirty-page or copy telemetry subsystem. The current diagnostics already expose the measurements needed to decide whether further work is justified:

- `copystat::log`: per-frame submissions, title copies and bytes, refreshes and bytes, skipped pages/bytes, range runs, queries, memory moves, write-watch calls/time, checked versus unchanged bytes, unmapped fallbacks, and guard faults.
- The same report breaks down GPU-write compare/merge scan time and differing ranges, whole-copy work for memory that is not write-watched, slow refresh ranges, and card wait duration.
- `watch.rs` tracks slow write-watch askings (count, accumulated time, and longest call) and the kernel-page journal/sub-page state.
- `shadow/cold_skip.rs` already provides the 2 MiB chunk freshness marks and the `LARP_COLD_SKIP` modes; `LARP_DIRTY_4K` controls the existing 4 KiB sub-page masks.
- The object-direct and fed-heap paths report in-place versus queued writes and bytes. Object-direct diagnostics further separate submission/cut-order fallback from class-exit fallback. Host diagnostics expose mapped-window and card-side scratch allocation counts/bytes, including scratch chunks left in GPU_UPLOAD/ReBAR memory.

Use these counters for the first controlled A/B captures. Only add instrumentation when an important decision variable is not represented; only change dirty-range, descriptor, or submission behavior after the traces identify a measurable bottleneck.

## Design rules

1. Keep one source of truth for title-memory writes, aliases, and GPU-write flights; do not create a parallel dirty tracker.
2. Treat pool access labels as hints only. Allocation-specific behavior must be classified at the resource/range level before changing placement.
3. For the two new opt-in direct-write GPU_UPLOAD routes (uploaded buffer objects and the fed heap), require device support, a valid DXGI card-memory budget sample with enough room for the allocation, and the existing write-combining, fence, and submission-cut rules; missing budget telemetry keeps those routes on their ordinary fallbacks. The pre-existing mapped shadow-window path remains governed by `may_place` and its separate 4 GiB window cap; do not broaden or retune that established path without profiling.
4. Preserve fallback paths for unsupported drivers, low BAR capacity, allocation failure, and memory pressure.
5. Never read back write-combined GPU memory over PCIe merely for diagnostics.
6. Keep card-budget accounting and reclamation conservative; never trade correctness or stability for a speculative placement win.

## Implementation sequence

- [x] Phase 1: audit memory placement, staging, dirty tracking, shadow merge, direct-write paths, and budget management.
- [x] Phase 2 (initial slice): classify existing pools by dominant access pattern and expose the classification in memory diagnostics.
- [x] Phase 2 (resource-level, first class): buffer objects are CPU-write/GPU-read while they remain in the uploaded-object class. If the first exit reason is a CPU read lock, they are GPU-write/CPU-read; any other first exit reason remains mixed. The exit is sticky because later uses are mirrored rather than re-entering the uploaded-object class. A per-object lock serializes direct mapped writes with the class-exit transition only when object-direct mode is enabled; default mode keeps the atomic-only class-exit path. The lock is released before descriptor invalidation. A regression verifies an opted-in class exit cannot complete while a mapped operation still owns the eligibility lock, and proceeds after that operation releases it. Regression tests cover the direct-write race across all four exit reasons (128 simultaneous-start iterations), competing class exits (32 four-way races with exactly one sticky winner), and verify the default-off transition remains independent of the optional mutex. Diagnostics separate live CPU-mapped `GPU_UPLOAD` buffer-object copies (count and rounded bytes) from ordinary uploaded copies; direct-write counters distinguish in-place, submission/cut-queued, and class-exit-queued closes.
- [x] Phase 2 (resource-level audit): map uploaded objects, fed heap, readback buffers, staging arenas, generic shadows, and GPU-owned/alias copies to their observed data flow. Mixed families retain their existing synchronization and are not made direct-map candidates by pool hints.
- [x] Phase 3 (first guarded slice): the opt-in buffer-object GPU_UPLOAD path requires a live CPU-write/GPU-read resource classification, sampled card-memory budget headroom, driver capability, and a successful mapping. Its final eligibility check is serialized with allocation so a class exit cannot race a stale check and create an obsolete mapped allocation. The opt-in fed-heap GPU_UPLOAD path also checks the sampled card-memory budget and device support before mapping, while retaining its per-stripe submission-cut/epoch rules. Both preserve their ordinary device-local/copy fallbacks; live buffer-object mapped-copy count/bytes and reason-separated queued-close diagnostics are reported.
- [x] Phase 3 (CI safety hardening): both optional mapped GPU_UPLOAD paths now require a valid sampled DXGI budget with enough remaining placement headroom; missing/unknown telemetry falls back to the existing path. Both D3D12 mapping entry points use an empty CPU-read range, and a successful-but-null mapping is balanced with `Unmap` and an empty written range before taking the existing fallback. A failed `Map` remains a straight fallback. Unit tests cover unknown budget, exact headroom, cumulative placement, and an exhausted/over-budget card.
- [ ] Phase 3 (measurement): compare mapped GPU_UPLOAD against the existing device-local/queued path on the target hardware before considering any wider eligibility or a default change.
- [ ] Phase 4 (measurement-dependent algorithm): improve dirty-range precision only where profiling shows work remains after existing journals, sub-page masks, and clean-span skips. Added a CI regression for 4 KiB sub-page lookup across the 64 MiB journal-shard boundary, including partial-page starts and end-exclusive ranges; this validates existing semantics without changing the precision policy before profiling.
- [ ] Phase 5: add adaptive placement only when it can be driven by measured access/transfer behavior and bounded by the existing memory budget.
- [ ] Phase 6: profile descriptor translation and submission overhead; optimize only measured hot paths.
- [x] Phase 7 (CI reclamation regression): slab growth is rechecked after heap creation; a deterministic test releases the last live copies during the simulated kernel call and proves the newly created heap is rejected, accounting remains unchanged, and a retry does not create another heap.
- [x] Phase 7 (readback reuse CI regression): the production buffer selector is covered at the exact fence-completion boundary; a buffer's last-use submission must be complete before reuse, and reuse stamps the new consuming submission.
- [x] Phase 7 (alias-lifetime CI regression): loose-window retirement now uses a shared predicate for all alias-resource references; a regression proves a simulated descriptor/list reference blocks retirement until released.
- [x] Phase 7 (code-level safety review): readback buffers and staging arenas are reused only after their last consuming submission completes and no work remains waiting; both ordinary and sweep-batched host retirements are gated at inclusive fence boundaries; window retirement rechecks ownership under the map's write lock and fails closed while alias creation is busy or an off-grid alias is externally referenced; slab growth is rechecked after out-of-lock heap creation against the live/kept-byte budget. Regressions cover target-view invalidation, exact reads during aliased refresh, normal/deferred retirement fence boundaries, busy alias-lock and external alias holds, readback and staging-arena fence reuse, and heap-growth rejection after live copies are released. Device memory-pressure and latency validation remains in Phase 8.
- [ ] Phase 8: run correctness tests and CI, then compare repeatable workloads on the target machine.
- [ ] Phase 9: check the latest upstream Skuza VODKA release, reconcile it, and complete final integration review before any official build.

## Validation gates

- Unit tests for every classification and policy decision.
- Existing shadow/watch/heapfeed/object-direct tests remain green.
- Windows CI runs the `larp-gpu` library tests with `--features diagnostics`, exercising diagnostics-gated test code as well as type-checking the optional feature.
- No core game executable or game files modified; no files under `D:\\fox` touched.
- No official game build or package produced during Roadmap II.
- Performance changes require repeatable A/B measurements at 2560×1600 with DLSS Performance and Frame Generation off; report mean, 1% lows, P95/P99 frame time, transfer volume, and VRAM use. A faster mean with worse lows or latency is not an acceptable win.

### Direct-memory A/B protocol

- Establish the baseline with both `LARP_OBJECT_DIRECT` and `LARP_HEAP_DIRECT` unset or set to `0`.
- Test buffer-object mapping by changing only `LARP_OBJECT_DIRECT=1`; keep heap-direct off so the two direct paths are not conflated.
- Evaluate the fed-heap path separately by restoring object-direct off and changing only `LARP_HEAP_DIRECT=1`.
- Keep the scene/route, graphics settings, driver, shader cache state, capture duration, and background activity the same. Use at least three runs per condition and compare the median result.
- Enable the Full overlay with `LARP_PERF_OVERLAY=1` (or cycle F9 to Full). Capture average FPS/frame time, 1% and 0.1% lows, longest frame, process/PC CPU load and busiest-thread load, GPU busy percentage, copied MB/frame, and VRAM used versus DXGI budget. The low-frame metrics use the overlay's recent-minute window, so warm the scene first and capture a steady 60-second interval.
- Correlate those readings with the diagnostics log: title copy/refresh/skip bytes, write-watch time and checked/unchanged bytes, GPU-write compare/merge time, direct mapped copy count/bytes, in-place versus queued writes, and ordinary UPLOAD scratch chunks kept in card/ReBAR memory. A mapped-path win must not hide regressions caused by later UPLOAD heaps moving to system memory.
- Do not promote either direct path to a default based on one run. Reject a mean-FPS gain that worsens 1% lows, P95/P99 latency, hitching, or VRAM headroom.
