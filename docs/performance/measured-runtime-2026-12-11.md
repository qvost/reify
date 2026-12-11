# Admission and document formatting measurements

December 11, 2026. This experiment compares the current instrumented Reify build with a small document-formatting optimization. The source includes the previously verified FIFO, UTF-8 and admission-observability changes. Both arms identify as Reify 0.2.9. Measurements used frozen source before the changes were committed.

The experiment follows [plan 042](plans/measured-runtime-2026-12-11.md). Five alternating pairs completed 32,000 useful calls with zero errors. Cached large-document calls used 17.4% less gateway CPU. Their pooled complete-call median fell 12.0%. These results apply to the measured synthetic workload. Mixed throughput remains constrained by admission policy.

## Supported bottleneck

The unchanged current build completed 1,200 useful diagnostic calls at concurrency 1, 8 and 32, with zero errors. Each 400-call batch produced exactly 300 admission and dispatch observations, matching its origin work. Cache hits produced no upstream work. Metrics were collected after untimed expiry preparation and outside the timed region.

| Concurrency | Sum of complete RPC latency, seconds | Admission wait, seconds | Dispatch through headers, seconds | Gateway CPU, seconds |
| --- | ---: | ---: | ---: | ---: |
| 1 | 14.503 | 12.153 | 1.655 | 0.180 |
| 8 | 115.372 | 111.284 | 2.073 | 0.440 |
| 32 | 439.617 | 435.039 | 2.069 | 0.420 |

At concurrency 32, admission wait accounts for 99.0% of summed RPC latency. Concurrent calls overlap, so summed stage times are not batch wall time. The gateway is waiting for its configured per-tenant origin admission tokens. Two tenants each have a maximum rate of 10 requests per second. With 300 origin exchanges per 400 useful calls, a batch needs approximately 15 seconds after accounting for available burst tokens and demand imbalance. The measured batches take about that long. Removing CPU work cannot double this throughput.

The maximum rate, burst, queue capacity, FIFO order, admission and request deadlines, adaptive overload behavior, circuit breaker, retries and mutation rules remain intact. No optimization changes those policies.

The first diagnostic used the original Python origin, which wrote HTTP headers and body separately without TCP_NODELAY. It showed roughly 40 ms body-delivery pauses beyond the configured 5 ms origin delay. The original evidence is retained. Enabling TCP_NODELAY at the fixture removes this source of delayed-ACK stalls for both arms. The repeat still shows admission as the main limiter. This fixture correction is not a Reify speedup. The origin ledger's completion timestamp precedes its writes and is not a wire-completion measurement.

See [diagnostic stage totals](evidence/measured-runtime-2026-12-11/diagnosis-stages.json), [original origin](evidence/measured-runtime-2026-12-11/diagnosis-original-origin/summary.json), and [corrected origin](evidence/measured-runtime-2026-12-11/diagnosis-nodelay-origin/summary.json).

## Optimization choice

A separate diagnostic profile ran 10,000 complete cached large-document calls. Every call passed the full-content oracle and reported HIT. The gateway used 3.46 CPU seconds. Sampling at 1,000 Hz recorded 3,492 samples. The diagnostic build retained symbols and otherwise used production release optimization. It is excluded from scored timing.

Text sanitization was the largest individual CPU function, at 12.17% of samples directly and 18.07% including callees. Markdown inline escaping accounted for 6.87% directly and 10.19% including callees. Markdown rendering as a whole accounted for 29.04%. The exact percentages are sampling estimates. Fat LTO inlines functions and merges some code. The custom symbolizer uses ELF segment virtual addresses when translating sampled program counters, because the default analyzer misattributed this executable's offset mappings.

The candidate builds sanitized lines directly in the final string, instead of allocating a temporary string for each line. It copies retained UTF-8 spans and applies the same control/bidi filtering and forged-notice quoting. Markdown escaping returns a borrowed string when the input contains none of the eight escapable characters. The escaped path and owned callers retain their previous output.

A differential check compared the old and new sanitizer for every valid Unicode scalar and 5,000 adversarial text compositions. All outputs matched. Focused tests additionally check forged notices formed after filtering, Unicode indentation, trailing newlines, every Markdown inline marker, links, hidden content and extraction bounds. No decoded-response cache or validator cache was added.

See the [profile samples and symbols](evidence/measured-runtime-2026-12-11/profile-cached/symbolized.json) and [exact sanitizer comparison](evidence/measured-runtime-2026-12-11/sanitizer-equivalence.txt).

## Frozen comparison

The host is an Arch Linux workstation with 16 logical CPUs and unrelated desktop processes. The load average before scoring was 0.64, 0.62 and 0.54. Both arms use Rust 1.99.1, the same dependency lock, two build jobs, and the production release profile. It specifies opt-level 3, fat LTO, one codegen unit, panic abort and stripping. Builds use locked offline dependencies and the shared Cargo lock. No builds overlap timing.

| Arm | Binary SHA-256 | Build evidence |
| --- | --- | --- |
| Current baseline | `e5f937b267e8c44071d8db2698678c4d6d25bf6a54450721fe9e462c908b996e` | [Receipt](evidence/measured-runtime-2026-12-11/baseline/build.json) |
| Formatting candidate | `cb181cfda786d9a1f2bea2df7b36a9f20854f736ea8821ceb87bab473710c7e4` | [Receipt](evidence/measured-runtime-2026-12-11/candidate/build.json) |

Each source snapshot inventories 305 files and binds every file to a hash. Production changes between snapshots are limited to the sanitizer and Markdown escaping. The candidate also includes the two new focused tests. Formatting those tests in the working checkout after the source freeze has no production-code effect. Before and after checks bind the source trees, binaries, runner, reused fixture and Chromium binary. Runner copies are retained with scored evidence.

The mixed workload preserves eight fixed weights, two authenticated tenants, complete API and document content, JSON and SSE, explicit HIT/MISS/no-store/revalidation cases, a 5 ms origin delay, concurrency 1/8/32, and 400 calls per cell. Five pairs alternate baseline then candidate and candidate then baseline. Each arm has 6,000 mixed calls.

A supplemental cached-document scenario uses an existing workload stratum, without changing the mixed weights. Each arm and pair completes 2,000 large-document calls, half JSON and half SSE, balanced across the two tenants. It validates every full reply, requires HIT, checks that the origin ledger is unchanged, and requires zero new admission or dispatch observations. Calls are sequential and use reused connections. Each arm has 10,000 supplemental calls.

The client reads and parses the complete HTTP body inside each RPC timer. Correctness validation runs after that timer. Batch wall time includes client validation. Gateway CPU comes from the gateway process, separately from the origin, load generator and independent OTLP collector process. CPU resolution is 10 ms and RSS is sampled every 50 ms. Each cached call has 0.005 ms CPU resolution when divided over 2,000 calls. Full replies, origin ledgers, resource samples and host censuses remain available.

The paired CPU criterion requires a reduction in all five pairs, a median reduction of at least 5%, and a median absolute reduction greater than the paired-delta range. Complete-call and mixed-workload regressions remain separate checks. Shared-host variance limits smaller claims. Closed-loop throughput does not establish sustainable offered-rate capacity. Production traffic weights, WAN performance and deployment performance remain unverified.

## Cached-document results

Each table row contains 2,000 complete useful calls per arm, half JSON and half SSE. Gateway CPU excludes the load generator and collector. The latency columns are each run's median, not averages of request percentiles.

| Pair | Baseline CPU, ms/call | Candidate CPU, ms/call | Baseline complete-call p50, ms | Candidate complete-call p50, ms |
| --- | ---: | ---: | ---: | ---: |
| 1 | 0.345 | 0.275 | 0.624 | 0.526 |
| 2 | 0.350 | 0.290 | 0.649 | 0.554 |
| 3 | 0.360 | 0.285 | 0.669 | 0.573 |
| 4 | 0.340 | 0.280 | 0.614 | 0.541 |
| 5 | 0.340 | 0.290 | 0.603 | 0.590 |

Median gateway CPU fell from 0.345 to 0.285 ms per useful call, a 17.4% reduction. Every paired reduction was positive. The median absolute reduction was 0.060 ms, above the 0.025 ms paired-delta range. This meets the declared CPU criterion.

Pooling the 10,000 raw samples per arm gives these complete-call percentiles. Pooled samples share process and host state and are not independent deployment observations.

| Complete calls | Baseline p50, ms | Candidate p50, ms | Baseline p95, ms | Candidate p95, ms | Baseline p99, ms | Candidate p99, ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| JSON and SSE | 0.625 | 0.550 | 0.885 | 0.801 | 1.029 | 0.917 |
| JSON | 0.613 | 0.538 | 0.873 | 0.785 | 1.011 | 0.896 |
| SSE | 0.636 | 0.560 | 0.897 | 0.822 | 1.035 | 0.937 |

The pooled p50 reduction is 12.0%. Complete-call medians fell in every pair. Their paired reductions range from 0.013 to 0.099 ms. The median reduction is 0.094 ms, above the 0.086 ms paired-delta range. The last pair shows that host variation is material at these durations.

Median client CPU changed from 1.010 to 1.035 ms per useful call, within the 15% guard. Maximum sampled gateway RSS was 37.2 MiB for baseline and 36.5 MiB for candidate. Neither the RSS guard nor complete-call median or tail guards triggered. Every cached call was HIT with unchanged origin ledger and zero new admissions or dispatches.

## Mixed-workload results

Each row pools 2,000 useful calls per arm. Both arms passed every output, origin-count and telemetry contract. There were no errors, refusals or unoffered calls. Throughput is useful completions divided by actual batch wall time, including client validation.

| Concurrency | Baseline useful calls/s | Candidate useful calls/s | Baseline pooled p50, ms | Candidate pooled p50, ms |
| --- | ---: | ---: | ---: | ---: |
| 1 | 26.716 | 26.707 | 6.776 | 6.744 |
| 8 | 26.007 | 26.003 | 116.944 | 116.038 |
| 32 | 26.789 | 26.790 | 1197.480 | 1198.178 |

No concurrency meets the original mixed-speed improvement criterion. Gateway and client CPU, RSS, pooled p95/p99 and useful-throughput guards pass at all three concurrency levels.

Two pooled stratum medians at concurrency 1 triggered the original regression guard. Small API misses changed from 57.162 to 79.368 ms, and large no-store SSE documents changed from 48.359 to 74.166 ms. These signals remain in the original aggregate. Across individual pairs, the API median differences were below 0.31 ms in magnitude. Document differences were below 2.01 ms except pair 3, which increased 30.79 ms. Complete 400-call RPC sums differed by at most 0.012 seconds in each pair. Admission waiting accounts for most of those sums.

A separate paced control investigated these two signals. It preserves the original run and all admission settings. Five alternating pairs each offer 200 calls per arm at 12 calls per second, balanced across the two tenants and the two flagged strata. All 2,000 calls passed complete output, MISS status, exact origin targets and admission/dispatch counts. Its purpose is to check the affected execution paths when token cycles do not dominate. It is not a revised score or a capacity measurement.

| Paced control | Baseline pooled p50, ms | Candidate pooled p50, ms | Baseline pooled p95, ms | Candidate pooled p95, ms |
| --- | ---: | ---: | ---: | ---: |
| Small API misses | 6.998 | 7.050 | 7.554 | 7.545 |
| Large no-store SSE documents | 7.640 | 7.601 | 8.266 | 8.150 |

Each stratum has 500 samples per arm. The API pooled median increased 0.052 ms. The document pooled median fell 0.038 ms. Neither median nor p95 guard triggered. Paired median differences had mixed signs. Admission wait totaled 0.00013 to 0.00024 seconds per 200-call batch, so token waiting no longer dominates. The control supports retaining the execution change and shows no material measured regression in these paths. It does not prove that arbitrary rate-limited traffic has identical latency distributions. P99 remains withheld for this smaller sample.

The optimization is retained for its demonstrated cached-document CPU and complete-call benefit. The original mixed-stratum guard signals remain explicit. No general mixed-workload speedup is claimed.

See the [paired analysis](evidence/measured-runtime-2026-12-11/result-analysis.json), [complete scored summary](evidence/measured-runtime-2026-12-11/measure-pairs-01/summary.json), [original aggregate and guard signals](evidence/measured-runtime-2026-12-11/measure-pairs-01/aggregate.json), and [input integrity check](evidence/measured-runtime-2026-12-11/measure-pairs-01/integrity-final.json).

See the separate [paced-control analysis](evidence/measured-runtime-2026-12-11/paced-analysis.json), [protocol](evidence/measured-runtime-2026-12-11/paced-control-01/protocol.json), and [control input integrity](evidence/measured-runtime-2026-12-11/paced-control-01/integrity-final.json).

## Reproduction

The build receipts retain the compiler, source hashes, build environment, full Cargo invocation and actual artifact. Use those receipts when reproducing the binary. The baseline is the source snapshot of the dirty current checkout, rather than the historical HEAD alone. The original measurement command was:

```sh
python3 -B scripts/benchmark-admission-current.py measure \
  --builds target/reify-evidence/measured-runtime-20261211 \
  --output target/reify-evidence/measured-runtime-20261211/measure-pairs-01 \
  --chromium /home/qvost/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome
```

Use a new output directory for a repeat. The runner refuses to overwrite evidence and verifies source, build and binary identity before measurement. It copies both runners into the result directory. The separate paced-control script and analysis scripts are retained beside the evidence. No build or other profiling workload overlapped either measured run.

## Correctness and cleanup

The full current workspace passed 1,319 tests, with zero failures and 34 ignored opt-in tests. Clippy passed for the workspace and all targets with warnings denied. Formatting and the final whitespace check passed. Gates used locked offline dependencies, the shared nonblocking Cargo lock, two build jobs and a task-owned target directory. Source fingerprints remained unchanged during each gate. The existing unrelated working changes were included in these workspace checks.

The two new runner contracts, 19 existing mixed-runner contracts, 29 distribution cases and 26 evaluator cases passed. The production panic guard verified all 11 libraries, rejecting 66 panic probes and accepting 11 controls. The exhaustive sanitizer comparison and the focused document tests passed. The ignored public-network and general browser suites were not run as part of workspace tests. The measured workload separately operated real loopback gateways and Chromium discovery.

Read-only measurement review findings were fixed before scoring. Fresh specification and standards reviews found no remaining blocking or actionable source findings. The paired CPU criterion and the later mixed guard investigation are recorded separately from those source reviews.

The runtime audit checked 23 session lifecycle receipts and 95 process identities across diagnostics, profiling, scoring and the paced control. No owned process remained. All five collector processes exited successfully and their PIDs were absent. All synthetic tenant fixture token files were removed. No preview server was started. Unrelated existing servers were preserved. Task-owned temporary Cargo caches were removed after checks; sealed binaries, raw complete replies and receipts remain under the evidence directory. The Git index is unchanged. Nothing was committed or pushed.

See the [final verification receipt](evidence/measured-runtime-2026-12-11/final-verification.json), [workspace tests](evidence/measured-runtime-2026-12-11/workspace-tests.json), [Clippy](evidence/measured-runtime-2026-12-11/workspace-clippy.json), [formatting](evidence/measured-runtime-2026-12-11/format.json), [runtime cleanup audit](evidence/measured-runtime-2026-12-11/runtime-cleanup-audit.json), and [review record](evidence/measured-runtime-2026-12-11/reviews.json).

## Published archive

The [evidence archive](evidence/README.md) contains compact receipts, all 34,000 scored and paced latency samples, and the original guard results. Local paths are normalized. Build products, complete reply bodies, process censuses and private working records remain local. The archive manifest binds each published view to its original receipt hash. Historical statements about an unchanged Git index describe measurement time. Publication was authorized on December 12, 2026.
