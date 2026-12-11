# Mixed API and document benchmark

This fixture compares whole released CLI builds: v0.2.8 against v0.2.9. It does not isolate the cache changes because both releases already include earlier cache and projection work. Cache attribution remains in the separate cache experiment. No production traffic distribution or deployment telemetry was supplied, so results describe this synthetic loopback fixture only.

## Measured result

The full frozen execution completed. The quality gate failed, and no concurrency met the declared improvement criteria. All 30 batches ran, with 12,000 offered and completed calls, 10,946 useful replies, 1,054 tool errors and zero unexpected authentication refusals. The measure command returned exit 1 after preserving every cell. The per-cell failures are part of the result.

All concurrency 1 calls passed the useful/count contracts. Its small p50 difference is inconsistent across the five pairs. Every concurrency 8 and 32 batch failed the zero-error and exact origin-count requirements. Neither release supports an improvement claim for this mixture.

Each row pools five actual 400-call batches. Latency percentiles use only useful replies and are conditional on success wherever errors occur. Failures change the mixture of successful replies. The rates describe completed useful work under this closed-loop fixture, with the failed attempts retained in the denominator's elapsed time.

| Concurrency | Release | Attempted/completed | Useful | Tool errors | Useful replies/s | Useful p50 ms | Useful p95 ms | Useful p99 ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | v0.2.8 | 2,000 | 2,000 | 0 | 26.683 | 6.475 | 99.985 | 137.957 |
| 1 | v0.2.9 | 2,000 | 2,000 | 0 | 26.682 | 6.517 | 99.885 | 137.445 |
| 8 | v0.2.8 | 2,000 | 1,890 | 110 | 27.847 | 52.075 | 299.581 | 1758.560 |
| 8 | v0.2.9 | 2,000 | 1,891 | 109 | 27.803 | 46.959 | 299.076 | 1999.205 |
| 32 | v0.2.8 | 2,000 | 1,585 | 415 | 30.226 | 59.560 | 1305.072 | 2497.721 |
| 32 | v0.2.9 | 2,000 | 1,580 | 420 | 30.181 | 71.647 | 1206.267 | 2415.784 |

The paired p50 deltas below are baseline minus candidate in milliseconds. Positive values favor the candidate. They are conditional on useful success at concurrency 8 and 32. They must not override failed output contracts.

| Concurrency | Pair 1 | Pair 2 | Pair 3 | Pair 4 | Pair 5 | Median delta ms | Delta range ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | -0.237 | +0.149 | -0.134 | +0.080 | -0.169 | -0.134 | 0.387 |
| 8 | +4.727 | +0.512 | +14.968 | -1.114 | -0.323 | +0.512 | 16.082 |
| 32 | -2.664 | -2.461 | -17.738 | -2.594 | -1.066 | -2.594 | 16.672 |

## Diagnosis and recommended fixes

All 1,054 failed measured replies were HTTP 200 tool errors containing `Upstream operation timed out; check the service and retry.` Failed-request medians were about 2.976 to 2.994 seconds per failing batch. Their origin work was absent. The origin ledger equals the complete multiset of useful non-HIT calls, including query keys and multiplicities. No unexpected origin paths, extra keys or duplicate dispatches were observed. Schema, complete content, projection, provenance, body hashes and cache checks passed for the useful replies.

The timed origin ledgers contain 7,946 requests, including 1,058 complete conditional 304 responses. The fresh HIT strata supplied 3,000 useful replies without origin work. Expired representations retained a separate count of conditional work even when the response cache header reported HIT.

Released code creates a proxy and resilience state for each tenant. The resilience state keys admission by origin, uses a maximum rate of 10 requests/s and burst 10, and bounds admission waiting to 3 seconds. The public error mapper turns an admission deadline into a generic upstream timeout. The code, approximately 3-second failures, absent origin requests and low process CPU strongly support admission as the limiter. Direct queue occupancy and wait duration were not instrumented, so this is supported attribution rather than a measured queue trace. Relevant source is [proxy creation](../../crates/reify-server/src/proxy.rs#L474), [origin admission](../../crates/reify-server/src/resilience.rs#L20) and [public error mapping](../../crates/reify-server/src/handler.rs#L1059).

Recommended follow-up work is to expose a distinct admission-deadline error and bounded metrics for queue wait, depth and rejection reason, then make per-origin admission policy explicit and configurable for the deployment. Preserve bounded waiters and upstream protection. Verify fairness with those metrics before choosing a scheduling change. Do not raise the fixture deadline, remove tenants or strata, or count tool errors as useful replies to obtain a passing result. After the product decision, rerun this exact matrix and add production weighting and canary telemetry before making a broader claim. No Rust changes were made in this lane.

## Resource observations

CPU values are medians of the five per-batch milliseconds of CPU per useful reply. RSS values are the largest observed sample across the five batches. Gateway, load client and fixture origin are separate processes.

| Concurrency | Release | Gateway CPU ms/useful | Client CPU ms/useful | Origin CPU ms/useful | Gateway peak MiB | Client peak MiB | Origin peak MiB |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | v0.2.8 | 0.425 | 0.600 | 0.250 | 22.82 | 43.17 | 32.78 |
| 1 | v0.2.9 | 0.400 | 0.575 | 0.250 | 23.63 | 43.05 | 32.82 |
| 8 | v0.2.8 | 0.472 | 0.607 | 0.264 | 26.45 | 43.17 | 33.09 |
| 8 | v0.2.9 | 0.452 | 0.635 | 0.266 | 26.92 | 43.17 | 33.05 |
| 32 | v0.2.8 | 0.472 | 0.692 | 0.221 | 29.88 | 43.42 | 33.55 |
| 32 | v0.2.9 | 0.506 | 0.726 | 0.285 | 31.10 | 43.67 | 33.41 |

Host load average observations ranged from 0.03 to 0.87 around the timed batches. Safe host process censuses were captured outside timing. Unrelated Grist/uncede and desktop processes remained untouched. The separate unscored candidate diagnosis records thread waits and resource samples. It does not provide a CPU profile or direct queue instrumentation. Linux CPU counters have 10 ms tick quantization and RSS is sampled every 50 ms, so small resource differences and short peaks remain uncertain.

## Execution and retained failures

Both release builds returned Cargo exit 0 from the requested commits. Each source archive, extracted tree, lockfile, toolchain and exact Cargo manifest/source artifact was bound to its read-only CLI snapshot. Baseline binary SHA-256 is `cd33a179da2aef057be95de600b82bafffbec82a31630eda5b4a66d763dd1368`. Candidate binary SHA-256 is `256d37eee29bff32533b5c77fb8a5b372a7f3799fa23c556c768334004d526b2`.

- The pre-Cargo build attempt in `private/production-20261209-attempt-01` failed because the host has system Rust tools without `rustup`. Recovery used the system executables and a new attempt directory.
- Acceptance 01 observed a zero-RSS Chrome descendant immediately after discovery. Acceptance 02 retained state Z observations and verified its disappearance within about 0.4 seconds under a fixed 5-second cleanup bound.
- Acceptance 02 then exposed the draft's API/document `large-nostore` lookup-key collision. Namespaced mount keys fixed that fixture error. The dedicated focused contract preserves the distinction.
- Acceptance 03 reached the real 400-call baseline mixture and failed on 19 tool errors. Subsequent collection retained failed batches while continuing the schedule, with final nonzero exit and the original strict gate.
- Acceptance 04 ran 400 calls on each release. Baseline had 383 useful replies and 17 errors; candidate had 380 and 20. Separate diagnosis 02 had 380 useful replies and 20 errors. These unscored batches were excluded from the five measured pairs. Earlier diagnosis 01 is also preserved.

Eight focused Python contracts passed. A saved-data audit passed 1,288 accounting, coverage, provenance/integrity and cleanup checks. This validates the retained failure result; it does not turn the quality gate into a pass. All 17 sessions are stopped, their listeners are closed and synthetic credential files were removed. The six pre-existing browser profile directories remain unchanged, with no new directories left. The resource keeper exited 0 and a nonblocking flock probe confirmed release. No runtime work ran after release.

Evidence root is `/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02`. [Raw aggregate](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/measure-01/aggregate.json), [raw summary and failed cells](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/measure-01/summary.json), [six-cell CSV](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/mixed-summary.csv), [all per-stratum useful counts and conditional quantiles](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/mixed-strata.csv), [paired p50 CSV](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/paired-p50.csv), [saved-data audit](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/measurement-audit.json), [final source/tool/browser/binary integrity](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/measure-01/integrity-final.json), [cleanup receipt](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/cleanup-final.json) and [resource release receipt](/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02/resource-release.json) retain the results and limits. Build JSONL, stderr, source archives, read-only binaries, receipts, every runner revision and numeric phase exits remain under that evidence root.

## Frozen workload

Each timed batch contains 400 real calls through an independently running Reify gateway, with an independent local upstream. The request order uses seed `290829` and is shuffled per pair and concurrency. The batch contains these exact counts:

| Workload stratum | Weight | Calls per batch | Transport and checks |
| --- | ---: | ---: | --- |
| Small API, fresh MISS | 15% | 60 | JSON, unique query keys, complete 4-record schema |
| Large API, no-store | 10% | 40 | SSE, complete 48-record schema |
| Large API, projected no-store | 15% | 60 | JSON, complete structured schema and exact projected content |
| Small API, warm HIT | 15% | 60 | SSE, warmed before timing |
| Expired API representation | 10% | 40 | JSON, 40 unique query keys seeded at `max-age=0` before timing; each timed call requires a conditional 304 refresh |
| Small document, no-store | 15% | 60 | JSON, all 8 paragraphs |
| Large document, no-store | 10% | 40 | SSE, all 160 paragraphs |
| Large document, warm HIT | 10% | 40 | JSON, warmed before timing |

The fixed weights are test assumptions, not estimates of user behavior. The runner also exercises tenant `a` and `b` equally and checks that missing credentials and a mismatched tenant selector are refused. Those refusal controls do not count as useful throughput.

Each arm uses a fresh gateway and profile/cache directory. It performs gateway startup, OpenAPI/document discovery, mounted tool listing and first calls outside timing. It then warms the two HIT strata and seeds 40 distinct expired representations per batch before starting timed mounted calls. The expired 304 responses set `max-age=60`, but each key is called only once in its timed batch, so all 40 calls still perform conditional refreshes. Header cache-status spellings remain visible separately from the exact conditional origin ledger. API discovery uses a local browser outside timing; timed calls do not launch or use a browser. Both CLI paths are explicit immutable binary snapshots.

## Aggregates and decision rule

The primary mixed-load throughput is `useful successful completions / elapsed wall seconds` from each actual 400-call weighted mixed batch. Report offered, completed, useful, error and refusal counts and rates separately. This is a bounded closed-loop observation at client concurrency 1, 8 or 32. It is not a capacity or sustainable arrival-rate result. The runner does not run an arrival-rate test.

For descriptive comparison only, the weighted stratum median latency is:

```text
sum(weight_i / 100 * median(successful request latency in stratum_i))
```

This calculation is not measured mixed-load latency or throughput. The report must use request-level latency samples from the actual mixed batches for mixed p50/p95/p99 and throughput. Never average percentile values or percentage speedups. Pool raw samples only within the same arm, concurrency and named workload; retain pair identifiers. Withhold p95 below 200 observations and p99 below 1,000, and disclose that pooled requests share host and process state.

Percentiles are conditional on useful success whenever any calls fail. Always show attempted/useful counts beside them. Tail minima count useful observations. Before failures, a 15% stratum has 300 pooled observations and a 10% stratum has 200 per arm/concurrency. Failures reduce those counts.

Percentiles sort successful request latencies and use index `floor((n - 1) * p + 0.5)`, clamped to `n - 1`. This keeps the calculation deterministic for the saved raw samples.

Run five alternating baseline/candidate pairs at each concurrency. A scoped improvement claim requires all of the following at the same concurrency:

- zero useful-output, schema, provenance, count, refusal or cleanup failures on both arms;
- candidate mixed-batch p50 is lower in all five paired comparisons, with at least 5% gain from the ratio of pooled arm medians, and the median paired latency gain exceeds the observed paired-delta range;
- no per-stratum pooled median regression exceeds both 10% and 1 ms;
- closed-loop useful throughput does not regress by more than 5%;
- gateway and load-client CPU per useful request do not increase by more than 15%;
- gateway observed peak RSS does not increase by more than both 15% and 16 MiB.

Otherwise report the result as no improvement or inconclusive. Host load, unrelated process CPU, measurement variation, resource sample limits, offered/completed rates and all failures remain visible. A production-wide claim requires later anonymized workload weighting and a canary with deployment telemetry.

## Commands and evidence

Use offline, locked existing dependencies and `CARGO_BUILD_JOBS=2`. Acquire `/tmp/reify-goal-cargo.lock` only after both earlier phases explicitly release it. Build each release once, using the v0.2.8 release commit and v0.2.9 source commit. Preserve source snapshots, compiler/toolchain output, build logs, immutable binary copies and SHA-256 receipts. Do not delete shared targets or reuse a binary without matching its source/build receipt. The lane uses one owned Cargo target shared between its two source snapshots. This additional target is needed because the product root and other lanes' artifacts are read-only. Existing registry/toolchain caches are used offline, and the CLI binary used for a run is always the read-only evidence copy.

After acquiring the slot, set these paths and archive the exact source commits:

```sh
EVIDENCE=/home/qvost/.t3/worktrees/reify/perf-mixed-api-document-suite/private/production-20261209-attempt-02
TARGET="$EVIDENCE/cargo-target"
mkdir -p "$EVIDENCE/source-v0.2.8" "$EVIDENCE/source-v0.2.9" "$EVIDENCE/bin"
git archive f7ac1a937d6958190a4843a7caa7186caf0ba95f >"$EVIDENCE/source-v0.2.8.tar"
tar -xf "$EVIDENCE/source-v0.2.8.tar" -C "$EVIDENCE/source-v0.2.8"
git archive 8e0a53dec0157940c7139aeea4dd280410534a0d >"$EVIDENCE/source-v0.2.9.tar"
tar -xf "$EVIDENCE/source-v0.2.9.tar" -C "$EVIDENCE/source-v0.2.9"
```

Build and snapshot each arm once, in order, after both prior status files say `RELEASED` and the flock is held. The executed build driver is retained at `private/production-20261209-attempt-02/build-releases.py`. It invokes these commands with a single private target, captures raw Cargo JSON and numeric exits, and writes the required build evidence before sealing. The `seal` command rejects a receipt without that evidence:

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$TARGET" cargo build --manifest-path "$EVIDENCE/source-v0.2.8/Cargo.toml" --package reify-cli --bin reify --release --locked --offline --message-format=json-render-diagnostics >"$EVIDENCE/build-v0.2.8.jsonl" 2>"$EVIDENCE/build-v0.2.8.stderr.log"
cp "$TARGET/release/reify" "$EVIDENCE/bin/reify-v0.2.8"
chmod 0555 "$EVIDENCE/bin/reify-v0.2.8"
python3 scripts/benchmark-production-mixed.py seal --binary "$EVIDENCE/bin/reify-v0.2.8" --source "$EVIDENCE/source-v0.2.8" --source-commit f7ac1a937d6958190a4843a7caa7186caf0ba95f --build-command "CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=$TARGET cargo build --manifest-path $EVIDENCE/source-v0.2.8/Cargo.toml --package reify-cli --bin reify --release --locked --offline --message-format=json-render-diagnostics" --build-evidence "$EVIDENCE/build-v0.2.8-evidence.json" --output "$EVIDENCE/reify-v0.2.8-receipt.json"

CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$TARGET" cargo build --manifest-path "$EVIDENCE/source-v0.2.9/Cargo.toml" --package reify-cli --bin reify --release --locked --offline --message-format=json-render-diagnostics >"$EVIDENCE/build-v0.2.9.jsonl" 2>"$EVIDENCE/build-v0.2.9.stderr.log"
cp "$TARGET/release/reify" "$EVIDENCE/bin/reify-v0.2.9"
chmod 0555 "$EVIDENCE/bin/reify-v0.2.9"
python3 scripts/benchmark-production-mixed.py seal --binary "$EVIDENCE/bin/reify-v0.2.9" --source "$EVIDENCE/source-v0.2.9" --source-commit 8e0a53dec0157940c7139aeea4dd280410534a0d --build-command "CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=$TARGET cargo build --manifest-path $EVIDENCE/source-v0.2.9/Cargo.toml --package reify-cli --bin reify --release --locked --offline --message-format=json-render-diagnostics" --build-evidence "$EVIDENCE/build-v0.2.9-evidence.json" --output "$EVIDENCE/reify-v0.2.9-receipt.json"
```

Run the focused contract checks only after the slot is granted:

```sh
python3 scripts/test-benchmark-production-mixed.py
```

After both binaries exist, the runner command is:

```sh
python3 scripts/benchmark-production-mixed.py acceptance \
  --baseline /absolute/path/to/reify-v0.2.8 \
  --candidate /absolute/path/to/reify-v0.2.9 \
  --baseline-receipt /absolute/path/to/reify-v0.2.8-receipt.json \
  --candidate-receipt /absolute/path/to/reify-v0.2.9-receipt.json \
  --chromium /absolute/path/to/chromium \
  --output /absolute/path/to/evidence/acceptance

python3 scripts/benchmark-production-mixed.py diagnosis \
  --baseline /absolute/path/to/reify-v0.2.8 \
  --candidate /absolute/path/to/reify-v0.2.9 \
  --baseline-receipt /absolute/path/to/reify-v0.2.8-receipt.json \
  --candidate-receipt /absolute/path/to/reify-v0.2.9-receipt.json \
  --chromium /absolute/path/to/chromium \
  --output /absolute/path/to/evidence/diagnosis

python3 scripts/benchmark-production-mixed.py measure \
  --baseline /absolute/path/to/reify-v0.2.8 \
  --candidate /absolute/path/to/reify-v0.2.9 \
  --baseline-receipt /absolute/path/to/reify-v0.2.8-receipt.json \
  --candidate-receipt /absolute/path/to/reify-v0.2.9-receipt.json \
  --chromium /absolute/path/to/chromium \
  --output /absolute/path/to/evidence/measure
```

The runner verifies the Git commit recorded in each source tar archive, exact extracted contents, lockfile and manifest hashes before and after Cargo. It requires the CLI Cargo JSON artifact to name the exact archived CLI manifest and source path, and binds its executable hash to the read-only binary copy. Each run recomputes an immutable snapshot checksum. Runner, browser, binaries, receipts, source snapshots, archives and build tool hashes are checked again after execution, including failures.

The runner records commands, binary and script hashes, environment, dataset/config, per-request samples, origin request ledgers, startup/discovery/first-use data, resource samples, process/load censuses and cleanup. It captures process `comm`, CPU counters and RSS without command-line arguments. CPU/RSS are kept separate for gateway, fixture and load client; periodic RSS samples can miss short peaks and Linux CPU counters are tick-quantized. Preserve every failed attempt and its metadata.

Before run acceptance, confirm that the selected v0.2.8 binary supports all frozen capabilities. Report an unsupported capability and its refusal/error explicitly; do not substitute a feature or silently remove its stratum. Results from these local calls cannot establish production traffic mix, sustainable capacity or a universal speedup.

Acceptance runs one real 400-call mixture at concurrency 8 on each arm. Diagnosis runs a separate candidate mixture with resource and thread-wait sampling. Both are excluded from the five scored pairs. The timed origin ledger must equal the complete expected multiset of paths and query keys, including multiplicity. Unexpected paths, extra query keys, duplicate work and missing calls fail acceptance.

A failed batch remains failed while collection proceeds through the scheduled cells. The final summary records every invalid batch and exits nonzero. Continuing collection does not admit a failed batch into a performance claim. Direct admission queue occupancy and wait duration are not instrumented. Admission attribution must be qualified as an inference from the released code, failure timing, origin ledger and process resources.
