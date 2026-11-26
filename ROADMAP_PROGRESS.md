# Reify evolution progress

Date: 2026-11-26. Work remains active under the continuous evolution objective.

## Verified implementation sequence

- Baseline checkpoint `1edf521`: preserved pre-existing document compilation,
  extraction, and CLI changes after workspace tests and Clippy passed (154 tests).
- Feature 1, `90c06af`: bounded concurrent HTTP-aware SWR response cache,
  ETag/304 validation, credential/variant isolation, streaming cache admission,
  mutation invalidation, and MCP/HTTP cache indicators. 169 workspace tests passed.
  Fat LTO warmed lookup fixture: approximately 223 ns per lookup; this excludes
  rendering, serialization, and transport, and is not whole-invocation latency.
- Feature 2, `0911b43`: mutation flags, strict JSON/form schemas, encoding-aware
  endpoint clustering and execution, conservative MCP annotations, and speculative
  same-origin POST-form inspection without submitting or exposing live values.
  181 workspace tests passed. Form serialization fixture: 410 ns mean.
- Feature 3, `13b1b2d`: bounded same-origin document crawl (four Tokio workers, depth two,
  eight additional pages, 1.5-second ceiling), dedicated document readers, and
  server/CLI/watch integration. 186 workspace tests pass; Clippy passes.
- Feature 4, `b2bc02e`: mount-scoped MCP 2026-07-28 resources and prompts, typed portable
  models, content/link views backed by known document plans and the response
  cache, inert tool-specific task templates, mutation warnings, JSON/SSE routing,
  and strict URI/header/argument validation. 199 workspace tests pass; Clippy passes.
- Feature 5: shared admission/retry/circuit policy for buffered calls, streaming
  calls, resources, and SWR refreshes. Adaptive buckets, bounded origin/queue state,
  jittered safe-request retries, Retry-After, body-completion outcomes, cancellation
  recovery, mutation cache fencing, and a shared execution deadline. 218 workspace
  tests pass; Clippy passes.

Every completed feature has run `cargo test --workspace` and
`cargo clippy --workspace --all-targets -- -D warnings`. No existing tests have
been removed. Explicit release benchmarks are ignored in normal debug test runs.
Run `scripts/verify-roadmap.sh` for the reproducible combined gate. Benchmark
scope/results are documented in `PERFORMANCE.md`; tests are recorded in
`VALIDATION.md`. Nothing has been pushed remotely.

## Next work, in requested order

6. HTTP/3 and connection reuse. Verify current Reqwest feature/configuration
   requirements first. Keep non-idempotent requests out of replayable 0-RTT paths;
   do not claim successful QUIC negotiation without transport-level evidence.
   Inspection of installed Reqwest 0.12.28 shows its H3 connector awaits the full
   QUIC handshake; setting `tls_early_data(true)` alone does not call Quinn's
   `into_0rtt`. A real early-request path therefore needs a native H3/Quinn adapter
   or a verified upstream change. Prefer a shared transport module/crate for SSR
   and execution, preserving streamed bodies, response bounds, protocol identity,
   certificate validation, deadlines, and safe TCP fallback. Keep authenticated,
   body-bearing, and mutating requests out of early data, and test accepted early
   requests, rejected early data, connection reuse, and H2 multiplexing on local
   TLS/QUIC fixtures. Do not substitute a flag-only implementation.

After the six features, identify further improvements from measured bottlenecks
and verified correctness gaps, as requested. Keep each new increment separately
verified and committed. The objective is not complete yet.
