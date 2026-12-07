# Expired cache gate, December 7, 2026

Keep this candidate isolated. It reduced duplicate expired validations in the measured workload, but the no-store SSE control was slower in all five pairs. The small useful-completion gain does not justify integrating the additional gate and fallback logic with unresolved control and allocation costs.

The candidate passed 39 focused component and existing cache tests, followed by 24 complete MCP acceptance cases. All 120 measured process batches passed the frozen output, count, deadline and cleanup checks. Root rehashed 506 referenced measurement artifacts without a mismatch. No batch was repeated or excluded.

| Case | Callers | Wire | Baseline median, ms | Candidate median, ms | Five paired candidate minus baseline deltas, ms |
| --- | --- | --- | --- | --- | --- |
| expired | 1 | json | 21.309357 | 21.324404 | +0.053393, -0.141652, -0.201871, +0.098147, +0.243925 |
| expired | 1 | sse | 21.356274 | 21.361281 | +0.005007, +0.134721, -0.121525, -0.055023, +0.013151 |
| expired | 8 | json | 22.197052 | 21.841211 | -0.319547, -0.347145, -0.274368, -0.441392, -0.490572 |
| expired | 8 | sse | 22.319864 | 21.968686 | -0.361899, -0.322876, -0.351178, -0.173738, -0.481708 |
| fresh | 1 | json | 0.065101 | 0.070198 | -0.007453, +0.005097, +0.113847, +0.000011, -0.051291 |
| fresh | 1 | sse | 0.103817 | 0.096443 | -0.016888, +0.006201, -0.084783, -0.012231, +0.006710 |
| fresh | 8 | json | 0.581423 | 0.557025 | -0.075080, +0.013795, +0.005583, +0.002917, -0.048413 |
| fresh | 8 | sse | 0.637368 | 0.627112 | +0.078115, -0.027395, +0.005200, -0.097398, -0.063079 |
| no-store | 1 | json | 21.395171 | 21.489413 | +0.174264, +0.103856, -0.021240, +0.068814, -0.084377 |
| no-store | 1 | sse | 62.262077 | 62.428892 | +0.459787, -1.230660, +0.459792, +0.499115, +0.166815 |
| no-store | 8 | json | 22.288069 | 22.457704 | +0.145291, +0.250359, -0.962853, +0.233145, +0.231363 |
| no-store | 8 | sse | 62.662978 | 63.128112 | +0.152915, +0.569778, +0.260198, +0.806621, +0.414565 |

Expired8 returned eight complete useful results with eight baseline conditional requests and one candidate conditional request in every JSON and SSE batch. Including the seed, GET counts were nine and two. The follow-up HIT added no request. Candidate batch completion was lower in all five pairs in both wire modes, with nonoverlapping arm ranges. Median paired reductions were 0.347 ms for JSON and 0.351 ms for SSE.

No-store8 SSE was slower in all five pairs, with median paired increase 0.415 ms. No-store8 JSON was slower in four pairs. Fresh and single-caller expired controls had mixed signs and overlapping ranges. The reports establish these fixture observations. They do not assign a cause to the control regressions or establish a general latency benefit.

The timer includes network service wait, complete body decoding, exact visible and structured output, cache checks and schema validation. Each process contributes one batch sample. Five alternating rounds used AB, BA, AB, BA, AB order. All arms used the same fixed 20 ms origin delay, source path, fixture, toolchain and release profile. Setup, seed and post-batch probe are excluded. Full five-value ranges, per-round counts and source identities are in [the raw ledger](cache-expired-2026-12-07.json).

This is an anonymous current-thread loopback MCP workload with concurrency one or eight and one 1,974-byte origin payload. No-store SSE took about 62 to 63 ms in both arms, while most other origin-dependent cases took about 21 to 23 ms. The additional interval remains unattributed. No profile, allocator trace, TLS/WAN workload or saturation result was collected. Actual eight-participant gate admission comes from the separate component test, not the socket fixture.

The preview uses bounded per-entry and per-proxy participants and an extra boxed future on expired calls. Boxing cost remains unmeasured. Its epoch/pointer checks and response publication remain separate operations. They do not prove atomic publication, read linearizability, continuous credential checking or prevention of old-validator transmission during downstream admission. These limits remain explicit despite passing focused mutation, auth, cancellation and deadline tests.

All measured processes exited successfully, joined both listeners and left no active origin exchange or remaining process group. Original baseline evidence and failed functional setup attempts remain preserved. No candidate production code was integrated.
