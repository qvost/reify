# Measured runtime optimization

December 11, 2026. Authorized by the request to measure the current build, implement a supported optimization, and verify complete calls. The user said to do it. Changes remain uncommitted.

## Intended result

Find the largest measured cost in the current mounted API and document workload with admission telemetry enabled. Optimize a demonstrated cost while preserving complete useful output, tenant isolation, cache semantics, response limits, retries, admission rates, and deadlines.

The proposed performance claim is that the selected change reduces complete useful-call cost on this fixed synthetic workload. A measured difference must exceed paired variation. The report will withhold a speed claim if the experiment does not support it.

## Measurement contract

Use the existing deterministic eight-stratum workload and full-content oracle in `scripts/benchmark-production-mixed.py`. Retain its weights, payloads, origin delay, two tenants, explicit cache controls, request deadlines, and concurrency levels of 1, 8, and 32. Admission and dispatch histograms are scraped outside timed batches. An independent local OTLP sink accepts exports. Both arms enable the same telemetry.

Freeze current source and candidate source with file inventories and SHA-256 hashes. Record the actual Cargo artifact, compiler, commands, production release profile, runner, browser, complete replies, origin ledger, resource samples, and cleanup. Build with the declared production release profile, locked offline dependencies, and two build jobs. Cargo work uses the shared nonblocking lock. Builds and measurements do not overlap.

First run an unreported diagnostic batch. Attribute admission wait, transport through headers, origin service, response completion, gateway CPU, and client CPU before selecting a change. A fixture defect must be corrected identically for both arms and recorded before freezing the scoring protocol.

Run at least five alternating pairs. Report useful completions, errors and refusals, complete-call latency, actual batch throughput, CPU per useful call, and sampled RSS. Retain each stratum and all failed runs. Do not call closed-loop throughput sustainable capacity. Production traffic weights and production speed remain unverified.

## Work responsibilities

The coordinator owns source freezes, Cargo builds, the measurement runner, runtime changes, and the final report. Reviews, if delegated, are read-only. Existing unrelated changes and historical artifacts remain intact. No development preview or long-running service is needed. Benchmark child processes use the existing bounded process ownership and cleanup contract.

## Acceptance

The chosen change must have a source explanation tied to measurements, pass focused correctness checks, and preserve every useful-output and origin-work contract. Repeat the same representative workload after implementation. Keep an improvement only when its supported benefit and correctness justify it. Record any rejected experiment and its limitations rather than hiding it.

Raw evidence will live in `target/reify-evidence/measured-runtime-20261211/`. A final report will link source identities, commands, diagnosis, paired results, focused checks, and cleanup.

## Measured decision

The diagnostic completed 1,200 useful calls per origin configuration, zero errors, with exactly 300 timed admissions and dispatches per batch. At concurrency 32, 435.04 of 439.62 summed RPC seconds were admission wait. Rates and budgets stay intact. The original fixture's separate header/body writes added delayed-ACK stalls. Enabling TCP_NODELAY at the fixture removes that artifact symmetrically, outside Reify.

A separate 10,000-call cached document CPU profile used the same source, production optimization, retained symbols, and a sampled profiler. All calls passed the full document oracle. Sanitization was the largest individual CPU function at 12.17% of samples, 18.07% inclusive. Markdown escaping accounted for 6.87% directly. These diagnostic timings are excluded from scoring.

The candidate removes per-line temporary sanitizer strings and returns borrowed Markdown words when no escaping is required. It preserves filtering, forged-notice quoting, Markdown output and bounds. No new cache is introduced. Additional scoring uses 2,000 cached large-document complete calls per arm and pair, five alternating pairs, both JSON and SSE. Retain exact output validation, admission-free HIT checks, CPU and RSS. This supplemental scenario isolates an existing stratum without changing the frozen mixed weights. Require all five CPU reductions, a median reduction of at least 5% exceeding its paired range, and no material complete-call or mixed-workload regression.

## Guard investigation

The first scored comparison completed all 32,000 useful calls with no errors and unchanged input hashes. Cached CPU and complete-call medians improved in every pair. CPU met the declared threshold. Mixed throughput, CPU, RSS and tail guards passed. The original mixed aggregate nevertheless flagged two pooled concurrency-one stratum medians. API paired median differences were below 0.31 ms, while one document pair differed by 30.79 ms. The original signals remain intact.

Before accepting the optimization, run a separate bounded control for those two strata. Use the same frozen binaries, fixtures, enabled telemetry and unchanged admission policies. Five alternating pairs each make 200 complete calls per arm at 12 calls per second and concurrency one, equally distributed across the two strata and two tenants. Require every output, MISS status, exact origin targets and admission/dispatch counts. Preserve paired medians and original mixed scores. Reject a pooled stratum median increase above both 10% and 1 ms. Check p95 above both 15% and 1 ms. The control isolates execution cost below the origin rate limit and does not establish capacity or replace the original workload.

## Completed result

The paced control completed 2,000 useful calls with no errors. Neither flagged path reproduced a material median or p95 regression. Admission wait was negligible. Original mixed scores and guard signals remain intact. Retain the optimization for its scoped benefit. Median cached-document gateway CPU fell 17.4%, from 0.345 to 0.285 ms per useful call. Pooled complete-call p50 fell 12.0%, from 0.625 to 0.550 ms. CPU and run medians improved in all five pairs. Mixed useful throughput stayed near 26 to 27 calls per second with the same admission limits. No mixed or production-wide speedup is claimed.

All required workspace gates passed, with 1,319 tests passed, 34 ignored, Clippy warnings denied and formatting checked. Runner, distribution, evaluator, panic-guard and exact sanitizer checks passed. Runtime cleanup found no retained task processes or fixture tokens. The Git index is unchanged and work remains uncommitted.

The [measurement report](../measured-runtime-2026-12-11.md) records every pair, the original guard failures, the paced investigation, commands, source identities, verification and limitations. See its [final verification receipt](../evidence/measured-runtime-2026-12-11/final-verification.json).
