# Final v0.2.9 cache remeasurement

Eight simultaneous expired reads caused eight conditional origin validations in
the baseline and one in the candidate, for both JSON and SSE. Every arm completed
all eight exact useful replies in every pair. The result establishes reduced
duplicate validation on this fixture. It does not establish a general production
speedup.

Candidate source is released v0.2.9, `8e0a53dec0157940c7139aeea4dd280410534a0d`.
Baseline uses the same release archive with only `proxy.rs` and
`response_cache.rs` restored from the parent of cache commit
`be13962ed39c9e6f68c07042e6665238059537b1`. Both release snapshots used the
existing toolchain, offline locked dependencies, two build jobs, fat LTO and one
codegen unit. This compares the complete cache implementation change, including
its deadline handling. The separate mixed benchmark compares whole releases.

The frozen fixture uses an anonymous loopback MCP gateway, a 1,974-byte complete
JSON representation and a 20 ms origin delay. Each observation is completion of
an entire one-call or eight-call batch. It is not a per-request percentile.
Five paired observations per cell ran in AB/BA/AB/BA/AB order.

| Cache state | Calls | Wire | Baseline median ms | Candidate median ms | Paired median candidate minus baseline ms | Candidate faster pairs |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Expired | 1 | JSON | 21.400 | 21.353 | +0.001 | 2/5 |
| Expired | 1 | SSE | 21.367 | 21.594 | +0.160 | 0/5 |
| Expired | 8 | JSON | 22.233 | 21.839 | -0.401 | 5/5 |
| Expired | 8 | SSE | 22.400 | 22.279 | -0.187 | 3/5 |
| Fresh | 1 | JSON | 0.066 | 0.064 | -0.002 | 3/5 |
| Fresh | 1 | SSE | 0.213 | 0.194 | -0.010 | 4/5 |
| Fresh | 8 | JSON | 0.537 | 0.526 | -0.008 | 3/5 |
| Fresh | 8 | SSE | 0.728 | 0.816 | +0.087 | 2/5 |
| No-store | 1 | JSON | 21.359 | 21.510 | +0.122 | 1/5 |
| No-store | 1 | SSE | 62.306 | 62.238 | -0.005 | 3/5 |
| No-store | 8 | JSON | 22.239 | 22.187 | -0.053 | 3/5 |
| No-store | 8 | SSE | 62.688 | 62.627 | -0.012 | 3/5 |

[Machine-readable evidence](cache-final-2026-12-09.json) preserves all paired
values, medians, observed ranges, counts, source and binary identities. Differences
between arm medians and the median paired difference need not agree.

The expired8 JSON latency fell in all five pairs. SSE signs were mixed. Other
small timing differences remain inconclusive on this shared workstation.
No-store SSE took about 62 ms in both arms, with an unattributed extra interval
relative to the 20 ms origin delay. Available diagnostics did not identify its
cause. No inference of eight serial 20 ms waits saved is justified. Allocator
cost, lock wait and actual gate occupancy were not measured.

## Validation and exact receipts

Evidence root is
`/home/qvost/.t3/worktrees/reify/perf-cache-final-remeasure/private/cache-attempt-20261209-01`.

- `build-02/manifest.json` and `{baseline,candidate}/receipt.json` bind successful
  Cargo output to the exact source inventories and read-only binary snapshots.
- `check-02/acceptance-manifest.json` records 24/24 complete acceptance slots.
- `diagnostic-01/manifest.json` records eight separate untimed controls.
- `measure-03/measurement-manifest.json` records 120/120 successful timed batches.
  Each `slot-N/` retains command, stdout, stderr, result, and before/after host
  census outside product timing.
- `measure-03/summary.json` retains all 12 cells and all five pairs per cell.
- `FINAL_REPORT.md` and `FINAL_REPORT.json` contain the full lane report.

The coordinator independently checked both binary hashes, candidate hashes against
the release checkout, every acceptance/timing result and stdout hash, all 648
saved useful replies, and all expired8 conditional counts. Both arms completed
origin body or 304 handling with no cancellations. Process receipts report joined
listeners and empty fixture process groups.

The first pre-Cargo build failure remains in `build/`. The earlier successful
120-batch pass in `measure-02/` remains available but lacked per-batch host census.
The corrected pass is reported above. Neither attempt is silently discarded.

The workstation also ran unrelated Grist/uncede, desktop, browser and T3 activity.
Those processes remained untouched. The shared resource lock was released after
cache cleanup. Historical reports remain unchanged in [round two](round-two-2026-12-08.md).
