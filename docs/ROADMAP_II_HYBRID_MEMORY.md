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

The first implementation step adds conservative access-pattern labels to the existing memory pools and includes them in memory diagnostics. The next slice classifies uploaded buffer objects from their lifecycle: an object is CPU-write/GPU-read only while it remains in the uploaded-object class; an actual CPU read lock changes it to GPU-write/CPU-read; shader writes, copy destinations, and layer writes remain mixed until CPU consumption is established. The optional direct mapped allocation now requires the CPU-write/GPU-read class as well as the existing device support, mapping, and submission-safety checks. This is a conservative eligibility guard, not an automatic enablement of direct mode.

## Design rules

1. Keep one source of truth for title-memory writes, aliases, and GPU-write flights; do not create a parallel dirty tracker.
2. Treat pool access labels as hints only. Allocation-specific behavior must be classified at the resource/range level before changing placement.
3. Use GPU_UPLOAD/direct mapped memory only when the device reports support and the existing write-combining, fence, and submission-cut rules are satisfied.
4. Preserve fallback paths for unsupported drivers, low BAR capacity, allocation failure, and memory pressure.
5. Never read back write-combined GPU memory over PCIe merely for diagnostics.
6. Keep card-budget accounting and reclamation conservative; never trade correctness or stability for a speculative placement win.

## Implementation sequence

- [x] Phase 1: audit memory placement, staging, dirty tracking, shadow merge, direct-write paths, and budget management.
- [x] Phase 2 (initial slice): classify existing pools by dominant access pattern and expose the classification in memory diagnostics.
- [x] Phase 2 (resource-level, first class): buffer objects are CPU-write/GPU-read while they remain in the uploaded-object class. A CPU read lock changes their classification to GPU-write/CPU-read. A declared shader write, copy destination, or layer write remains mixed unless an actual CPU read is observed, because GPU production alone does not establish CPU consumption. The opt-in direct mapped path permits only CPU-write/GPU-read resources. Diagnostics also separate live CPU-mapped `GPU_UPLOAD` buffer-object copies (count and rounded bytes) from ordinary uploaded copies; existing direct-write counters continue to report in-place writes versus queued fallbacks.
- [ ] Phase 2 (resource-level): classify the remaining shadow-copy, fed-heap, readback, and scratch resource families at their allocation and use sites.
- [ ] Phase 3: evaluate direct GPU-visible memory per eligible resource class; retain the queued-copy fallback.
- [ ] Phase 4: improve dirty-range precision only where profiling shows work remains after existing journals, sub-page masks, and clean-span skips.
- [ ] Phase 5: add adaptive placement only when it can be driven by measured access/transfer behavior and bounded by the existing memory budget.
- [ ] Phase 6: profile descriptor translation and submission overhead; optimize only measured hot paths.
- [ ] Phase 7: verify fence-aware retirement, alias/remap safety, and bounded memory reclamation.
- [ ] Phase 8: run correctness tests and CI, then compare repeatable workloads on the target machine.
- [ ] Phase 9: check the latest upstream Skuza VODKA release, reconcile it, and complete final integration review before any official build.

## Validation gates

- Unit tests for every classification and policy decision.
- Existing shadow/watch/heapfeed/object-direct tests remain green.
- No core game executable or game files modified; no files under `D:\\fox` touched.
- No official game build or package produced during Roadmap II.
- Performance changes require repeatable A/B measurements at 2560×1600 with DLSS Performance and Frame Generation off; report mean, 1% lows, P95/P99 frame time, transfer volume, and VRAM use. A faster mean with worse lows or latency is not an acceptable win.
