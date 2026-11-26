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
- Feature 3: bounded same-origin document crawl (four Tokio workers, depth two,
  eight additional pages, 1.5-second ceiling), dedicated document readers, and
  server/CLI/watch integration. 186 workspace tests pass; Clippy passes.

Every completed feature has run `cargo test --workspace` and
`cargo clippy --workspace --all-targets -- -D warnings`. No existing tests have
been removed. Explicit release benchmarks are ignored in normal debug test runs.
Run `scripts/verify-roadmap.sh` for the reproducible combined gate. Benchmark
scope/results are documented in `PERFORMANCE.md`; tests are recorded in
`VALIDATION.md`. Nothing has been pushed remotely.

## Next work, in requested order

4. MCP 2026 resource and prompt exporters. Core header validation already handles
   `resources/read` URI mirrors and `prompts/get` name mirrors. Add typed models
   in `reify-core/src/mcp`, then scoped list/read/get handlers using the same mount
   validation and prepared proxies as tools. Advertise capabilities only once
   implemented. Resource URIs must map only to the current mount's document tools,
   never arbitrary caller-provided URLs. Reuse upstream response caching and
   credential checks. Prompt templates must describe discovered tools and warn
   about mutations without executing them. Check the authoritative 2026-07-28
   resources/prompts specification in modelcontextprotocol/modelcontextprotocol.
5. Bounded safe-method retries with exponential backoff/jitter, per-domain adaptive
   token buckets, and circuit breaking. Preserve the no-mutation-retry invariant;
   honor cancellation and Retry-After within an overall execution deadline.
6. HTTP/3 and connection reuse. Verify current Reqwest feature/configuration
   requirements first. Keep non-idempotent requests out of replayable 0-RTT paths;
   do not claim successful QUIC negotiation without transport-level evidence.

After the six features, identify further improvements from measured bottlenecks
and verified correctness gaps, as requested. Keep each new increment separately
verified and committed. The objective is not complete yet.
