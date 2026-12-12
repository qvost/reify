# Reproducible public benchmark

## Latest runtime measurement, December 11, 2026

The [runtime report](docs/performance/measured-runtime-2026-12-11.md) compares
frozen current source with a document-formatting optimization. Both arms identify
as v0.2.9; this is a source comparison within that version. Five alternating pairs
completed 32,000 useful calls with zero errors: 12,000 mixed calls and 20,000
cached large-document calls, with JSON and SSE represented.

| Cached large-document metric | Current baseline | Formatting optimization | Reduction |
| --- | ---: | ---: | ---: |
| Median gateway CPU per useful call | 0.345 ms | 0.285 ms | 17.4% |
| Pooled complete-call p50 | 0.625 ms | 0.550 ms | 12.0% |

The CPU metric is the median of five per-run CPU/call values. The complete-call
p50 pools 10,000 raw samples per arm. Each cached pair contains 2,000 calls per
arm, half JSON and half SSE, with full output checks, HIT status, no new origin
work and reused connections. See the [paired analysis](docs/performance/evidence/measured-runtime-2026-12-11/result-analysis.json).

Mixed throughput remained admission-limited. Two original mixed-stratum guard
signals remain in the report, alongside a separate 2,000-call paced
investigation. Those control calls are excluded from the 32,000 scored calls.
No general mixed-throughput, production speedup or sustainable offered-rate
capacity was demonstrated. The report contains the reproduction commands,
frozen build identities and remaining limits.

The [performance campaign](docs/performance/README.md) indexes the other dated
measurements. The Chromium benchmark below measures a different workload, and
its historical results retain their original dates, boundaries and evidence.
The [benchmark matrix](reify_benchmark_matrix.svg) and
[paired latency chart](reify_tradeoff_curve.svg) summarize the December 11 report.

## Reproduce the Chromium comparison

`reify bench` runs a controlled local experiment against actual Chromium. It
compares production MCP discovery and dispatch with scripted browser form
submission, and emits JSON evidence or Markdown tables. It requires Chromium;
there is no simulated browser or estimated latency fallback.

```sh
cargo build --release -p reify-cli --offline
./target/release/reify bench --output-dir /tmp/reify-bench-run
cat /tmp/reify-bench-run/report.md
```

The workspace release profile enables Fat LTO, optimization level 3, one codegen
unit, abort-on-panic, and symbol stripping. Offline builds require the locked
dependencies in Cargo's cache; use `cargo fetch --locked` while online to prepare
a new checkout. The benchmark itself uses only local fixtures.

The output directory must be new and its parent must exist. Both `report.json`
and `report.md` describe the **same run**. Without `--output-dir`, the command
writes only the selected format to stdout. Redirect JSON with:

```sh
./target/release/reify bench --format json > /tmp/reify-bench.json
./target/release/reify --chromium /path/to/chromium bench --format markdown
```

Chromium discovery honors `--chromium`, `REIFY_CHROMIUM_PATH`, the Playwright
cache, and PATH. Compilation and the baseline use the same resolved executable.
No internet access, API key, browser account, or model inference is required at
runtime. Unset `REIFY_BRIDGE_TOKEN`; companion credentials are rejected before
any fixture or browser starts. HTTP clients disable proxies and redirects.
Chromium uses the managed headless launcher and an isolated temporary profile.
The current native CLI requests Chromium's platform sandbox by default for both
benchmark sides. `--chromium-sandbox disabled` or
`REIFY_CHROMIUM_SANDBOX=disabled` explicitly requests `--no-sandbox`; the CLI option
overrides the environment. A startup failure does not trigger a retry with the
sandbox disabled. Reports record the requested policy, which does not attest
which sandbox protections the operating system actually applies. Historical
runs below retain their original launch policies and measured values.

## Experiment

The embedded `catalog-v1` fixture serves one HTML search form and one JSON GET
endpoint from ephemeral IPv4 loopback ports. The endpoint returns the query,
category, and twelve deterministic records. Two page-initiated API calls show
the compiler inputs with and without the optional category. SSR admission
inspects the page first. The native GET search form requires Chromium observation
and can induce a further real form request. Captured traffic goes through the
existing probe, synthesis,
compilation admission, validation, preparation and store implementations.
Embedded profiles are disabled; every trial has a new server and empty store.

Each trial runs both sides, alternating which side runs first. Each side gets
its own fixture. Reify shares one serialized Chromium pool across trials, with
a fresh incognito context per probe and a new server and empty application store
per trial. The browser baseline launches Chromium with a fresh profile for every
trial. Baseline browser owners drop after each trial, while the Reify pool stays
alive through warm calls and later mounts. Physical reaping can overlap later
work. After all trials, the pool drops and physical cleanup must finish before
a successful report. One verified untimed warmup precedes each side's timed
calls. All requests are sequential.

| Measurement | Reify | Browser baseline |
| --- | --- | --- |
| Startup-inclusive mount readiness | Real HTTP bootstrap `tools/call(reify, fresh=true)` through completed JSON response, including actual browser launch, live capture, synthesis and mount | Chromium launch, CDP attachment, navigation, both initial fetches and verified DOM result |
| Pooled-browser fresh-context mount readiness | The same bootstrap and compilation with a reused Chromium process and a new incognito context, without a browser launch | No samples. Every baseline trial launches Chromium |
| No-browser mount readiness | Explicit category for a probe with no browser acquisitions, such as an SSR-only path. Not expected for `catalog-v1` | No samples |
| Warm dispatch | HTTP `tools/call` with existing mount/client, schema validation, production cache/resilience/transport, full content read and equality check | CDP fills the actual form and calls `requestSubmit`, awaits its fetch/render, extracts all rows from DOM and checks equality |
| Discovery context tokens | Compact actual `tools/list.result.tools` JSON, including the bootstrap tool | Rendered `document.body.outerHTML` with script/style/noscript nodes removed |
| Input schema accuracy | Actual input schema returned by `tools/list` | Explicit baseline mapping live required text/search controls and select options to JSON Schema |

These readiness categories do different work. Reify records launches and reuse
acquisitions for each actual probe call. The first pool acquisition launches
Chromium. Later acquisitions normally reuse it, but idle expiry, recycling,
process death, or failed CDP discovery can cause another launch. Any call with a
launch is startup-inclusive, even if it first acquired a reused process. A call
with reuse and no launch is pooled-browser fresh-context. Zero browser work has
its own category. Classification uses these observations, never trial number or
elapsed time. Empty application stores and fresh browser contexts do not imply
cold OS caches, DNS, or a fresh Reify executable. OS caches remain warm between
trials and harness invocations. No startup speed ratio is inferred. The contexts also convey different
information; their token counts are not complete agent bills. This workload
has no screenshots, vision/model calls, action planning, WAN traffic, TLS, QUIC,
external DNS, authentication, mutations, or concurrent users. It cannot establish
a global product ranking or predict performance on arbitrary websites.

Fixture setup, server binding, listing, context extraction/tokenization, schema
scoring, report serialization and physical teardown are outside latency timing.
Both warm sides include request construction, full parsing and exact result
comparison; hashes and independent counter checks follow the timing boundary.
Benchmark-owned cancellation guards wrap both local routers, and fixture counters
add instrumentation costs. The raw samples retain those measured boundaries.
The probe's observation windows remain part of mount cost. CDP commands
retain their existing five-second limit; `--timeout` bounds each higher-level
operation. Server compilation and upstream policies retain their own limits.

## Proof of work and failures

Every timed call uses a unique query shared by both sides. The fixture returns
`Cache-Control: no-store`. A successful sample requires the complete expected
response, including every record and echoed query, and exactly one successful
upstream call. Missing work, cached/stale results, extra requests, malformed
RPC responses, HTTP/tool errors, timeouts, and cleanup failures fail the command
with exit code 1 and no successful stdout report. Interrupts return 130.

The fixture records discovery requests, warmup requests, timed successful
requests, and errors separately. JSON retains each sample's result hash and
byte count. Matching query/result hashes across sides can be checked directly.
A failed run is not silently converted into a zero-latency sample or omitted
from a successful denominator. Output files are written after measurement and
checks complete. A filesystem write failure can leave an incomplete new output
directory and returns an error; existing directories are never overwritten.

## Tokens and schema scoring

Tokens use the embedded `cl100k_base` vocabulary through pinned `tiktoken-rs
0.12.1`, ordinary encoding. Special-token spellings in HTML/JSON are treated as
ordinary text. JSON contains the exact input text, UTF-8 bytes, token count and
BLAKE3 digest for each context, making counts independently reproducible. Ports
and actual tool metadata are retained, so small context-size differences across
runs are expected. This encoding is a named reproducible metric, not a claim
about every model's tokenizer or chat framing overhead.

Twenty labelled cases are held out from discovery. Ten valid cases include
Unicode, punctuation and absent optional category. Ten invalid cases include
missing/empty queries, wrong JSON types, unknown category and extra fields.
Both schemas use the same JSON Schema validator and the same cases. Accuracy is
`(true accepts + true rejects) / 20`, with all four confusion counts and every
individual classification retained. Positive means valid input.

Required text maps to `minLength: 1`; select options map to a string enum. This
DOM baseline is a deterministic form-constraint extractor, not a general browser
agent synthesizing an API contract. Unsupported control kinds fail the baseline.
Reify's observed query schema need not infer nonempty strings or the complete
category enum. Missing constraints must appear as false accepts, rather than
being hidden by testing only the traffic used for inference. Repeating the same
corpus across trials does not add independent schema coverage. These scores
measure input classification, not response schema induction or execution success.
Contexts of 280 tokens or more and imperfect classifications remain measured
quality results on both sides. They do not abort collection. Exact task output,
selected operation, upstream work, protocol validity, timeouts, and cleanup
remain strict execution checks.

## Catalog report compatibility

The corrected `catalog-v1` report uses `format_version: 2`. Consumers must check
both `scenario` and `format_version`. Other benchmark suites keep their existing
formats. Each measurement replaces version 1's `cold_ns` with `mount`, containing
`elapsed_ns`, `readiness`, and `browser_work`. Browser work retains per-call
`browser_launches` and `browser_reuses`, including CDP recovery acquisitions.
Readiness is `startup_inclusive`, `pooled_browser_fresh_context`, or `no_browser`.

Each lane summary replaces `cold_ns` with `mount_ns`, which has one optional
statistics object per readiness value. An absent category is JSON `null` and
appears as count zero with `n/a` quantiles in Markdown. Samples from different
readiness categories never share a mount distribution. Warm API call statistics
remain in `warm_ns`. Version 1 artifacts lack observed browser acquisitions and
can combine startup and pooled mounts. They cannot be relabelled as version 2
or split by trial index. Historical artifacts and numbers below retain their
original format and interpretation.

This remains a controlled CDP comparison. An actual Playwright MCP comparison
and resource profiling are separate future work.

## Repetitions and interpretation

Defaults are five paired trials and twenty warm calls per side per trial.
Within one invocation, Reify normally contributes one startup-inclusive mount
and four pooled-browser fresh-context mounts. The baseline contributes five
startup-inclusive readiness samples. Later Reify mounts request the same pool,
so they are not independent browser-start observations. Separate harness
invocations provide independent initial process-start observations, while OS
caches can stay warm. Both sides pause 100 ms **outside** timing before each timed call. This
keeps offered load below the production origin policy's ten calls per second;
the rate limit itself is not disabled. Set `--pace-ms 0` to include burst/queue
behavior deliberately, and retain that setting with any numbers you publish.

```sh
./target/release/reify bench --iterations 5 --warm-calls 20 --pace-ms 100 \
  --format json --output-dir /tmp/reify-bench-release
```

Iterations are bounded to 1–100, warm calls to 1–1000, and their product to 10,000
per side. Pacing is bounded to 0–10,000 ms. The global `--timeout` is 1–300 seconds
per operation. Long trials still obey the production mount TTL and can fail if
the mount expires; the harness never refreshes a supposedly warm sample silently.

Summaries report count, mean, min/max, p50 and p95. Percentiles are nearest rank,
`ceil(percentile × count) - 1` in sorted zero-based samples. Mount statistics
are separate for each readiness category and lane. A default invocation has only
one Reify startup sample. Small groups cannot establish robust tails, and p95
is the maximum for groups of fewer than twenty samples. Warm samples from the
same trial share a connection and mount, and are not independent mount runs.
JSON preserves trial order, per-trial samples, package version, OS/architecture,
logical CPU count, debug assertions, Chromium version, available Linux load
averages, and fixture/harness/lockfile hashes. Keep the command, host details and
binary hash with a published result:

```sh
rustc --version
cargo --version
sha256sum ./target/release/reify
```

Use release builds and an otherwise quiet machine. Unset `RUST_LOG` to use the
default warning filter; verbose logging can change measured costs. Collect at
least five independent release experiments after competing builds stop, retain
the per-readiness counts, and inspect the ranges before publishing performance
numbers. Profile a separate run
before attributing any difference to a subsystem; the benchmark itself does not
prove a latency bottleneck or a causal performance gain.

## Sprint #2 verified release run

The release measurements from this section onward are historical. Their original
catalog format predates version 2. Where a run reused the Reify pool, its combined
cold statistic can include different readiness states. The values below remain
unchanged and do not constitute corrected version 2 evidence.

On November 27, 2026 at 16:15:49 UTC, a Linux x86-64 host with 16 logical CPUs
(Intel Core i7-13620H), kernel 7.3.4-arch1-1, and the powersave governor ran the
command above against HeadlessChrome/156.0.8078.4. Rust and Cargo were 1.99.1.
`cargo build --release -p reify-cli --offline` succeeded, and the actual binary
compiler invocation confirmed `opt-level=3`, `lto=fat`, `codegen-units=1`,
`panic=abort`, and `strip=symbols`. The resulting executable was 22,376,032 bytes.
Engine sources were at `8bc7a26`; this verification iteration changes tests and
documentation. Builds and test gates finished before measurement.

The measured command was:

```sh
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --iterations 5 --warm-calls 20 --pace-ms 100 \
  --format json --output-dir /tmp/reify-sprint2-iteration5-bench
```

Five alternating trials used twenty timed calls per side per trial, 100 ms
pacing, and the CLI's default 30-second per-operation timeout. Telemetry was
disabled. The JSON and Markdown reports describe the same run.

| Metric | Reify HTTP MCP | Scripted Chromium / DOM constraints |
| --- | ---: | ---: |
| Cold p50 (ms) | 1602.764 | 93.640 |
| Cold min–max (ms) | 1598.173–1607.091 | 88.875–97.948 |
| Warm p50 / p95 (ms), 100 calls per side | 0.804 / 0.959 | 3.331 / 3.877 |
| Warm min–max (ms) | 0.513–1.132 | 2.430–6.200 |
| Per-trial warm p50 range (ms) | 0.761–0.843 | 3.122–3.409 |
| Discovery context tokens, every trial | 866 | 536 |
| Input classification, each 20-case evaluation | 18/20 (90%) | 20/20 (100%) |

These are descriptive observations of the distinct tasks and representations
defined above. Cold mount includes live discovery and compilation; browser cold
readiness does not compile an MCP server. The five repeated schema evaluations
cover twenty unique labelled cases, not one hundred independent cases. Reify
false accepts the empty query and the unsupported category; it has no false
rejects here. The DOM baseline reads those two constraints from the form.
The MCP context includes both the current bootstrap tool and the synthesized
search tool. Its measured 866 tokens exceed the DOM context's 536 tokens in
this run. Context counts describe the retained representations, not complete
agent token usage.

The run completed **200 timed calls, 10 warmups, 25 discovery API calls, and ten
HTML navigations**, with zero errors. All timed results were checked in full and
had exactly one upstream call. Both sides returned matching query/result hashes.
Independent Python `tiktoken` 0.14.0, `blake3` 1.0.11, and `jsonschema` 4.26.0
checks reproduced context counts and hashes, raw lockfile identity, nearest-rank
statistics, each input classification, confusion counts, exact expected result
hashes/byte lengths, and work totals. Fixture/harness digests matched the checked
source. The SHA-256 of the executable and a framed digest of all tracked source
files matched before/after measurement. The JSON report also matched stdout
byte-for-byte. All 710 workspace tests passed (18 existing opt-in tests ignored),
along with warning-denied all-target Clippy, formatting, production panic guards,
and the opt-in real-browser command test, before this release measurement.

One-minute load averages were 2.70 at start and 2.74 at end amid normal desktop
activity. There was no per-stage CPU or allocation profile. This observation
does not establish a causal speedup, a general browser-agent cost reduction, or
a global ranking. The exact command, evidence format and boundaries above are
the reproducible interface; expect host/browser/load variation.

The measured executable SHA-256 was
`e14af496454bc1f7ed4b672285a04b803f078d67434790f0fb1a200f71ba8302`.
The fixture BLAKE3 was
`8893bcc490c84271c09013efb6cb35b1a3473e78eee0b3f9e38f9c00120d6924`.
The harness BLAKE3 was
`d66ef90d18cabfb3d9227f1f8f5946a1afc86705cceaa8373ce015acbdae3d34`;
the raw `Cargo.lock` BLAKE3 was
`d9608f46ad69f41980c65fdee7cb1bc12d20551d5b444ff93236fd05c6c6a69d`.
Local raw evidence is in `/tmp/reify-sprint2-iteration5-bench/`, with independent
audit output in `/tmp/reify-sprint2-iteration5-benchmark-verification.json`.
These are local verification artifacts; rerun the command to generate your own.

## Verification

Normal workspace tests exercise argument bounds, failure behavior, exact work
checks, schema classification, tokenizer inputs, statistics, HTTP response
validation, cancellation, and file preservation without requiring Chromium.
The opt-in public-command test uses real Chromium, both run orders, full output
hash equality, and JSON/Markdown evidence from the same run:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p reify-cli --test bench \
  real_chromium_benchmark_checks_both_sides_and_same_run_reports \
  -- --ignored --exact --nocapture
```

Sprint #2's November 27, 2026 verification also exercised the actual native
packages with `scripts/verify-bindings.sh`: 14 shared Rust binding tests, 11
Python tests against the installed abi3 wheel, the same 11 tests after rebuilding
and reinstalling its source archive with Cargo offline, generated declaration
stability, strict TypeScript checking, and 10 tests against a packed and
installed Node addon. The Python and Node builds used the development profile;
the CLI benchmark used the optimized release profile above. CPython 3.14.10 and
Node 24.12.0 passed on Linux x86-64, as did all 10 addon tests on Node 20.20.2.
The worker lifecycle test now registers message and exit listeners together;
an observed same-turn exit previously left the test waiting indefinitely. Both
worker tests have deadlines, and the repaired worker test passed 30 consecutive
isolated runs before the complete packaging verification passed.

Digest conventions are explicit. Context and `cargo_lock_blake3` hashes cover
raw bytes. `fixture_blake3` covers HTML, labelled-case JSON, and fixture Rust
source, in that order; `harness_blake3` covers the benchmark's mod.rs, browser.rs,
and report.rs. Composite digests prefix each file with its UTF-8 byte length as
an eight-byte little-endian integer. These identify the harness and fixture;
they are not substitutes for hashing the complete executable.

## Earlier local verification run — 2026-11-28

After the workflow-schema resource, compact bootstrap, input-validation,
repetitive-result, prepared-binding and request-lookup changes, the optimized
binary completed the five-trial command below against local Chromium. Chromium
was selected explicitly with `REIFY_CHROMIUM_PATH`; the bridge token, log and
telemetry variables were unset. The report began at
`2026-11-28T00:57:16.937055549Z` on Linux x86-64 with 16 logical CPUs and Chrome
156.0.8078.4.

```sh
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  REIFY_CHROMIUM_PATH=/home/qvost/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome \
  ./target/release/reify bench --iterations 5 --warm-calls 20 --pace-ms 100 \
  --format json --output-dir /tmp/reify-opt-bench
```

| Metric | Reify HTTP MCP | Chromium form / DOM constraints |
| --- | ---: | ---: |
| Cold p50 / p95 (ms) | 1825.071 / 2071.037 | 316.640 / 331.737 |
| Cold min–max (ms) | 1820.540–2071.037 | 310.958–331.737 |
| Warm p50 / p95 (ms), 100 calls | 0.790 / 1.044 | 3.503 / 4.511 |
| Warm min–max (ms) | 0.537–1.120 | 2.504–8.586 |
| Discovery context tokens | 269 | 536 |
| Input classification | 100/100 (100%) | 100/100 (100%) |
| Checked timed / warmup calls | 100 / 5 | 100 / 5 |
| Discovery API calls | 15 | 10 |
| Errors | 0 | 0 |

Each schema score repeats the same 20 labelled inputs across five trials; it is
100 classifications, not 100 unique cases. The cold operations measure different
work and do not support a cold speed comparison. Warm timing includes a full
verified result and one upstream call, with 100 ms pacing outside the timing
boundary. Individual trials, raw samples, contexts and work counters are in
`/tmp/reify-opt-bench/report.json` and `report.md`; these local artifacts are
not checked in.

The SHA-256 of the exact measured `target/release/reify` executable was
`131a9c85f600a0b4fcfc454cefd486ce904520cfc61b18caa110878af44508c5`. This new
working-tree measurement does not replace the historical Sprint #2 result above
or establish a causal improvement beyond this controlled fixture.

## Sprint #3 multi-app & catalog release run — 2026-11-28

After adding goal-directed parameter pruning (`keep_parameter`) and the
`--suite multi-app` end-to-end harness, the Fat-LTO release binary
(`target/release/reify`, SHA-256
`3a4be58e4144afdabf4196f1658fdb19f9f8d162882c117d32fdfa11de3dfe15`) completed both
release suites cleanly on Linux x86-64 (16 logical CPUs, `HeadlessChrome/156.0.8078.4`):

```sh
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --iterations 5 --warm-calls 20 --pace-ms 100 \
  --format json --output-dir /tmp/reify-s3-catalog

env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite multi-app --iterations 3 --warm-calls 10 \
  --pace-ms 100 --format json --output-dir /tmp/reify-s3-multiapp
```

### `catalog-v1` (5 trials × 20 calls = 100 timed calls per side)

| Metric | Reify HTTP MCP | Chromium form / DOM constraints |
| --- | ---: | ---: |
| Cold p50 / p95 (ms) | 1592.339 / 1743.057 | 82.992 / 91.965 |
| Warm p50 / p95 (ms) | 0.627 / 0.840 | 2.475 / 3.062 |
| Warm min–max (ms) | 0.414–0.874 | 1.936–3.460 |
| Discovery context tokens (`cl100k_base`) | 269 | 536 |
| Input classification | 100/100 (100%) | 100/100 (100%) |
| Errors | 0 | 0 |

### `multi-app-v1` (3 alternating trials × 10 warm tasks per fixture = 120 timed tasks per side)

| Fixture | Output match | Complete (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` | true | true / true | 2589 (647 disc + 1942 post) | 79177 (39632 disc + 39545 post) | 3.599 / 5.062 | 12.378 / 16.949 |
| `tracker-v1` | true | true / true | 1470 (1419 disc + 51 post) | 170 (115 disc + 55 post) | 0.930 / 1.374 | 2.786 / 3.870 |
| `booking-v1` | true | true / true | 823 (721 disc + 102 post) | 342 (234 disc + 108 post) | 1.384 / 2.255 | 3.956 / 4.533 |
| `docs-v1` | true | true / true | 668 (377 disc + 291 post) | 686 (376 disc + 310 post) | 1.554 / 2.083 | 1.015 / 1.415 |

On `shop-v1`, Reify compacts the 96-review response array automatically before returning MCP content while verifying normalized output hash equality against Chromium's full extraction (which renders all uncompacted results into DOM and returns raw JSON). All four fixtures achieved 100% task completion and 100% output hash equality across every timed sample with zero errors.

## Sprint #4 multi-app & catalog release run, 2026-11-28

The release binary at merged Sprint #4 commit `bf7ddc3` completed both suites on
Linux x86-64 with 16 logical CPUs and `HeadlessChrome/156.0.8078.4`. Both suites
used 100 ms pacing outside timing and completed with zero errors. The run
configurations were:

```sh
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --iterations 5 --warm-calls 20 --pace-ms 100 \
  --format json --output-dir /tmp/reify-merged-catalog

env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite multi-app --iterations 3 --warm-calls 10 \
  --pace-ms 100 --format json --output-dir /tmp/reify-merged-multiapp
```

### `catalog-v1` (5 trials × 20 calls = 100 timed calls per side)

| Metric | Reify HTTP MCP | Chromium form / DOM constraints |
| --- | ---: | ---: |
| Cold p50 / p95 (ms) | 1595.617 / 1600.572 | 90.782 / 100.342 |
| Warm p50 / p95 (ms) | 0.710 / 0.889 | 2.905 / 3.424 |
| Discovery context tokens (`cl100k_base`) | 269 | 536 |
| Input classification | 100.0% (100/100) | 100.0% (100/100) |
| Errors | 0 | 0 |

Each schema score repeats the same 20 labelled inputs across five trials. These
are 100 classifications, not 100 unique cases. Cold operations still measure
different work and do not support a cold speed comparison.

### `multi-app-v1` (3 alternating trials × 10 warm tasks per fixture = 120 timed tasks per side)

| Fixture | Output match | Complete (Reify / DOM) | Round trips (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` | true | true / true | 3 / 3 | 2780 (838 disc + 1942 post) | 79177 (39632 disc + 39545 post) | 3.766 / 5.066 | 13.550 / 16.803 |
| `tracker-v1` | true | true / true | 2 / 2 | 800 (749 disc + 51 post) | 170 (115 disc + 55 post) | 1.182 / 1.451 | 3.080 / 4.083 |
| `booking-v1` | true | true / true | 1 / 3 | 1118 (1065 disc + 53 post) | 342 (234 disc + 108 post) | 0.956 / 1.252 | 4.460 / 5.463 |
| `docs-v1` | true | true / true | 1 / 3 | 742 (432 disc + 310 post) | 686 (376 disc + 310 post) | 1.084 / 1.290 | 1.355 / 1.746 |

All four fixtures completed every timed task with matching normalized output
hashes. Round trips count Reify tool calls versus scripted Chromium task steps,
not upstream request counts. The auto-synthesized booking workflow makes three
upstream requests within one tool call. The static-document `inspect_page` tool
returns Markdown, links, and contact points from one fetch. GraphQL discovery
deduplicates observed operations against introspection-generated candidates.

Reify token totals combine compact `tools/list` discovery context (`disc`) and
post-call MCP content (`post`). The DOM side combines rendered body HTML with
script/style nodes removed and raw returned JSON/extraction output. `shop-v1`
uses the same bounded repetitive-array compaction and normalized equality checks
described above. These representations convey different information; counts are
not complete agent token bills.

Warm timings cover task execution after discovery. Performance of the opt-in
warm standby Chromium pool is outside these measurements. Enable it with
`reify serve --warm-browser`. The catalog timing boundaries and multi-app scope
notes above still apply. These controlled loopback fixtures make no external
internet or LLM calls and do not establish a global ranking or a general website
speedup.

The raw samples, contexts, hashes, work counters, and same-run Markdown reports
are in `/tmp/reify-merged-catalog/` and `/tmp/reify-merged-multiapp/`. These are
local verification artifacts, not checked-in evidence. Use new output directories
when reproducing the runs. The historical measurements above remain separate
observations; differences alone do not establish a causal performance gain.

## Full-workspace audited release run (adaptive settle, token compaction & corpus-v1), 2026-11-28

After landing adaptive 200 ms network-quiet settle + warm-pool benchmark reuse
(`3213bb2`), wire schema & nested payload compaction (`32f9f5f`), per-call
`_select` field projection (`a7cdc53`), passive OpenAPI discovery (`b0afac1`),
local profile persistence (`b3a058b`), the `corpus-v1` suite (`adbdbcb`), deep
SPA excitation (`c3a9cb2`), and the 24-finding full-workspace audit (`d55916f`),
all three Chromium release suites passed on Linux x86-64 (16 logical CPUs,
`HeadlessChrome/156.0.8078.4`, 100 ms pacing outside timing, 0 errors):

### `catalog-v1` (5 trials × 20 calls = 100 timed calls per side)

| Metric | Reify HTTP MCP | Chromium form / DOM constraints |
| --- | ---: | ---: |
| Cold p50 / p95 (ms) | 455.153 / 499.237 | 88.647 / 91.174 |
| Cold min–max (ms) | 451.587–499.237 | 85.964–91.174 |
| Warm p50 / p95 (ms) | 0.674 / 0.762 | 2.355 / 2.836 |
| Discovery context tokens (`cl100k_base`) | 224 | 536 |
| Input classification | 100.0% (100/100) | 100.0% (100/100) |
| Errors | 0 | 0 |

### `multi-app-v1` (3 alternating trials × 10 warm tasks per fixture = 120 timed tasks per side)

| Fixture | Output match | Complete (Reify / DOM) | Round trips (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` | true | true / true | 3 / 3 | 1797 (709 disc + 1088 post) | 79177 (39632 disc + 39545 post) | 3.135 / 4.359 | 12.275 / 15.193 |
| `tracker-v1` | true | true / true | 2 / 2 | 684 (633 disc + 51 post) | 170 (115 disc + 55 post) | 0.968 / 1.143 | 2.530 / 3.559 |
| `booking-v1` | true | true / true | 1 / 3 | 973 (920 disc + 53 post) | 342 (234 disc + 108 post) | 0.889 / 1.128 | 3.510 / 4.560 |
| `docs-v1` | true | true / true | 1 / 3 | 586 (276 disc + 310 post) | 686 (376 disc + 310 post) | 0.671 / 0.832 | 0.850 / 1.103 |

### `corpus-v1` (`--suite corpus`, 3 alternating trials × 10 warm calls per fixture)

| Fixture | Complete (Reify / DOM) | Output parity | Reify warm p50 / p95 (ms) | Chromium warm p50 / p95 (ms) | Discovery tokens (Reify / DOM) |
| --- | :---: | :---: | ---: | ---: | ---: |
| `ssr-hydration-v1` | true / true | true | 1.053 / 1.221 | 2.619 / 3.008 | 217 / 187 |
| `auth-csrf-v1` | true / true | true | 0.862 / 1.116 | 2.768 / 3.493 | 347 / 68 |
| `drift-heal-v1` | true / true | true | 0.547 / 0.710 | 2.701 / 3.260 | 207 / 39 |
| `stream-sse-v1` | true / true | true | 0.575 / 0.744 | 1.804 / 2.177 | 216 / 56 |

- All three suites used the audited release binary built on `d25d7c4` (`d55916f` code + tests) with `REIFY_BRIDGE_TOKEN`, `RUST_LOG`, and `OTEL_EXPORTER_OTLP_ENDPOINT` unset; raw JSON/Markdown evidence is in `/tmp/reify-audit-{catalog,multiapp,corpus}/`.
- Both `catalog-v1` and `multi-app-v1` reuse the serialized warm browser pool across Reify discovery trials (`warm_browser_pool_reuse: true`, fresh incognito context per probe, pool launch included in Trial 1); cold operations still perform different work than scripted Chromium readiness and do not imply a cold speed ratio.
- `corpus-v1` verifies equal outputs across Next.js-style `__NEXT_DATA__` + cursor pagination, cookie/CSRF session handling without discovery leaks, real `404` -> passive `SelfHealingCoordinator` recovery to `/api/current` + retry parity, and `text/event-stream` delivery.

## Hardened release run (extraction, discovery & OpenAPI/Next.js/path fixes), 2026-11-29

After landing open-shadow HTML extraction, safe custom search controls, operational metadata pruning, required OpenAPI array non-emptiness (`minItems: 1`), root numeric version prefix preservation (`/3/search.html`), Next.js `/_next/data/` + `__N_SSG`/`__N_SSP` prefetch filtering, and `docs-v1` untrusted-content delimiter unwrapping (`ee6472e`), the Fat-LTO release binary (`target/release/reify`, SHA-256 `9dcd4c21b2c2db68bf4ac56d4205671c018c0a07a5831bc877c5da586b6cea6f`) completed all three Chromium suites on Linux x86-64 (16 logical CPUs, `HeadlessChrome/156.0.8078.4`, 5 alternating trials × 20 warm calls per trial, 100 ms pacing outside timing, 0 errors):

```sh
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite catalog --format json --output-dir /tmp/reify-final-catalog
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite multi-app --format json --output-dir /tmp/reify-final-multiapp
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite corpus --format json --output-dir /tmp/reify-final-corpus
```

### `catalog-v1` (`2026-11-29T06:36:45Z`, 5 trials × 20 calls = 100 timed calls per side)

| Metric | Reify HTTP MCP | Chromium form / DOM constraints |
| --- | ---: | ---: |
| Cold p50 / p95 (ms) | 462.657 / 515.279 | 82.994 / 86.418 |
| Cold min–max (ms) | 458.903–515.279 | 78.126–86.418 |
| Warm p50 / p95 (ms) | 0.763 / 0.966 | 2.842 / 3.486 |
| Warm min–max (ms) | 0.511–1.060 | 2.214–3.640 |
| Discovery context tokens (`cl100k_base`) | 224 | 536 |
| Input classification | 100.0% (100/100) | 100.0% (100/100) |
| Errors | 0 | 0 |

### `multi-app-v1` (`2026-11-29T06:37:09Z`, 5 alternating trials × 20 warm tasks per fixture = 400 tasks per side)

| Fixture | Output match | Complete (Reify / DOM) | Round trips (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` | true | true / true | 3 / 3 | 1797 (709 disc + 1088 post) | 79177 (39632 disc + 39545 post) | 3.803 / 5.022 | 12.828 / 15.784 |
| `tracker-v1` | true | true / true | 2 / 2 | 684 (633 disc + 51 post) | 170 (115 disc + 55 post) | 1.200 / 1.652 | 3.042 / 4.188 |
| `booking-v1` | true | true / true | 1 / 3 | 973 (920 disc + 53 post) | 342 (234 disc + 108 post) | 1.116 / 1.456 | 4.212 / 5.534 |
| `docs-v1` | true | true / true | 1 / 3 | 603 (276 disc + 327 post) | 686 (376 disc + 310 post) | 1.036 / 1.330 | 1.268 / 1.697 |

### `corpus-v1` (`2026-11-29T06:41:02Z`, 5 alternating trials × 20 warm calls per fixture = 400 calls per side)

| Fixture | Complete (Reify / DOM) | Output parity | Reify warm p50 / p95 (ms) | Chromium warm p50 / p95 (ms) | Discovery tokens (Reify / DOM) |
| --- | :---: | :---: | ---: | ---: | ---: |
| `ssr-hydration-v1` | true / true | true | 1.242 / 1.534 | 3.559 / 4.339 | 217 / 187 |
| `auth-csrf-v1` | true / true | true | 1.186 / 1.499 | 3.373 / 4.366 | 347 / 68 |
| `drift-heal-v1` | true / true | true | 0.700 / 0.871 | 3.509 / 4.234 | 223 / 39 |
| `stream-sse-v1` | true / true | true | 0.837 / 1.102 | 2.451 / 3.001 | 216 / 56 |

- Digests (`ee6472e`): `cargo_lock_blake3` `64c3360f736716e0e54d85ae04f828198ae5769bfb22fc5df92ec2aad25e3390`; `catalog-v1` fixture `8893bcc490c84271c09013efb6cb35b1a3473e78eee0b3f9e38f9c00120d6924` / harness `e7f02eed6c7d5ea93a352f3c1a05a3bac92359917bd5f04e7695369405fc3398`; `multi-app-v1` fixture `d009204e425d1351d67450bea95d06eb8ac23c901e18cd6562df33e1bbc9f016` / harness `9fcbf196d9aa9cb0651fae65b9f2923d4ed8ce111499e3ddfc6725db21ec30fc`; `corpus-v1` fixture `9a9612f2b69e6085faa5da534714cff94944bbc09d80d71f055f6b67b2bf0ecd` / harness `0b8b73fe2c8e545878b4f2613ce48459476a744541e0a54f77a32bc2223813f6`.
- Live 25-site smoke gauntlet against `target/release/reify` (`reify serve --warm-browser`): `24/25` mounted (`graphql_countries` blocked upstream by Stellate HTTP 400 rate limit during discovery), `22/25` returned `isError: false` under synthetic harness inputs (`pypi` received its upstream bot-challenge HTML unchanged without bypass), and `24/25` succeeded when calling `pokeapi` (`pokemon_id="pikachu"`) and `httpbin` (`status=200`) with domain-valid arguments (`python_docs` cleanly generated `search_3_html`, `react_dev` fell back cleanly to `read_document` with `8213` chars, `crates_io` omitted operational telemetry noise, and `arxiv`, `open_library`, `pkg_go_dev`, `rubygems`, `swagger_petstore` synthesized working typed search/API tools).

## Wave 2 verified release, 2026-11-29

Measured source `be95b66598250038d15c6a7d6146c7a9913ec6b8` contains all three Wave 2
tips:

- `2f5bb32b6b3fc07c9230c60e19b68f44031ebaed`
- `e4867839ae733bbf3132284ed6e6ce4adcd46dee`
- `a27ed767f0e9fdd2b5f6e20a3c28cc08c33d1216`

The offline Fat-LTO build used optimization level 3, one codegen unit,
`panic=abort`, and stripped symbols. The built executable and installed
`/home/qvost/.cargo/bin/reify` both have SHA-256
`dca1880d478447d0ab2c748dac3ffb712f2f2e99f216279984b0273a22832402`.
Installed `doctor --json` exited 0. Its two warnings concern optional community
profile storage and the unset bridge token.

Formatting, warning-denied workspace/all-target Clippy, offline workspace tests,
and native binding verification all exited 0 before measurement. Workspace tests
reported 1092 passed, 0 failed, and 22 ignored.
The binding verifier passed 22 shared Rust tests, 14 installed-wheel Python tests,
14 offline source-rebuild Python tests, and 14 packed-addon Node tests on Node
24.12.0 and CPython 3.14.10. Generated declarations matched and strict TypeScript
checks passed. The two actual-Chromium benchmark regressions and the separate
renderer hydration/origin/credential/mutation regression passed. Sol approved the
behavior diff and the test isolation follow-up in four rounds with `gpt-6.1-sol`;
model effort and usage were not exposed. No blocker or should finding remains open.

The first workspace check after documentation commit
`feba6af53d0f0119d6e7c1392e0c071e3e0c4655` exposed a doctor test that assumed
host port 8080 was free. Test-only commit
`007baeca38db573286828463575541922de94ed3` selects an ephemeral port for that
fixture. All 13 doctor tests then passed with port 8080 deliberately occupied,
including the separate occupied-port warning test. The measured production
source, release executable, and benchmark harness did not change.

All three suites used `Chrome/156.0.8078.4` on Linux x86-64 with 16
logical CPUs. Each used five alternating trials, twenty warm tasks per trial,
and 100 ms pacing outside timing. The three environment variables below were
unset. All suite exits were 0, all 900 timed task pairs had identical normalized
outputs, and there were zero unexpected errors. The drift fixture's deliberate
404 is a verified recovery event.

```sh
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite catalog --iterations 5 --warm-calls 20 \
  --pace-ms 100 --format json --output-dir /tmp/reify-v2-bench-catalog
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite multi-app --iterations 5 --warm-calls 20 \
  --pace-ms 100 --format json --output-dir /tmp/reify-v2-bench-multiapp
env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
  ./target/release/reify bench --suite corpus --iterations 5 --warm-calls 20 \
  --pace-ms 100 --format json --output-dir /tmp/reify-v2-bench-corpus
```

### Catalog

Started `2026-11-29T17:13:02.561183552+00:00`. There were 100 timed calls per
side. Each repeated input classification uses the same twenty unique cases.

| Metric | Reify HTTP MCP | Scripted Chromium and DOM constraints |
| --- | ---: | ---: |
| Cold p50 / p95 (ms) | 483.373 / 759.521 | 245.284 / 247.216 |
| Cold min to max (ms) | 481.491 to 759.521 | 213.671 to 247.216 |
| Warm p50 / p95 (ms) | 0.402 / 0.583 | 2.244 / 2.850 |
| Warm min to max (ms) | 0.308 to 0.710 | 1.622 to 7.542 |
| Discovery context tokens, p50 | 224 | 536 |
| Input classification | 100.0% (100/100) | 100.0% (100/100) |
| Errors | 0 | 0 |

### Multi-app

Started `2026-11-29T17:13:27.563105143+00:00`. Each fixture completed 100 timed tasks per
side. Token totals combine discovery and post-call content.

| Fixture | Output match | Complete (Reify / DOM) | Round trips (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` | true | true / true | 3 / 3 | 1807 | 79177 | 2.256 / 3.060 | 7.257 / 9.131 |
| `tracker-v1` | true | true / true | 2 / 2 | 684 | 170 | 0.662 / 0.875 | 2.011 / 2.646 |
| `booking-v1` | true | true / true | 1 / 3 | 996 | 342 | 0.761 / 1.496 | 2.998 / 7.004 |
| `docs-v1` | true | true / true | 1 / 3 | 678 | 762 | 0.553 / 0.738 | 0.755 / 1.004 |

### Corpus

Started `2026-11-29T17:17:23.301436383+00:00`. Each fixture completed 100 timed calls per
side. Discovery contained no captured credentials. Cookie/CSRF propagation,
404 healing and retry parity, and all three SSE events passed.

| Fixture | Output match | Complete (Reify / DOM) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) | Discovery tokens (Reify / DOM) |
| --- | :---: | :---: | ---: | ---: | ---: |
| `ssr-hydration-v1` | true | true / true | 0.698 / 0.904 | 1.944 / 2.472 | 217 / 187 |
| `auth-csrf-v1` | true | true / true | 0.672 / 0.875 | 2.145 / 2.750 | 347 / 68 |
| `drift-heal-v1` | true | true / true | 0.414 / 0.534 | 2.029 / 2.699 | 223 / 39 |
| `stream-sse-v1` | true | true / true | 0.458 / 0.603 | 1.486 / 1.877 | 216 / 56 |

### Warm latency ranges

| Fixture | Reify min to max (ms) | Chromium min to max (ms) |
| --- | ---: | ---: |
| `shop-v1` | 1.672 to 3.593 | 5.565 to 12.787 |
| `tracker-v1` | 0.471 to 1.154 | 1.337 to 4.820 |
| `booking-v1` | 0.493 to 2.191 | 2.192 to 10.551 |
| `docs-v1` | 0.450 to 0.872 | 0.485 to 1.565 |
| `ssr-hydration-v1` | 0.466 to 1.134 | 1.560 to 3.069 |
| `auth-csrf-v1` | 0.474 to 1.089 | 1.532 to 6.131 |
| `drift-heal-v1` | 0.271 to 0.733 | 1.370 to 5.102 |
| `stream-sse-v1` | 0.299 to 0.657 | 0.999 to 2.038 |

Catalog cold discovery recorded exactly two Reify page fetches, one SSR
admission and one browser observation, versus one browser-baseline page fetch.
Warm catalog calls each returned all twelve records and exactly one successful
upstream call. Multi-app document equality preserves Markdown link destinations;
only each isolated fixture's temporary origin is canonicalized.

A separate, unreported diagnostic ran two trials with twenty warm calls and the
same 100 ms pacing. It exited 0. Sampling recorded 4.17 process CPU seconds
across 10.376 wall seconds. This whole-run profile includes
pacing and browser startup, so it does not isolate a warm-call bottleneck.
The cold path includes the source-defined network-quiet observation window.
These are descriptive fixture timings, without a causal or general website
speedup claim. Desktop applications remained running. One-minute load averages
at each suite's start and end were:

- `catalog`: 1.06 to 1.03.
- `multi-app`: 1.03 to 1.79.
- `corpus`: 1.79 to 2.31.

### Identity and independent checks

Raw `Cargo.lock` SHA-256 is `44f35ac785b57e2e4104a051a2003ba55d10e9a8085ecb561b6b24126299e5d2` and BLAKE3 is
`64c3360f736716e0e54d85ae04f828198ae5769bfb22fc5df92ec2aad25e3390`.

- `catalog-v1` fixture BLAKE3 `8893bcc490c84271c09013efb6cb35b1a3473e78eee0b3f9e38f9c00120d6924`. Harness BLAKE3 `46d4798d6666540d58b4e226efef8fa2f141358ef4697809dade926a13cbdd20`. JSON report SHA-256 `8d8480dd3c4677357550d6d22260b49a1cb4b76a40da2f8fe699ab4081052b87`.
- `multi-app-v1` fixture BLAKE3 `5022b118abeb7aca2246256ddb201197cad6eb963f7117699fc8fa17fe748baf`. Harness BLAKE3 `4933ebe51f531e76fa8e1bb30909ac48508e73146b6c712df104f6e697491ff2`. JSON report SHA-256 `4c57f5548f95bacb6f363aea3811a456632a0cafc37a546716dc3ad3e1ef081d`.
- `corpus-v1` fixture BLAKE3 `9a9612f2b69e6085faa5da534714cff94944bbc09d80d71f055f6b67b2bf0ecd`. Harness BLAKE3 `3d33073178448b867270a36b67f54348292fc77bca195c35d5f03caf33995ab2`. JSON report SHA-256 `95df9200bda41ad04a06eea0b25167f3da8f950d31809154137bee006ad377d6`.

The independent audit reproduced nearest-rank statistics, complete catalog result
hashes and byte lengths, context token counts/hashes, every schema decision,
fixture/harness/lockfile digests, raw work counters, and all paired output hashes.
JSON files matched stdout byte for byte. Raw JSON and same-run Markdown are in
`/tmp/reify-v2-bench-{catalog,multiapp,corpus}/`. Audit, build, gate, profile,
review and live evidence are local artifacts under `target/wave2-validation/`.

### Historical live outcomes (earlier release)

The supplied 25-site gauntlet ran on `a5e0611aba6ffa3fb38ec52d8c9d6365e6a3b9ee`, executable SHA-256
`2cbcde3957c75f736e6425af7a3f194fb776ed5505f0a927a8a0195db73eeb4f`. It mounted 24/25 sites and
21/25 calls reported `isError: false`. One of those was PyPI's
interstitial, which was not a successful package search. This exposed the inline
challenge detector gap fixed in the measured source above.

Focused checks on the final installed executable passed 6/10 assertions.
Hugging Face returned model records for `search="rust"`; PokeAPI returned
`pikachu` with ID 25; httpbin accepted `status=200` and returned JSON headers;
React returned documentation. Python generated `search_3_html`; its default
call returned the static search shell. PyPI now returned explicit browser
verification/bridge guidance with `isError: true`. No CAPTCHA or challenge bypass
was attempted.

The final live checks were not all clean:

- Countries discovery failed. A direct ordinary query returned Cloudflare 403,
  `browser_signature_banned`, `retryable: false`. No further attempt was made.
- Petstore's `status="available"` response contained 93 pets, with two missing
  the published schema's required `name`. Reify correctly rejected it. The
  separate inventory call returned an upstream error.
- Open Library's original gauntlet search returned results. Its later final-binary
  mount exposed document fallback tools instead of the requested `search_json`.
- Python search with `REIFY_RENDER_SEARCH=1` still returned the static shell.
  Direct rendering reached the four-second deadline. The local renderer security
  regression passed; the live hydration check did not.

The push was withheld at that stage because those live checks did not all pass. The final hardening release results follow.


## Final hardening release

Measured on 2026-11-30 from source commit `e243e52d0cacbf14945febed34a02b401b8360e3` on Linux x86-64 with 16 logical CPUs and Chrome/156.0.8078.4. The `24,216,304`-byte release uses Fat LTO, optimization level 3, one codegen unit, abort-on-panic, and stripped symbols. Its SHA-256 is `08444f1d739ce4570f58a1e447d5cef940c58edc240534c98f2c198a7836396f`; the installed `/home/qvost/.cargo/bin/reify` had the same digest. `reify doctor --json` exited 0. Raw Cargo.lock SHA-256 is `cc824f9881426e430e0f500a4a67fcec5684ef0cf6e682df05e61aa234e921f9`.

Each suite used five alternating trials, twenty warm tasks per trial, and 100 ms pacing outside timed calls. All exited 0 with zero unexpected errors and 100% output parity across 900 checked pairs. The independent audit matched each JSON report byte-for-byte with stdout and checked fixture, harness, and lock digests.

| Suite | Checked pairs | Errors | Parity | Report SHA-256 | Fixture BLAKE3 | Harness BLAKE3 |
| --- | ---: | ---: | ---: | --- | --- | --- |
| `catalog-v1` | 100 | 0 | 100% | `f3718e184fc8a97102a6bd5851833fb0b8488d05c541e26243eb4af7ec5bde7a` | `8893bcc490c84271c09013efb6cb35b1a3473e78eee0b3f9e38f9c00120d6924` | `46d4798d6666540d58b4e226efef8fa2f141358ef4697809dade926a13cbdd20` |
| `multi-app-v1` | 400 | 0 | 100% | `12eae49e404e9c1cb2ffbca187cff72c9af94449485baf89ead499d2519a372b` | `5022b118abeb7aca2246256ddb201197cad6eb963f7117699fc8fa17fe748baf` | `4933ebe51f531e76fa8e1bb30909ac48508e73146b6c712df104f6e697491ff2` |
| `corpus-v1` | 400 | 0 | 100% | `a6ebec526fd6a75949e4236ebe6d480b3cc0157ae7d772b2f59fdd3ea7b531f8` | `9a9612f2b69e6085faa5da534714cff94944bbc09d80d71f055f6b67b2bf0ecd` | `3d33073178448b867270a36b67f54348292fc77bca195c35d5f03caf33995ab2` |

Raw Cargo.lock BLAKE3: `7cdbc715744ea5d8650818afe7468209815776ae167cdaddb2040539a920c069`. Reports and artifacts are in `/tmp/reify-overnight-bench-catalog/`, `/tmp/reify-overnight-bench-multiapp/`, and `/tmp/reify-overnight-bench-corpus/`.

### Catalog timings

| Measure | Reify p50 / p95 (ms) | Chromium p50 / p95 (ms) |
| --- | ---: | ---: |
| Cold readiness | 481.461 / 632.368 | 172.961 / 178.743 |
| Warm calls | 0.532 / 0.785 | 2.559 / 3.146 |

Input classification accuracy was 100.0% (100/100) on both sides; errors were zero.

### Multi-app timings

| Fixture | Reify warm p50 / p95 (ms) | Chromium warm p50 / p95 (ms) | Output match |
| --- | ---: | ---: | :---: |
| `shop-v1` | 2.554 / 3.210 | 7.739 / 9.600 | true |
| `tracker-v1` | 0.907 / 1.260 | 2.658 / 3.240 | true |
| `booking-v1` | 0.797 / 1.114 | 3.679 / 4.631 | true |
| `docs-v1` | 0.836 / 1.107 | 1.329 / 1.634 | true |

### Corpus timings

| Fixture | Reify warm p50 / p95 (ms) | Chromium warm p50 / p95 (ms) | Output parity |
| --- | ---: | ---: | :---: |
| `ssr-hydration-v1` | 0.772 / 1.118 | 2.903 / 3.705 | true |
| `auth-csrf-v1` | 0.844 / 1.134 | 2.885 / 3.486 | true |
| `drift-heal-v1` | 0.516 / 0.702 | 2.780 / 3.496 | true |
| `stream-sse-v1` | 0.610 / 0.911 | 2.164 / 2.587 | true |

### Final live checks

The final installed build was verified with source commit
`e243e52d0cacbf14945febed34a02b401b8360e3` and SHA-256
`08444f1d739ce4570f58a1e447d5cef940c58edc240534c98f2c198a7836396f`. With
`REIFY_RENDER_SEARCH=1`, Python 3 search `q=rust` returned `search_3_html`
results in 2,030 characters; mount took 3.395s and the call took 2.131s. Open
Library's `search_json` returned Hobbit results in 404 characters; mount took
14.576s and the call took 0.826s. The renderer deadline regression passed with a
result after 8.5s and cancellation at 12s.

A corrected 36-site subset of the 40-URL matrix recorded 32 successful tool
calls on source commit `387a62bb15f9f896753995a24dd71ae4bde5b011`, binary
SHA-256 `684c39873746dc5f2d7fd6373688c9b4629bd6b9ae74f9ae3f2f7759a598b0ac`.
PyPI, Starlette, Uvicorn, and GraphQLZero were omitted from that subset. PyPI
returned browser-verification/bridge guidance and was not retried; Starlette and
Uvicorn had DNS failures; GraphQLZero returned HTTP 400 with an Apollo CSRF
refusal. Sphinx passed on a separate call when its observed optional query
arguments were supplied. The original Pydantic URL redirected to another origin
and remained refused; an explicit mount of the canonical `pydantic.dev` URL
returned 10,992 characters. Petstore returned 131 pets, four missing the
schema-required `name`; Reify rejected that response.

Three fresh Open Library mounts on source commit
`26c6e1bde7e6263e8c07cce65b101ae7b3a98c35` and binary SHA-256
`fe6ed0e055208decfe4933dc00a7cfb9d8e7fb6e7bf71dc06c1fb6c28c7e3f74` each
exposed `search_json` and returned Hobbit results. Mount times were 18.482s,
17.856s, and 21.875s. The final release also passed one fresh `search_json`
call. The final renderer has a bounded twelve-second total cap; its origin,
GET-only, credential stripping, and no-redirect checks are unchanged.

The initial full 40-URL pass on source commit `be7451b45b1725a2e424b3927d28403a36357b23`, binary SHA-256 `ec18322ed5543c008fefb9256d068a8a0d3b462765756abc814a77090f0d4b60`, recorded PyPI challenge guidance. No challenge or anti-bot gate was bypassed.

## v0.2 integration

These runs verified matching outputs and completed work on nine local fixtures.
A general or causal speedup claim remains inconclusive because the separate CPU
sample did not isolate the warm latency limiter. The tables report observed
latencies, without extrapolating to arbitrary websites or comparing with earlier
releases.

Measured December 4, 2026, in Asia/Kathmandu. The suite run started at
`2026-12-03T21:45:37Z`. The host was Arch Linux x86-64, kernel 7.3.4-arch1-1,
Intel Core i7-13620H, 16 logical CPUs, Rust/Cargo 1.99.1, and
HeadlessChrome/156.0.8078.4. Starting load averages were 1.60, 1.87, and 2.02.
Existing desktop processes remained running. Both sides alternated trial order;
no build, package verifier, or profiler ran during the final measurements.

### Artifact and commands

The offline Fat-LTO build used optimization level 3, one codegen unit,
abort-on-panic, and stripping. Package metadata still reports version 0.1.0.

| Artifact | Observed value |
| --- | --- |
| Code commit | `17465cffd8068e7a72bf6060ce63dc37e65b785d` |
| Release binary size | `24,365,296` bytes |
| Release and installed SHA-256 | `fe3ca04b291c2b3533e656c375221682da1f8baaead3e6645f305f6a67cb4294` |
| Cargo.lock SHA-256 | `072990cb4cacd901af84b0d209ce45b8867b02131c01f38676b38f536f7644c2` |
| Cargo.lock BLAKE3 | `f86aa609863007617d69d00d2d77d4797e462dcdb6fb1a56dead2c0fa6bc981a` |

The executable was installed at `/home/qvost/.cargo/bin/reify` and its SHA-256
matched `target/release/reify`. Its `doctor --json` exited 0.
Warnings identified optional community-profile storage that does not exist yet
and the unset bridge token. Chromium, private cache permissions, and the local
gateway port checks passed.

```sh
cargo build --release -p reify-cli --offline
for suite in catalog multi-app corpus; do
  env -u REIFY_BRIDGE_TOKEN -u RUST_LOG -u OTEL_EXPORTER_OTLP_ENDPOINT \
    /home/qvost/.cargo/bin/reify bench --suite "$suite" \
    --iterations 5 --warm-calls 20 --pace-ms 100 --format json \
    --output-dir "/home/qvost/.cache/reify-targets/v02-bench-$suite-final"
done
```

Use new output directories when repeating these commands. All three exited 0,
with five trials and twenty warm tasks per fixture on each side. The catalog,
multi-app, and corpus suites checked 100, 400, and 400 output pairs respectively.
All 900 pairs matched; benchmark errors were zero.

The independent auditor recomputed nearest-rank percentiles from raw samples,
compared stdout with retained reports, verified fixture/harness/lockfile digests,
checked full catalog result hashes and byte counts, retokenized catalog contexts,
and evaluated all held-out schema cases independently. It also checked output
hash parity, task steps, and corpus request counts. All checks passed.

### Warm timings

Each pooled column contains 100 completed tasks. Trial columns show the median
of five per-trial p50s, followed by their minimum and maximum. All values are ms.

| Fixture | Reify pooled p50 / p95 | Chromium pooled p50 / p95 | Reify trial p50 median [min, max] | Chromium trial p50 median [min, max] |
| --- | ---: | ---: | ---: | ---: |
| `catalog-v1` | 0.588 / 0.801 | 2.194 / 2.798 | 0.594 [0.522, 0.632] | 2.176 [2.087, 2.252] |
| `shop-v1` | 2.450 / 3.160 | 7.804 / 10.283 | 2.433 [2.046, 2.669] | 7.738 [7.659, 7.998] |
| `tracker-v1` | 0.926 / 1.497 | 2.210 / 3.093 | 0.915 [0.797, 0.971] | 2.207 [1.791, 2.473] |
| `booking-v1` | 0.852 / 1.151 | 3.153 / 4.084 | 0.841 [0.740, 0.971] | 3.135 [2.807, 3.599] |
| `docs-v1` | 0.791 / 1.099 | 1.176 / 1.895 | 0.748 [0.666, 0.866] | 1.184 [0.968, 1.291] |
| `ssr-hydration-v1` | 0.789 / 1.134 | 2.673 / 3.381 | 0.759 [0.734, 0.825] | 2.583 [2.314, 2.781] |
| `auth-csrf-v1` | 0.867 / 1.226 | 2.722 / 3.556 | 0.856 [0.719, 1.020] | 2.731 [2.607, 2.821] |
| `drift-heal-v1` | 0.428 / 0.622 | 1.414 / 2.089 | 0.405 [0.361, 0.480] | 1.375 [1.270, 1.784] |
| `stream-sse-v1` | 0.388 / 0.664 | 1.343 / 1.880 | 0.417 [0.318, 0.474] | 1.370 [1.219, 1.408] |

Catalog cold readiness p50 / p95 was 436.094 / 462.046 ms for Reify
and 49.413 / 52.486 ms for Chromium. These operations do different
work, so no cold ratio is inferred. OS caches were not cleared.

Catalog discovery contexts contained 256 Reify tokens and 536 Chromium tokens
in every trial. Catalog schema classification was 100/100 correct on each side,
using the same twenty held-out cases five times. These are twenty distinct cases.
The shop task's discovery plus post-call contexts were 1,839 Reify tokens and
79,177 Chromium tokens. Tracker and booking contexts were larger for Reify,
716 versus 170 and 1,028 versus 342. Token counts describe the retained contexts,
not complete agent bills.

### Work, errors, and interpretation

The catalog verified one successful upstream call for each timed task, with all
twelve records and the unique query retained. Multi-app checked exact endpoint
deltas and complete outputs. The docs browser task reads an already rendered
page while Reify fetches it; the booking task uses one Reify workflow tool for
three upstream operations. Their boundaries remain those defined above.

Corpus now checks exact endpoint deltas and non-success HTTP responses for every
timed task. SSR and auth each require two requests per side; drift and SSE each
require one. The final corpus verified 1,200 timed upstream requests with zero
HTTP errors. Its intentional initial drift 404 and recovery are outside warm
timing. Discovery leaked no fixture credentials; the stream result included all
three events and a completed result.

The first integration corpus attempt failed the new request-count check. The
browser fixture repeatedly requested the retired endpoint, received a 404, then
fetched the current endpoint on each warm task. The fix retains the recovered
endpoint after a successful fallback. A real Chromium regression and Sol round 3
passed before the final rebuild. All three suites were repeated on that build;
first-attempt timings are excluded from these tables. Historical corpus numbers
above use the earlier fixture and are not a comparable baseline.

A separate instrumented catalog run sampled the owned process tree. It observed
0.05 CPU seconds for Reify and 0.29 for Chromium over 5.167 seconds, including cold
setup and pacing outside timing. The sample did not show sustained CPU saturation
or identify the warm latency hot spot. The release configuration,
connection reuse, fresh isolated browser contexts, no-store fixture responses,
sequential execution, and pacing match the declared experiment. These observations
support the local measurements and output checks, without establishing a cause
for the latency difference or a product ranking.

### Live checks and review

The final installed build ran `--fresh --render-search` against
`https://docs.python.org/3/`, then called `search_3_html` with `q=rust`. It returned
seven result links, the completed search summary, and 2,030 characters in 7.756
seconds including discovery. A broader `q=asyncio` call exited 0 but returned only
the original Search page. An ordinary browser found 404 matching pages and
fetched a 7,571,063-byte changelog resource, larger than the renderer's 4 MiB
single-resource cap. That broad query remains unverified within the existing
rendering limits.

With `--allow-api-host hn.algolia.com`, the Hacker News profile executed the
live Algolia GET search for `rust` and returned hits in 0.762 seconds including
mounting. Fresh discovery on `hn.algolia.com` and `vite.dev` with explicit
`*.algolia.net` and `*.algolia.io` allowances returned only document tools.
Those live attempts do not verify fresh cross-origin API capture. Real Chromium
fixtures separately passed cross-origin preflight and cookie, Authorization,
CSRF, and API-key isolation checks, plus mounted-tool execution without those
page credentials. No CAPTCHA or anti-bot gate was bypassed.

The unpacked extension loaded in Chrome/156.0.8078.4 with its actual manifest CSP.
Both extension-page requests and the production background worker reached
`127.0.0.1`, `localhost`, and `[::1]` against a disposable loopback protocol fixture.
Remote endpoints and tab senders were rejected. The manifest's `connect-src http:`
allows Chromium's IPv6 handling; the background enforces the exact loopback hosts
and rejects redirects. Interactive action-popup behavior remains unverified in
headless Chrome; the Node suites cover its state and message contracts.

Standards review reported zero confirmed findings. Spec review found two binding
deadline bugs, fixed by accounting for Python executor and Node worker queue time.
The native `gpt-6.1-sol` review approved all three rounds, ending with no open
blocker or should findings. Provider, effort, and usage were not exposed. The
review also covered binding redaction and the extension CSP/IPv6 policy.

The workspace gates passed 1,142 tests, with zero failures and 26 ignored tests.
Focused Chromium checks were run separately. The installed-package verifier
passed 29 shared Rust tests, 16 Python tests against both the wheel and the source
archive rebuild, and 15 Node tests against the packed native package. Generated
declarations and strict TypeScript checks passed with Node 24.12.0 and CPython
3.14.10. Formatting, workspace Clippy with warnings denied, 26 distribution tests,
11 panic-guard tests, and 28 extension tests passed.

### Evidence

| Suite | Checked pairs | Report SHA-256 | Fixture BLAKE3 | Harness BLAKE3 |
| --- | ---: | --- | --- | --- |
| `catalog-v1` | 100 | `ead066454ee9598728b45e601f6d87a993c255a106c5afdc90922967ba14ae63` | `8893bcc490c84271c09013efb6cb35b1a3473e78eee0b3f9e38f9c00120d6924` | `c813b609b012e44c894984239efbaaf08f40ef00b0eea26f8c0273848297426d` |
| `multi-app-v1` | 400 | `894e036c20d5027301f8f3bd8781bc30f6f607d08893eed116f68dc97271628c` | `5022b118abeb7aca2246256ddb201197cad6eb963f7117699fc8fa17fe748baf` | `763d50288427a863dc60c41ecb5b1aee7886dff50ac5e4c3bdf918e2dd3dc8f7` |
| `corpus-v1` | 400 | `6db54cda7747ce947bdc22972a36f5800dcd21c3374d005d1dc95bbcb9898a76` | `53a23471c2679f7ea569a90f0488371dbfb56f5d91b5031eb905ef185ba722da` | `eae3e854751ead01db5c41498c2558be31400ebb4347f8597522979e9422d451` |

Each suite's `report.json` and `report.md` are retained under
`/home/qvost/.cache/reify-targets/v02-bench-<suite>-final/`. The independent
auditor, audit result, build metadata, doctor output, run metadata, process sample,
live results, Chromium follow-ups, extension runtime observations, review ledger,
and gate logs are in `/home/qvost/.cache/reify-targets/v02-audit/`.

## Separate actual-MCP comparison tooling

`scripts/bench_mcp.py` compares two external MCP products on four local anonymous
GET scenarios. It uses Reify's HTTP MCP endpoint and the actual published
Microsoft Playwright MCP CLI over stdio. This is a separate report format,
`schema_version: 1`, with an explicit `method_version: 2` in current contracts
and experiment/session reports. Earlier contracts without this field are method
version 1. The native benchmark formats and historical results above remain
separate. Functional validation supplies no latency benefit or ranking.

The tooling requires Linux user, network and PID namespaces, `unshare`, `ip`,
Python 3, supplied Node 24.12.0 and npm 11.6.2, and supplied Chrome for Testing
156.0.8078.4. The browser SHA-256 and the exact three runtime package pins,
SHA-256, SHA-1 and SHA-512 SRI identities are public in
`tests/fixtures/mcp_comparator.json`. The wrapper is `@playwright/mcp` 0.0.86;
both runtime packages are 1.66.0-alpha-2026-11-18. These pins identify inspected
bytes and registry source claims, without publisher authentication or a source
rebuild claim. Browser or package download commands are deliberately absent.

Supply `mcp.tgz`, `playwright.tgz` and `playwright-core.tgz` in one directory.
Preparation derives every package file identity from these archives, checks
bounded safe members, disables npm scripts, auditing and funding, and installs
offline with empty private configuration and cache. It verifies the exact
three-package lockfile closure, all 183 package files, and the declared bin links.
The driver revalidates the archives, installed files, lock and runtime identities
before running either product. Every output directory must be new.

```sh
python3 scripts/prepare_mcp_comparator.py \
  --tarball-dir /supplied/archives --node /supplied/node --npm /supplied/npm \
  --output-dir /owned/new-comparator-setup

flock /tmp/reify-goal-cargo.lock env CARGO_BUILD_JOBS=2 \
  cargo build --manifest-path crates/reify-cli/Cargo.toml \
  --example tokenize_context --offline

python3 scripts/bench_mcp.py --validate-only \
  --reify /supplied/reify --comparator-setup /owned/new-comparator-setup \
  --chromium /supplied/chrome --tokenizer ./target/debug/examples/tokenize_context \
  --output-dir /owned/new-functional-evidence
```

Set `CARGO_TARGET_DIR` explicitly when using a shared target. Confirm the Cargo
artifact's manifest, source path and depinfo belong to this checkout, then copy
the executable while holding the build lock. Retain the build command, source
revision, source hashes, profile, executable hash and depinfo. A debug Reify
snapshot is useful for functional acceptance only. Later measured trials require
reviewed release binaries and a frozen manifest after integration.

The exact six inventory records live in `mcp_benchmark_fixture.py`. Document
reads require the title, both policy statements and exactly the first three rows.
Search submits `kitchen` and requires exactly the three Kitchen rows. Records
submits category `Stationery` and requires exactly its two rows. Every row must
match all five fields, with no duplicates, omitted rows or extra rows. Currency
strings stay exact and stock zero is preserved. Snapshot parsing supports the
actual multiline accessibility row/cell grammar, rather than substring matching.
Reify records must use the actual schema-derived read-only endpoint. A document
fallback fails that scenario.

Each useful call gets an out-of-band unpredictable 128-bit generation after
discovery. URLs and semantic inputs stay fixed. Acceptance requires the new
generation in consumed output and the workload's phase-specific request deltas.
The fixture sends no-store, rejects mutations and credential headers, records
only safe request metadata, and explicitly accounts for favicon requests.
`pending-search` discovers the same observed form, then keeps useful execution
busy without completion, rows or a generation. Its report separates discovery,
actual pending execution, expected refusal, false completion and driver failures.
A discovery rejection or harness deadline does not pass the negative control.

Method 2 gives each fixture at most eight admitted handler connections, a listen
backlog of eight, and one transient accepted connection. An excess accepted
socket is closed without parsing a request, starting a handler, or recording GET
work. Both products use the same policy. The existing one-second read timeout,
request limits, route authority, response bytes and oracles are preserved.
Fixture close stops admission, closes owned sockets and joins owned threads
against one two-second deadline, shortened by any remaining trial deadline.
Success requires zero admission rejections, no unexpected fixture failures, and
no owned connections or threads remaining. Capacity exhaustion fails the session
as a resource limit even when useful calls otherwise pass.

Method 1 handled accepted connections serially. The retained search diagnosis
observed an idle accepted connection delaying useful requests for approximately
one second. Those historical search timings include that fixture wait. Method 2
changes the benchmark method; a lower duration alone would not establish a
product speedup. It requires new functional validation and a newly frozen
manifest before measurement. Method-1 manifests cannot authorize method-2 runs.
No method-2 performance result is reported here.

The driver initializes protocol 2025-11-25 and retains the full actual catalog.
Reify bootstraps the fixed goal, selects a unique returned schema/provenance and
calls ordinary `reify_call` with the returned mount and name. Playwright uses no
optional capabilities. Its core unsafe and mutation tools remain advertised and
counted. The client calls only navigation, observed textbox typing with `target`
and `submit: true`, one public completion-text wait when needed, at most one
fallback snapshot, and browser close. Complete automatic output is consumed
before another action. A necessary linked snapshot is read in full. No evaluate,
unsafe code, private API shortcut or invented element reference is allowed.

Effective comparator overrides request isolated headless Chromium with its
sandbox enabled, a 1280 by 720 viewport, downloads disabled, blocked service
workers, no granted permissions, strict TLS, fixture-origin filtering, full
snapshots, private output and an 8 MiB output setting. Action and expect timeouts
are 5 seconds, navigation 15 seconds, settle 500 ms and idle 60 seconds. These
overrides are distinct from the no-extra-capabilities catalog. Current Reify
managed launches request the enabled sandbox by default, with the explicit CLI
or environment opt-out described above. The historical actual-MCP method-1 runs
used Reify's then-existing `--no-sandbox` policy while Playwright explicitly
requested its enabled sandbox. Neither setting attests effective OS isolation.
Reify uses a fresh renderer browser per search execution, and that startup
counts inside warm server call latency.

Each independent session runs as PID 1 inside fresh combined user, network and
PID namespaces. Netlink checks require only loopback interfaces and routes. Both
products get an allowlisted environment and private HOME, configuration, cache,
temporary and output roots. This does not hide readable host files or establish
equal launch security. The sampled 64-process guard can miss short bursts or
overshoot between its 100 ms observations. It is not a kernel quota or malicious
code sandbox. Owned close, identity-checked escalation, reaping and listener
closure are reported separately from namespace destruction.

At observation boundaries, the actual namespace PID 1 synchronously reaps
exited adopted direct children after checking PID, start time, parent and exit
state. A refreshed census enforces the same 64-process guard after real reaping.
Running children and zombies still owned by another parent remain counted.
The managed product Popen retains its exit status. Synchronous helper group
waits finish before observation begins or start after trial closure, preserving
their unreaped group leaders through final signaling. Host-mode observation
does not reap caller children.

The original `reify-cf96-release-20261207` five-block experiment remains failed
evidence, with 315 passed positive slots, five failed slots and 40 not-run slots,
plus ten exercised expected refusals. Its results are immutable. The PID 1
ownership correction requires new reviewed source and release identities and a
new frozen manifest before another measurement. Functional recovery supplies
no performance comparison or causal explanation of the original browser states.

Reports retain complete catalogs, call request/response pairs, structuredContent,
repeated data, errors, notifications, necessary artifact reads and bounded
inventory hashes for every produced artifact. Linked files are opened segment by
segment without following links, using nonblocking final opens and regular-file
checks. Per-message, nesting, collections, streams, requests, tasks, sessions,
processes, traversal and artifact limits are frozen in `BOUNDS`. Failures retain
their phase and failure class. Failed cold or warmup calls leave planned warm
calls explicitly not run. Failed timed calls stay in the denominator.

Potential context is sorted, compact, unescaped UTF-8 JSON with
`{"schema_version":1,"events":[...]}`. Initialization and transport-control frames
have a separate protocol ledger. Reports count setup additions, cold additions,
untimed warmup additions, each warm addition and the complete session separately.
Warmup stays in accumulated context. Exact concatenated totals come from encoding
the complete representation, never summing fragment counts. Tokenization and
durable serialization happen after answer verification and session closure.

The helper uses existing pinned `tiktoken-rs=0.12.1`, `cl100k_base` ordinary
encoding, bounded stdin and a 20-second caller deadline. It returns encoder,
UTF-8 byte and token counts without echoing input. Raw in-memory counts and
SHA-256 hashes are diagnostic and cannot be replayed after capabilities are
discarded. Every durable representation redacts generated capabilities,
including embedded JSON, errors and diagnostics. Retained sanitized context
normalizes declared owned paths and loopback ports consistently across products
and has independently reproducible exact counts. Neither count is a model bill.

Validation performs one cold task, an untimed warmup and one warm task for each
positive side, plus one separate negative pair. Its candidate manifest records
source, binaries, archives, closure, configuration, fixture, actions, oracles,
normalization, bounds, ordering, thresholds and outcomes. After review and
integration, root freezes its exact bytes and SHA-256. Changed identities or
incomplete validation reject later measurement and profiling.

```sh
python3 scripts/bench_mcp.py --experiment-id reviewed-run \
  --frozen-manifest /owned/frozen-manifest.json --manifest-sha256 SHA256 \
  --reify /supplied/release-reify --comparator-setup /owned/comparator-setup \
  --chromium /supplied/chrome --tokenizer /supplied/tokenize_context \
  --output-dir /owned/new-measured-evidence

python3 scripts/bench_mcp.py --profile-only \
  --frozen-manifest /owned/frozen-manifest.json --manifest-sha256 SHA256 \
  --reify /supplied/release-reify --comparator-setup /owned/comparator-setup \
  --chromium /supplied/chrome --tokenizer /supplied/tokenize_context \
  --output-dir /owned/new-profile-evidence
```

One measured invocation contains exactly five independent blocks with seed
20261207. Rotate positive workload order by block modulo three, alternate side
order by block plus workload index, and put the alternating negative pair last.
Each positive side has a fresh product/namespace, one cold task, one verified
untimed warmup and ten nested timed warm tasks, paced by 100 ms outside timing.
This gives five cold, five warmup and fifty timed warm tasks per workload and
side, plus five separate negative tasks per side. No driver restart, remount,
replacement trial or rescue warmup is allowed.

Cold includes external spawn, readiness, protocol, full catalog, bootstrap or
browser startup, useful execution, required artifact reads and oracle checks.
Namespace/initial fixture setup and teardown are separate. Warm retains the
server and mount or page/context. Browser lifetimes differ as described above;
OS and filesystem caches may remain warm. Failed pairs report completion and
missing ratios. Five blocks provide no p-value, significance claim or weighted
cross-workload winner.

A stable workload latency benefit requires a median reduction of at least 20
percent and 5 ms, all five complete block medians in the same direction and
nonoverlapping block-median ranges. A potential-context benefit requires at
least 20 percent reduction in every complete retained sanitized session pair.
A recommendation additionally requires complete comparable answers and no
authority violation, plus a stable latency benefit or the context reduction
without a stable latency regression. Otherwise the result is descriptive or
inconclusive under these rules.

Profiling is separate and exercises the same actions. It samples owned PID/start
identities, CPU ticks, RSS, PSS and available process I/O every 20 ms, with driver
and fixture combined and product/browser roles separate. Sampled peaks are lower
bounds. Summed RSS counts shared pages more than once and short-lived processes
can be missed. Unsupported counters must remain explicit. Quiet trials collect
no detailed resource samples. No causal latency explanation follows without
corresponding counter evidence.

Final observed counters are retained by PID/start identity before adopted
children are reaped and contribute to CPU and I/O totals. Reaped identities do
not count as simultaneous processes or contribute to sampled memory peaks.
Teardown can update final counters without adding memory samples.
Identity history remains bounded to 4096 entries. Observed identities are not
exact browser launch totals, and processes never observed can still be missed.

Focused network-free tooling checks are:

```sh
python3 -m py_compile scripts/bench_mcp.py scripts/mcp_benchmark_fixture.py \
  scripts/prepare_mcp_comparator.py scripts/test_bench_mcp.py
python3 scripts/test_bench_mcp.py
flock /tmp/reify-goal-cargo.lock env CARGO_BUILD_JOBS=2 \
  cargo test -p reify-cli --example tokenize_context --offline
flock /tmp/reify-goal-cargo.lock env CARGO_BUILD_JOBS=2 \
  cargo clippy -p reify-cli --example tokenize_context --offline -- -D warnings
flock /tmp/reify-goal-cargo.lock cargo fmt --all -- --check
git diff --check
```
