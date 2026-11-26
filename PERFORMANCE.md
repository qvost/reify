# Performance audit

## Native HTTP/2 and HTTP/3 transport (2026-11-26)

Feature 6, Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, Fat LTO release.
Five independent local TLS fixture runs; the table gives the median of each
run's latency percentile and its observed range. No protocol winner or WAN
speedup is inferred: H2 uses direct loopback TCP, whereas H3 includes a two-socket
UDP relay used by the protocol-proof fixtures. The initial observed load average
was 3.99/1.84/1.32 while release linking was active; unrelated linking could use
one CPU during these repeats. Scheduling and local protocol/serialization work
dominate this tiny response workload.

| Fixture | Requests per run | Median P50 (range), µs | Median P95 (range), µs |
| --- | ---: | ---: | ---: |
| Warm H2 | 100 | 24 (24–25) | 32 (30–88) |
| Warm H3 | 100 | 34 (33–35) | 47 (44–51) |
| H3 redial, early disabled | 20 | 747 (741–752) | 819 (784–1,005) |
| H3 redial, anonymous early eligible | 20 | 653 (646–656) | 699 (684–714) |

Each warm-protocol run reports one server-observed connection for that protocol;
separate barrier fixtures prove simultaneous streams. All calls consume and
check the full two-byte response and observed protocol. There are no response
caches or mocks in this transport fixture. Warm-call timings include request
construction, public transport execution, protocol work, and full-body checking.
Redial per-call latency excludes closing the previous connection and synchronizing
on an available TLS ticket/settings snapshot; whole-loop elapsed time includes
that setup. Every early-eligible run reports **20/20 accepted resumptions**, and
every disabled run reports **0/20 early attempts**. All five runs have zero errors.
The separate held-server-packet test proves that an application request can be
decoded before the handshake completes; an accepted-resumption counter alone is
not packet-timing evidence.

This measures the shared HTTP engine with an in-process TLS peer. It excludes MCP
routing, schema rendering, HTML extraction, server admission delays, browser work,
DNS on these IP-address fixtures, Internet latency and packet loss. It does not
establish unrestricted throughput, a whole-tool SLA, or a production speedup.

```sh
cargo test -p reify-transport --lib --release
cargo test -p reify-transport --lib --release tests::benchmark_transport_pool_and_resumption -- --ignored --exact --nocapture
```

The combined post-transport gate also reran every earlier roadmap fixture with
zero errors: warmed cache lookup batch-mean P50 **222.9 ns**, four-field form
encoding **379 ns** mean, six-page/four-worker crawl **3,155 µs**, resource/prompt
list routes **18,114/25,511 ns** mean, and synthetic origin admission **182 ns**
mean. The uncached rate-enforcement fixture observed all **100 upstream calls**
in **9,003 ms**, P50 **99,606 µs**, P95 **100,678 µs**, at 10/s with burst 10.
These are single-run checkpoints with the individual scopes described below,
not comparisons or new service-level guarantees.

## Local capacity boundary checkpoint (2026-11-26)

After distinguishing local capacity rejection from upstream failure, both
resilience release fixtures pass: **206 ns mean** for 100,000 synthetic healthy
admissions, and **100 real upstream calls**, zero errors, **9,003 ms** elapsed,
P50 **99,658 µs**, P95 **100,646 µs** at 10/s with burst 10. Their scopes remain
the ones below; neither fixture measures capacity-rejection latency. The actual
pending-body saturation regression passes in debug and Fat LTO release and
supplies the correctness evidence for this change.

These are single-run checkpoints, not a speedup comparison. Linux x86-64,
Rust 1.99.1, 16 exposed CPUs; the observed governor was `powersave` and load
average 1.84/2.27/1.99 while the HTTP fixture was linking.

## Upstream resilience (2026-11-26)

Feature 5, Linux x86-64, Rust/Cargo 1.99.1, Fat LTO release, 16 exposed CPUs;
observed load average before this run was approximately 1.2–1.6. These are
single-run fixture measurements and make no before/after speedup claim.

- **192 ns mean**, 100,000 successful origin admissions in the CPU fixture.
  Includes URL-origin materialization, hashing, bounded registry lookup, Arc and
  mutex operations, bucket refill/admission, circuit inspection, and healthy
  completion. The origin is installed before timing. A synthetic monotonic clock
  advances 100 ms per operation so the configured bucket has capacity. Async
  queue permits, actual waiting, network, and response rendering are excluded.
- **100 real upstream calls, zero errors, 9,002 ms elapsed** in the uncached HTTP
  fixture, using one origin at 10 requests/second with burst 10. P50 per-call time
  was **100,307 µs**, P95 **100,510 µs**. The initial burst explains why 100 calls
  finish in roughly nine seconds. Admission waiting intentionally dominates this
  workload. Each timed call uses the public one-shot proxy API, validates a tool,
  sends real loopback HTTP, and consumes/checks the complete body; it excludes the
  MCP envelope and browser startup. A custom request header disables response-cache
  admission, and an independent upstream counter confirms all 100 calls occurred.

The CPU fixture is not whole-invocation latency or unrestricted throughput. The
HTTP fixture demonstrates rate enforcement; it is not a comparison with an
unlimited client, a WAN latency measurement, or a retry-storm throughput benchmark.

```sh
cargo test -p reify-server --release --lib resilience::tests::benchmark_origin_admission -- --ignored --exact --nocapture
cargo test -p reify-server --release --test resilience benchmark_rate_enforcement -- --ignored --exact --nocapture
```

## MCP resource and prompt lists (2026-11-26)

Feature 4 Fat LTO fixture, 10,000 successful requests per method, one mount with
two resources and three prompts: `resources/list` **17,302 ns** mean;
`prompts/list` **24,869 ns** mean. This includes constructing each request,
in-process Axum routing, protocol/mount validation, serialization, collection,
and parsing the complete result. It excludes sockets, upstream I/O, and browsers.
These are single-run averages, not production latency percentiles or a comparison
against an earlier implementation. Results contain the expected catalogs with
zero errors. Unlike tool lists, these small exporter lists currently serialize
owned models; borrowed serialization is a measurable future optimization.

```sh
cargo test -p reify-server --release --test exports benchmark_prepared_export_lists -- --ignored --exact --nocapture
```

The audit now covers seven crates. Repeated work moves to compilation or cache
installation while protocol validation, credential scope, resource bounds, and
process cleanup remain enforced.

## Changes

| Area | Optimization |
| --- | --- |
| Core | Borrow canonical hosts for BLAKE3 input; normalize ASCII goals in one buffer; compare MIME types without lowercase copies; consume tool arguments and results. Normalize already parsed URLs without reparsing. Unicode normalization and key preimages remain compatible. |
| CDP | Serialize commands from borrowed fields without an intermediate JSON tree. Deserialize directly into typed envelopes. The probe borrows method/session strings and raw parameters when skipping unused events; general CDP clients retain the full event stream. Prune canceled commands when the bounded pending table fills instead of scanning on every command. |
| Capture | Reject static resource types before URL parsing. Move request IDs, methods, header keys/values, cookie arrays, and raw GraphQL text out of events. Parse plain response JSON directly from existing strings. |
| Process lifecycle | Run discovery and process spawning off the async executor; reuse the stderr buffer; concurrently enable independent CDP domains before navigation. Retain isolated profiles/process groups and TERM/KILL/reap behavior. |
| Synthesis | Accumulate object-field observations in one pass; move schema nodes into parent objects; tokenize deduplicated borrowed JSON field names; cache ranking tie keys; avoid concatenating entire payloads into frame-sort keys; tokenize via a character iterator. |
| Cache | Share immutable snapshots. Prepare validators, ordered query mappings, header mirrors, credential headers, and compact tool-definition JSON before acquiring the write lock. Drop retired validator/schema graphs after unlocking. Use direct mount-token lookup and avoid gate-table scans for existing gates. |
| MCP responses | Serialize borrowed list/bootstrap envelopes and cached `RawValue` definitions. Eliminate repeated schema validation and schema-tree construction/copies. Consume invocation arguments and response text where ownership permits. |
| Upstream HTTP | Retain the pooled Reqwest client. Use prepared validation/headers and borrow JSON bodies through serialization. Reserve bounded Content-Length capacity; transfer valid UTF-8 response buffers into strings. Preserve redirect, retry, and credential policies. |
| Bridge | Prepare configured credentials at insertion and share exact-host header snapshots. Copy only stored headers not overridden by a request. Release retired session bundles after unlocking. Retain pooling and bounded reads. |
| CLI | Stream borrowed probe diagnostics through a 64 KiB stdout buffer. Avoid a second capture JSON tree and whole pretty-printed string; move gateway results out of envelopes. Preserve broken-pipe handling and diagnostic auth exclusions. |

`ServerStore::prepared` ties derived data to the exact `Arc<CachedApp>` generation.
Healing installs complete replacements; running calls finish against their
original snapshots. Invalidations/newer writes still prevent stale healers from
resurrecting old state. Prepared renderers never retain invocation arguments.

Preparation retains validators/plans and one compact JSON copy per definition in
exchange for eliminating repeated compilation and transient trees. Old generations
live only while readers hold snapshots. The store uses short Tokio locks, not a
lock-free algorithm. Public owned lookup and one-shot rendering APIs remain;
server hot paths use prepared shared data.

No browser pooling, speculative mutation retries, shortened observation windows,
unbounded buffers, or unmeasured HTTP pool tuning was added. Expiry pruning still
scans cache entries during insertion, and the mount registry retains tokens for
the server lifetime. Large-cardinality write contention and capacity policy need
a separate workload measurement.

## Release measurement

[`hot_paths.rs`](crates/reify-server/examples/hot_paths.rs) issues requests through
the actual in-process Axum router. It includes request construction, parsing,
routing, mount lookup, response construction/serialization, and collecting the
complete response body. The fixture uses a real synthesized POST tool with 64
nested body fields plus the root meta-tool, at concurrency one. Compilation,
insertion, and the first request are excluded. There are no sockets, browser
startup, upstream I/O, or retries in this fixture.

Linux x86-64, Rust/Cargo 1.99.1, optimized release builds, five alternating runs
per side, 5,000 timed requests per run:

| Run | Before, ns/request | After, ns/request |
| --- | ---: | ---: |
| 1 | 250771 | 4153 |
| 2 | 296588 | 6090 |
| 3 | 363096 | 6077 |
| 4 | 342278 | 5374 |
| 5 | 361259 | 5899 |
| Median of run averages | 342278 | 5899 |

The scoped warm route is faster: **342.3 µs → 5.9 µs**, about 58×. Ranges are
250.8–363.1 µs before and 4.2–6.1 µs after. These are run averages, not latency
percentiles. The host exposed 16 CPUs with load averages near 2.2 before comparison;
alternating runs reduce shared-host noise. Every request returned success. The
first/last responses were parsed and checked for both tools and all 64 body fields.
Definition JSON was byte-identical across builds (11,528 bytes). All 50,000 timed
requests completed with zero errors.

A separate diagnostic scope measured baseline definition validation,
materialization, and serialization at 111.8 µs/request, approximately 45% of that
diagnostic run's 250.9 µs route time before the handler's additional tree copies.
The optimized route eliminates that work and those copies; it primarily parses
the small request and writes cached bytes. No CPU sampling profiler was available;
the component timing is supporting evidence, not an allocation-count measurement.

The result establishes a sub-millisecond CPU path for this fixture, not production
network latency, concurrent throughput, or a live-site capture speedup. Browser
startup, page behavior, and upstream round trips still require live measurement.

Reproduce the current side:

```sh
cargo run --release -p reify-server --example hot_paths -- 5000
REIFY_PROFILE=1 cargo run --release -p reify-server --example hot_paths -- 1000
```

`REIFY_DEFINITION_OUT=/path/to/tools.json` saves canonical definitions outside the
timed region for cross-build comparison. Session baseline sources and executables
were retained at `/tmp/reify-performance-baseline` and
`/tmp/reify-hot-paths-{before,after}`; `/tmp` is not permanent project storage.

## Correctness

Nine new regression tests cover owned wire projections/metadata, Unicode goal
normalization, prepared rendering and borrowing, filtered CDP parsing (escaped
strings and explicit null replies), captured payload ownership, cache replacement,
validation before dispatch, and exact-host bridge snapshots. Existing expiry,
generation-race, concurrent-miss, healing-failure, and reaping tests remain.
See [VALIDATION.md](VALIDATION.md) for final commands and the six TCP tests blocked
by this environment. The benchmark does not replace those integration tests.

## HTTP response cache benchmark (2026-11-26)

The concurrent TinyLFU cache lookup benchmark uses a precomputed URL key, a
4 KiB immutable body, one million lookups after 10,000 warmup iterations, and
25 timing batches. It includes concurrent-cache lookup, Arc/Bytes cloning,
and freshness calculation. A Fat LTO release run measured a median batch mean
of 222.8 ns and a 96th-percentile batch mean of 223.8 ns, with zero lookup errors.
These are batch statistics, not individual request percentiles.

This is an isolated single-thread benchmark on the current execution host. It
excludes tool validation/rendering, allocations for HTTP request construction,
response serialization, HTML extraction, executor scheduling, and network time.
It establishes sub-microsecond retrieval for this fixture, not a universal
end-to-end latency guarantee or a contention/tail-latency bound.

Reproduce the final implementation and record host-local output with:

```sh
scripts/verify-roadmap.sh
```

## Mutation form serialization (2026-11-26)

A Fat LTO release microbenchmark measured **410 ns mean** to serialize four
URL-encoded fields (including repeated tags and a Unicode message), over 100,000
iterations with zero errors. This measures only deterministic form serialization,
including allocation; it excludes schema preparation, rendering, and networking.

```sh
cargo test -p reify-core --lib --release domain::body::tests::benchmark_form_encoding -- --ignored --nocapture
```

## Parallel document crawl fixture (2026-11-26)

A Fat LTO release run fetched a landing page plus five additional loopback HTML
pages in **2,553 microseconds**, with four simultaneous workers, depth two, and
zero errors. A barrier requires all four first-level requests to be active before
they can complete, so the test also verifies parallel scheduling. The measure
includes HTTP discovery and HTML parsing; it excludes browser startup. This is a
single local fixture measurement, not production-site or tail-latency evidence.

```sh
cargo test -p reify-probe --release --test deep_crawl crawls_four_sections_in_parallel_and_follows_one_more_level -- --exact --nocapture
```
