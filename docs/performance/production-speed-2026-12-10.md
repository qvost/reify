# Mixed release candidate results, December 10, 2026

The composite candidate completed 12,000 useful calls with zero errors in its 30 cells of the completed 60-cell matrix. Both release comparisons failed the original zero-error quality gate. The v0.2.8 baseline had 523 errors, and the v0.2.9 baseline had 519. These results establish candidate completion on the frozen synthetic fixture. They do not establish a production speedup or independent-arrival capacity.

Service04 ran from `2026-12-10T16:38:21.496463+00:00` to `2026-12-10T17:06:12.640258+00:00`. The December 11 closeout audits saved data and integrates the source replay correction. It adds no timing measurements or product execution. The earlier [mixed release benchmark](production-mixed-2026-12-09.md) remains a separate historical result.

## Workload and accounting

Each release comparison uses five alternating pairs at concurrency 1, 8 and 32. Each cell contains 400 calls, split evenly between two tenants. Origin, gateway and client run in separate processes on loopback. API discovery is outside timing, and mounted calls are browser-free. The origin delay is 5 ms, the request deadline is 20 seconds, and the batch deadline is 120 seconds.

The frozen mixture retains all eight strata, distinct expired keys, and the body, schema, projection, provenance and cache checks.

| Stratum | Calls per cell |
| --- | ---: |
| `api_small_miss_json` | 60 |
| `api_large_nostore_sse` | 40 |
| `api_large_projected_nostore_json` | 60 |
| `api_small_hit_sse` | 60 |
| `api_expired_json` | 40 |
| `document_small_nostore_json` | 60 |
| `document_large_nostore_sse` | 40 |
| `document_large_hit_json` | 40 |

Every matrix cell offered, dispatched and completed all 400 calls. Completed includes failed tool replies. All 1,042 baseline failures were HTTP 200 replies with `result.isError=true` and the retained message `Upstream operation timed out; check the service and retry.` No matrix cell recorded a transport error, unoffered call or counted refusal.

| Comparison | Arm | Cells | Offered | Completed | Useful | Errors |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| v0.2.8 | baseline | 15 | 6,000 | 6,000 | 5,477 | 523 |
| v0.2.8 | candidate | 15 | 6,000 | 6,000 | 6,000 | 0 |
| v0.2.9 | baseline | 15 | 6,000 | 6,000 | 5,481 | 519 |
| v0.2.9 | candidate | 15 | 6,000 | 6,000 | 6,000 | 0 |

The separate candidate preflight completed 1,200 offered and useful calls across three cells with zero errors and three passing contracts. Preflight, controls and the 40 expiry-seed calls per cell are excluded from the matrix totals.

All 60 matrix cells appear below. Each entry is useful/errors. Each entry has 400 offered and completed calls.

| Release | Pair | Baseline c1 | Baseline c8 | Baseline c32 | Candidate c1 | Candidate c8 | Candidate c32 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| v0.2.8 | 1 | 400/0 | 380/20 | 317/83 | 400/0 | 400/0 | 400/0 |
| v0.2.8 | 2 | 400/0 | 378/22 | 314/86 | 400/0 | 400/0 | 400/0 |
| v0.2.8 | 3 | 400/0 | 381/19 | 317/83 | 400/0 | 400/0 | 400/0 |
| v0.2.8 | 4 | 400/0 | 376/24 | 318/82 | 400/0 | 400/0 | 400/0 |
| v0.2.8 | 5 | 400/0 | 378/22 | 318/82 | 400/0 | 400/0 | 400/0 |
| v0.2.9 | 1 | 400/0 | 381/19 | 320/80 | 400/0 | 400/0 | 400/0 |
| v0.2.9 | 2 | 400/0 | 379/21 | 317/83 | 400/0 | 400/0 | 400/0 |
| v0.2.9 | 3 | 400/0 | 381/19 | 315/85 | 400/0 | 400/0 | 400/0 |
| v0.2.9 | 4 | 400/0 | 377/23 | 317/83 | 400/0 | 400/0 | 400/0 |
| v0.2.9 | 5 | 400/0 | 378/22 | 316/84 | 400/0 | 400/0 | 400/0 |

Baseline errors total 107 at c8 and 416 at c32 for v0.2.8, and 104 at c8 and 415 at c32 for v0.2.9. Both baselines have zero c1 errors. All 30 candidate cells pass the retained count and origin contracts. Each candidate cell has exactly 300 timed origin requests, no extra requests and no authority violations. Each baseline cell lacks as many expected origin requests as it has failed tool replies.

## Comparative quality and latency

Both comparison runners exited 1. Each retained summary has `status="failed"` and 10 invalid baseline batches. The c8 and c32 quality gates fail in both comparisons. Service04's `MATRICES_COMPLETE` state records completion of execution, candidate, integrity and cleanup gates. It does not change either failed benchmark result.

At c1, both arms pass quality. Neither comparison meets the declared improvement criteria. The candidate has mixed pair signs, with lower pair p50 in one of five v0.2.8 pairs and two of five v0.2.9 pairs.

| Healthy c1 comparison | Baseline pooled useful p50 ms | Candidate pooled useful p50 ms |
| --- | ---: | ---: |
| v0.2.8 | 7.416286 | 7.421273 |
| v0.2.9 | 7.435563 | 7.407129 |

Each pooled c1 population has 2,000 useful calls per arm. The frozen criteria require zero errors, gains in all five pairs, at least 5% pooled p50 improvement, a median paired gain larger than its range, and the declared stratum, throughput, resource and tail guards. No concurrency qualifies. At c8 and c32, success-only latency compares different useful populations and excludes failed replies. Those conditional percentiles cannot support a speedup claim.

## Measured binary and source identity

The candidate is a composite based on `8e0a53dec0157940c7139aeea4dd280410534a0d`, followed by the `prior13`, `runtime`, `harness` and `umask-replay` layers. Its CLI version remains `reify 0.2.9`. The base commit alone does not identify the measured candidate.

| Identity | Binary SHA256 | Source tree SHA256 |
| --- | --- | --- |
| v0.2.8 baseline | `cd33a179da2aef057be95de600b82bafffbec82a31630eda5b4a66d763dd1368` | `4ce6e1b709502d0bf85e19a6e277babab3815aa765147b561a5972d3a57fd3d0` |
| v0.2.9 baseline | `256d37eee29bff32533b5c77fb8a5b372a7f3799fa23c556c768334004d526b2` | `4db55d354e19de92e44253082c05bb337c09f6d1cf9c5f4bd9d93745ab04f65b` |
| Composite candidate | `b2f447c43a7d70901a0a4f953a6de90788ecbdc82f35b3a7f998f3883cb90591` | `bf54046d5884854d358a17eb817ef82f69a42e4373ca6ec27a2eb5fa1f2e06ed` |

| Candidate artifact | SHA256 |
| --- | --- |
| Complete source archive | `0e9f2e63756e34207b3ff8f45bec26427300b84674ea9e7e99301117dc6a3300` |
| Source sidecar | `4769958cfc1ecd46f776df0d3b13952884363062a9498ead1b2e40fcad9df1c9` |
| Build receipt | `df51bdbf3f3307b0921505ce186516e7680d9e9926db7c9be562b18c14b3309a` |
| Immutable snapshot | `b50031c6adbc1f5cabe276a28453e1ecb348f0978fdc3bbb604fb61d0892fae3` |

The saved-data audit verifies all 421 candidate source files and 515 archive entries, including modes, and links each binary through its source, build receipt, hashed Cargo log and immutable snapshot. All 36 static input hashes match the grant and frozen manifest. Both matrix metadata files and all three final integrity receipts bind the measured identities.

The retained build uses locked offline dependencies, two jobs and the production release profile with optimization level 3, fat LTO, one codegen unit, panic abort and stripping. The Cargo artifact record has `profile.opt_level="3"`, `profile.test=false` and `fresh=false`. This closeout reads those receipts without running Cargo or the binary.

The integrated replay correction sets `umask=0o022` only on the two `git apply` child calls. Its contract reconstructs a two-layer source under parent umask `0077`, verifies that the parent umask remains `0077`, and preserves drift rejection. It changes source verification reproducibility. It adds no runtime speed evidence and does not alter the frozen archives or historical receipts.

## Resource observations

These are observed minimum and maximum values across 15 cells per row. CPU denominators count useful calls, so baseline failures affect the denominator. The ranges describe the retained runs without establishing a resource improvement.

| Comparison | Arm | Gateway CPU ms/useful range | Client CPU ms/useful range | Origin CPU ms/useful range |
| --- | --- | ---: | ---: | ---: |
| v0.2.8 | baseline | 0.550000 to 0.694006 | 1.400000 to 1.829653 | 0.283912 to 0.345912 |
| v0.2.8 | candidate | 0.500000 to 0.675000 | 1.400000 to 1.625000 | 0.275000 to 0.350000 |
| v0.2.9 | baseline | 0.525000 to 0.725552 | 1.425000 to 1.766562 | 0.281250 to 0.341207 |
| v0.2.9 | candidate | 0.550000 to 0.675000 | 1.400000 to 1.625000 | 0.300000 to 0.350000 |

| Comparison | Arm | Gateway sampled peak RSS bytes range | Client sampled peak RSS bytes range | Origin sampled peak RSS bytes range |
| --- | --- | ---: | ---: | ---: |
| v0.2.8 | baseline | 23,285,760 to 33,124,352 | 36,904,960 to 48,803,840 | 33,292,288 to 35,201,024 |
| v0.2.8 | candidate | 23,486,464 to 32,653,312 | 41,811,968 to 48,218,112 | 33,579,008 to 34,971,648 |
| v0.2.9 | baseline | 24,322,048 to 34,344,960 | 37,036,032 to 50,372,608 | 33,775,616 to 35,172,352 |
| v0.2.9 | candidate | 23,990,272 to 32,235,520 | 42,774,528 to 49,881,088 | 33,632,256 to 34,967,552 |

RSS samples occur approximately every 50 ms and may miss peaks. CPU uses 10 ms ticks. The host has unrelated workloads and no exclusive reservation. The audit recomputes the gateway, client and origin CPU deltas and sampled peaks from retained `resource_samples`. It adds no direct queue-wait attribution or profiler evidence.

## Retained cleanup evidence

All 21 sessions, including preflight, retain 16 useful control checks, 16 first-use entries and six expected authentication or policy refusals each. These untimed expected refusals are separate from matrix errors. Each session records `cleanup_ok=true`, removal of its synthetic token file, no gateway descendants after discovery, and two final owned process cleanup records with `alive=false` and `process_group_alive=false`.

The acquire, held and release receipts bind service PID 1052252, lock inode 351 and the same grant hash. Release records `state="RELEASED"` and `input_integrity=true`. The post-release probe binds the release receipt hash and records `free=true` with exit 0. The final result binds the probe hash. The release's earlier result hash is reproducible after removing the three later `post_release_probe_*` fields with the service's exact JSON serialization.

All four post-start profile inventories, including the exit inventory, match the before inventory. Six historical Reify profile directories were already missing before Service04 and remain missing. The retained inventory records no new difference for Service04. It does not explain the earlier disappearance. Cleanup and reservation findings describe execution-time receipts. This closeout performs no fresh live process, profile or lock inspection.

## Evidence and limits

The [complete saved-data audit](/home/qvost/.t3/worktrees/reify/codex-reify-prior-audit-20261211/plans/035-prior-matrix-closeout.md), [machine-readable evidence](/home/qvost/.t3/worktrees/reify/codex-reify-prior-audit-20261211/plans/035-prior-matrix-evidence.json) and [stdlib audit script](/home/qvost/.t3/worktrees/reify/codex-reify-prior-audit-20261211/plans/035-prior-matrix-audit.py) retain the detailed checks and raw receipt paths in the read-only audit worktree. These local links require the retained worktrees. The evidence JSON SHA256 is `9d2ed7a944f5978bac777ad101c42cf2b3be266a338098ad36aff48150b3d09d`. A saved-data recheck during integration reproduced that JSON byte for byte.

| Retained receipt | SHA256 |
| --- | --- |
| [Service04 result](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/measurement-service-04-result.json) | `1cca01beda5fbd5984b54f11dec278a09205a68b72e63292c8c4ab1f907b3653` |
| [v0.2.8 comparison summary](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/release-v028-measure-04/summary.json) | `e9e5eb7c16e21a41fea4e60fbaf9faef8bcd75858d2ec07a689e894c6e3e57e6` |
| [v0.2.9 comparison summary](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/release-v029-measure-04/summary.json) | `f9aa1d54cdd4cd115cc309523478cb720bb147cec1d5887e205b57b32d324632` |
| [Frozen inputs](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/measurement-service-04-frozen-inputs.json) | `e7c44f6f4f2eaebed5655abb650a3df11e4701ec495c4458bac4c685b9fb385e` |
| [Resource release](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/measurement-service-04-resource-release.json) | `facded05d31440ea613189f63945e2777132ba28a3cd30e9954c5010d96f3530` |
| [Post-release probe](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/measurement-service-04-post-release-probe.json) | `81138a1f3bde7932e187d1e6be2362cdd08f900239ffe32b61882b9b859873bc` |
| [Exit profile inventory](/home/qvost/.t3/worktrees/reify/perf-zero-error-evidence-20261210/private/production-speed-20261210/temp-profiles-at-exit-service-04.json) | `18572e8c81d25a6eab730a949cc0cc3db65c7a23b0993231bea1214d17b6cadc` |

The independent audit checks all 24,000 matrix request records, 1,200 preflight records, 60 service cell records, 60 completion receipts and 120 WAL entries. Useful counts rely on retained useful flags and result digests. Successful timed reply bodies were not retained, so their complete content oracle cannot be independently replayed. Failed reply bodies remain available and their timeout text was checked. Intermediate patch checkpoints were not reconstructed by this saved-data audit.

This synthetic closed-loop workload does not establish a sustainable independent arrival rate or a production traffic distribution. Service04 explicitly did not authorize arrival diagnostics, so the earlier preparation text's arrival protocol produced no results in this run. The results do not isolate which integrated change caused candidate completion. Independent-arrival acceptance and the separate released-regression work's API large-SSE attribution remain open. That work's finite-cohort samples were not re-audited here.
