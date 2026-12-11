# Local upstream admission measurements

December 11, 2026. Baseline commit `8e0a53de`, including the existing FIFO admission correction.

Local admission now records outcomes and elapsed wait through the existing optional telemetry handle.
These measurements explain local waiting and rejection. They do not establish a production speedup.

## Instruments

Both instruments use the same OpenTelemetry providers as dispatch measurements.
OTLP exports and the existing `/metrics` endpoint observe the same recordings.

| OpenTelemetry name | Prometheus name | Measurement |
| --- | --- | --- |
| `reify.upstream.admission` | `reify_upstream_admission_total` | One counter increment per completed admission attempt. |
| `reify.upstream.admission.wait` | `reify_upstream_admission_wait_seconds` | One histogram observation in seconds per completed admission attempt. |

The histogram exports `_bucket`, `_sum`, and `_count` series.
Its finite bucket boundaries in seconds are `0`, `0.01`, `0.05`, `0.1`, `0.25`, `0.5`, `1`, `2`, and `3`.
Prometheus also exports the standard `+Inf` bucket.

The only application label is `outcome`, with the fixed values below.
Prometheus adds the fixed instrumentation scope `otel_scope_name="reify"` and histogram bucket label `le`.
No origin, URL, host, tool, tenant, credential, caller value, or error text becomes a label.

| Outcome | Boundary |
| --- | --- |
| `admitted` | A token is granted. The FIFO turn ends before transport execution. |
| `deadline_exceeded` | The FIFO wait expires, the deadline is already reached, or the next token cannot arrive before that deadline. |
| `queue_full` | The attempt cannot acquire one of the 64 waiter permits. |
| `circuit_open` | Origin state rejects the attempt because the circuit is open or another recovery probe is in progress. |
| `cancelled` | A polled admission future is dropped while waiting for its FIFO turn or a token. |
| `origin_capacity` | The resilience origin registry rejects a new origin after its existing idle-reclamation pass. |
| `state_unavailable` | The origin-registry or admission-state mutex is poisoned at lookup or admission. |

## Measurement boundary

For an existing or newly registered origin, elapsed wait starts immediately before the waiter-permit attempt.
It includes the FIFO turn wait, token wait, and local admission checks.
The measurement ends when admission grants a token, rejects the attempt, or observes cancellation.
Origin lookup failures record only their elapsed lookup time. A successful lookup adds no separate observation.

Each recorded outcome increments the counter once and adds one histogram observation, including immediate rejection and cancellation.
Cancellation releases the FIFO turn and waiter permit through their existing ownership.
It does not spend a token or count as `admitted` while admission is pending.
A future dropped before its first poll has made no attempt and records nothing.

An admitted attempt remains `admitted` if transport execution later fails, times out, or is cancelled.
The label describes token admission, not upstream success or response-body completion.
Transport origin-capacity and stream-capacity errors are outside this boundary and are never inferred from a transport failure.
Errors during retry-backoff state checks are also outside an admission attempt.

These are per-attempt measurements. A safe call retried once records two admission attempts.
Backoff between retries is outside admission wait.
A response-cache hit has no admission attempt. A background refresh records its own attempts when it enters resilience.
Bridge lookup, request preparation, compilation, and gateway admission before resilience are outside these instruments.

`reify.dispatch.duration` starts inside transport after local resilience admission and ends at response headers or a transport error.
It includes transport work and its own resource waits. It excludes this FIFO and token wait, retry backoff, and response-body reads.
The admission and dispatch histograms therefore describe distinct stages and can have different counts.
Pending admission attempts have no completed observation until they finish or are dropped.

## Policy and access

Admission retains the existing maximum rate of 10 requests per second, burst of 10, adaptive floor, and 64 waiter permits per origin.
The FIFO turn and token wait share the existing three-second admission budget, bounded by a shorter caller deadline.
The request budget remains 20 seconds. Retry-After, circuit recovery, safe-method retries, and mutation non-replay retain their current behavior.
The FIFO mutex still ends before network work. Tenant proxies retain separate origin state, and response caching keeps its existing boundaries.

`/metrics` uses the existing tenant authentication checks and `Cache-Control: no-store`.
Enabled telemetry remains one shared server measurement set. Tenant authentication grants access to that shared set, without tenant labels or per-tenant filtering.
Disabled telemetry creates no exporters or admission measurements and preserves proxy construction without a Tokio runtime.

## Focused evidence

The resilience unit test `admission_telemetry_counts_waits_cancellation_and_local_rejections_once` uses paused Tokio time and explicit polling.
It cancels the middle FIFO waiter at 20 milliseconds and the head token waiter at 40 milliseconds.
The remaining waiter receives its token at 100 milliseconds, including 40 milliseconds for the FIFO turn and 60 milliseconds for the token.
The test checks exact outcome counts, histogram counts and sums, mutex availability, and return of all 64 waiter permits.
It also exercises both admission and registry state failures at their actual local boundaries.

The telemetry export test checks all seven outcomes, their exact counter and histogram observations, fixed labels, and both OTLP metric names.
The server integration test `enabled_proxy_admission_metrics_precede_dispatch_and_preserve_tenant_auth` uses a real loopback origin through the authenticated MCP router.
It checks that admission metrics exist while the first response head is blocked, one retry creates a second attempt, and a cache hit creates none.
It also checks that missing or invalid credentials and a spoofed tenant selector cannot scrape enabled metrics.

Existing FIFO integration assertions remain in `crates/reify-server/tests/resilience.rs` without edits.
Focused correctness checks cover resilience, telemetry export, retries, bodies, deadlines, and tenant isolation.
No production release build, timing experiment, or benchmark matrix is part of this change.
