# MCP resource and prompt verification (2026-11-26)

`cargo test --workspace`: **199 passed**, no failures. Clippy with
`--workspace --all-targets -- -D warnings` passes. Thirteen additional tests cover
portable result types, string-only prompt inputs, capability discovery, empty
root catalogs, mounted resource/cache sharing, mount/URI isolation, stale mount
generations, authenticated cache bypass, inert prompts and mutation warnings,
header mirrors, SSE completion, unsafe document-plan filtering, IPv6 authorities,
and sanitized upstream failures. Existing tests are retained.

The implemented methods are `resources/list`, `resources/read`,
`resources/templates/list` (empty because all resources are concrete),
`prompts/list`, and `prompts/get`. No subscriptions or change notifications are
advertised. Listings are single-page, private, generation-bound catalogs; unknown
cursors are rejected. Unknown resource URIs use the protocol's `-32602` error.

# Parallel document crawl verification (2026-11-26)

**186 workspace tests pass** (181 before this feature), and workspace Clippy
passes with zero warnings. New cases verify four simultaneous requests, a second
discovery level, retention of the landing result on 404/timeouts, rejection of
cross-origin redirects before forwarding, scoped candidate selection, and
deterministic dedicated readers. Existing tests remain enabled.

The release loopback crawl fixture completes six pages in 2,553 microseconds
with four simultaneous workers. See `PERFORMANCE.md` for scope and reproduction.

# Mutation synthesis verification (2026-11-26)

The workspace passes **181 tests**, up from 169 after the response cache.
`cargo clippy --workspace --all-targets -- -D warnings` passes. No existing tests
were removed. A real Chromium fixture confirms contact forms are inspected
without submitting requests or exposing live field/hidden-token values.

New checks cover POST/PUT/PATCH execution, strict nested schemas, form encoding,
repeated fields, malformed escapes and missing capture data, legacy-plan flags,
forged mutation flags, encoding-separated clusters, unsupported bodies, and
speculative provenance. The Fat LTO form serialization benchmark reports
410 ns per operation over 100,000 iterations for a four-field fixture.

# Current verification (2026-11-26)

The HTTP response-cache implementation passes `cargo test --workspace`: **169
tests passed**, with the explicit release microbenchmark excluded from the
normal debug run. The baseline contained 154 passing tests; none were removed.
`cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
Loopback integration fixtures run successfully in the current environment.

New cases cover freshness/SWR boundaries, restrictive and malformed policies,
Age correction, credential and variant isolation, ETag/304 reuse and mismatch,
single-flight refresh guards, timeout rejection, mutation generation fencing,
bounded bodies, JSON/SSE indicators, and retention after a failed refresh.
The release microbenchmark uses the workspace Fat LTO profile; see
[PERFORMANCE.md](PERFORMANCE.md) for measurement scope and results.

Run `scripts/verify-roadmap.sh` to reproduce tests, Clippy, and the benchmark.

---

The following record describes an earlier restricted sandbox, not the current
verification environment.

# Verification record

All six workspace members and the final requested CLI dependencies compile.
The performance audit adds nine regression tests and SSR extraction adds twelve;
no tests were disabled or made to accept a production failure.

## Completed checks

- `cargo test --workspace --offline --no-run` compiles every workspace test.
- `cargo clippy --workspace --all-targets --offline -- -D warnings` passes.
- `cargo fmt --all --check` passes.
- The workspace run excluding only the six TCP fixtures below passes **89 tests**:
  bridge 6, CLI 7, core 21, probe 25, server 17, synth 13.
- SSR tests cover all four state markers, conservative HTML/JavaScript scanning,
  request headers and redirects, streamed body limits, final-response auth,
  browser bypass, timeout cancellation, and Chromium fallback. HTTP dispatch is
  tested in process; live SSR network latency is unverified.
- A real process-level CLI failure fixture confirms browser children and their
  temporary profiles are reaped before binary exit.
- The release-built Axum fixture checks successful routing, complete response
  bodies, and equivalent tools. Its measurements and scope are in
  [PERFORMANCE.md](PERFORMANCE.md).

## Environment restriction

`cargo test --workspace` does **not** pass in this sandbox. The OS rejects TCP
listener binding with `EPERM` / `Operation not permitted`. The same failures
were reproduced before this audit. The workspace run stops at the probe's two
socket fixtures; a separate `cargo test -p reify-server` confirms its four TCP
fixtures fail at the same mock-listener bind, before executing tested behavior:

- `loopback_http_discovers_websocket`
- `socket_correlates_out_of_order_replies_and_reports_disconnect`
- `test_tool_execution_proxy`
- `test_drift_detection_and_self_healing`
- `schema_404_rebuilds_without_retrying_the_upstream_mutation`
- `invalid_arguments_and_missing_mount_never_touch_upstream`

Those tests remain enabled. A complete test pass, live Chromium capture, real
HTTP connection reuse, and production latency remain unverified here.

The explicit reduced run used for this environment is:

```sh
cargo test --workspace --offline -- \
  --skip loopback_http_discovers_websocket \
  --skip socket_correlates_out_of_order_replies_and_reports_disconnect \
  --skip test_tool_execution_proxy \
  --skip test_drift_detection_and_self_healing \
  --skip schema_404_rebuilds_without_retrying_the_upstream_mutation \
  --skip invalid_arguments_and_missing_mount_never_touch_upstream
```

## Re-run with TCP access

```sh
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

A Chromium installation and network access are additionally needed for live-site
smoke tests. No universal cold compilation or network latency guarantee is made.
