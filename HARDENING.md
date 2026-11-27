# Compilation and dispatch hardening

Production builds of every workspace library deny Clippy's `unwrap_used`,
`expect_used`, `panic`, `todo`, `unimplemented`, and `unreachable` lints. Run
`cargo clippy --workspace --all-targets -- -D warnings` to check the actual
libraries and their consumers. Unit-test fixtures can still assert their
invariants; the native adapter libraries retain their unconditional guards.
`python3 scripts/test_panic_guards.py` discovers library targets through Cargo
metadata and checks their actual guard attributes with Clippy's compiler driver:
six operations must be rejected and one nonpanicking control must compile per
library. CI runs this check on each quality-gate platform, including any future
workspace library.
This checks explicit panic operations in Reify source. It is not a proof about
all indexing, arithmetic, allocation failure, recursive destruction, or dependency
implementation paths.

## Request header and credential admission

`reify_core::http_headers::check_header_limits` admits at most **128 fields**
and **65,536 name/value bytes**. It borrows input, allocates nothing, uses checked
subtraction for byte accounting, and stops by the 129th field. Repeated names
count separately. This is an admission policy, not an HTTP framing-size limit
or a process-memory bound; it does not bound the caller's already-owned input.

`AuthContext::to_headers` checks all source entries together before collecting,
sorting, normalizing names, or formatting cookies. Every cookie and CSRF entry
counts, including entries later overwritten by case normalization or aliases.
Authorization contributes one field named `authorization`. The resulting headers
are checked again, including the `cookie` name, `=` and `; ` separators, and
expanded CSRF header names. Insertion uses `HeaderMap::try_insert`; dependency
capacity errors propagate as `ReifyError::CapacityExceeded`, without credential
names or values. Accepted credentials retain deterministic ordering, precedence,
and sensitive-value flags. Oversized bundles are rejected whole.

The bridge checks explicit forwarding headers before constructing HTTP headers
and checks the effective merged fields before calling even an injected transport.
Case-insensitive request overrides replace stored values before the final budget
check. Invalid session replacements leave the previous stored session installed.
The HTTP `/forward` adapter maps excessive request headers to HTTP 400; direct
Rust transport/store callers receive `ReifyError::CapacityExceeded`.

`reify_transport::Client::execute` checks explicit fields plus its configured
default User-Agent (only when absent from the request) before origin creation,
exchange admission, DNS, or protocol selection. This covers H1, H2, native H3,
and WebSocket handshake requests. Protocol-generated Host, content-length and
framing fields are outside this input budget; stricter peer limits still apply.
The native Python/Node raw transport already enforces the same input limits,
and its public `REIFY_CAPACITY` error category remains unchanged.

These are new rejection conditions for Rust credential and transport callers
and bridge forwarding clients. They align those paths with existing native
binding policy. No speedup or global ranking is inferred from these checks.

Focused reproductions:

```sh
cargo test -p reify-core http_headers
cargo test -p reify-core --test credential_headers
cargo test -p reify-bridge --test header_limits
cargo test -p reify-transport --lib tests::header_limits
cargo test -p reify-server --test resilience oversized_credentials
cargo test -p reify-bindings --test transport header_budget
```

The regressions exercise 40,000-entry maps that previously panicked inside the
HTTP dependency, exact count/byte edges, cookie and CSRF expansion, source entries
that collapse to one header, bridge merge/replacement semantics, secret-free
errors, finite inspection of infinite sources, binding admission reuse, and
verified H1/H2/H3 successes after rejection. They are bounded adversarial checks,
not an exhaustive fuzzing campaign or a proof about other dependency paths.

## Response cache metadata

One representation's metadata is bounded to **128 fields** and **65,536 combined
name/value bytes**, using the same allocation-free accounting as request headers.
Every repeated value counts as a field and includes its header name in the byte
total. Exact limits are accepted. The shared insertion boundary enforces this
even for internal callers; a rejected replacement does not overwrite an admitted
incumbent. Ordinary HTTP 200 responses above this metadata budget still execute
within the existing body limits, but receive no positive cache freshness hint
and are not stored. Direct proxy results omit the hint; MCP supplies its usual
zero-TTL hint. The streaming path checks admission before cloning metadata or creating
an extra cache-fill body buffer.

Small, individually valid 304 responses can otherwise accumulate distinct header
names across revalidations until `http::HeaderMap::append` panics. Revalidation now
checks a borrowed view of the final map **before cloning header values or
allocating its destination**. All values of replaced names are removed from the
old view, old Age and Date are retired, and updates preserve their repeated-value
ordering, binary bytes, and sensitive flags. Construction uses `try_append` as a
second fallible boundary. Inputs and published snapshots remain immutable.

An excessive merge returns a generic `ReifyError::ExecutionError` without header
names or values, evicts the stored entry, and records an upstream failure rather
than local capacity pressure or a healthy validation. There is no automatic
redispatch for that failed call. JSON/SSE report a tool error; a subsequent
admitted call can fetch and cache a fresh response without the old validator.
SWR may already have returned stale bytes; failed background validation evicts
the entry and releases its refresh guard without extending freshness.

These limits cover retained response-cache metadata, including amplification
over time. They do not change wire-decoder limits, bound trailers or upstream
input already held by dependencies, or prove a process/RSS bound. The independent
Moka weighted capacity and existing response-body limits remain in force.

```sh
cargo test -p reify-server --lib response_cache
cargo test -p reify-server --lib proxy::cache_metadata_tests
cargo test -p reify-server --test cache_metadata
```

The checks cover count/byte edges, duplicate and binary fields, sensitive flags,
replacement precedence, Age/Date retirement, 256 generated merge pairs against
an independent model, 512 rejected growth attempts, and an actual loopback 304
against a dependency-capacity stored entry. Public proxy and MCP JSON/SSE checks
verify error redaction, recovery with exact upstream-call counts, cache bypass,
and real SWR refresh behavior. The dependency-capacity fixture first reproduced
the original panic before the fix; it is a seeded accumulated-state regression,
not a claim that a single network response can supply that many fields.

Exercise the actual optimized CLI, including normal document discovery, JSON and
SSE tool calls, metadata rejection, replacement, exact recovery dispatch counts,
and clean shutdown without Chromium or external services:

```sh
cargo build --release -p reify-cli
python3 scripts/smoke_cache_metadata.py --binary target/release/reify
```

The smoke prints JSON with the executable SHA-256 and checked upstream-call
counts. Discovery traffic is excluded from those counts. The unit/private proxy
tests cover seeded dependency-capacity state, and the integration suite also
covers incremental wire SSE; the CLI smoke uses document tools.

## Browser capture metadata

HTTP request/response headers and successful WebSocket handshake headers use the
same **128-field / 65,536 name/value-byte** admission policy before allocating
the retained header map, normalizing names, or extracting credentials. The input
must be an object of strings. Entries with case variants count independently
before normalization can collapse them; byte counts use decoded UTF-8. Exact
limits are accepted. Accepted string values move into the frame rather than
being cloned. Failed admission leaves the input header object unchanged.

Malformed candidate request/response objects or required URL/method/status/header
fields return a redacted `ReifyError::ProtocolViolation`; excessive headers return
`ReifyError::CapacityExceeded`. Numeric HTTP statuses must be integral and in
100–599; values such as 200.5 cannot become successful captures by truncation.
The probe propagates these errors instead of publishing partial output. They do
not trigger a browser retry. The ordinary process owner still reaps the child
and removes its isolated profile when observation fails.

HTTP response validation temporarily owns its correlation. Invalid metadata
retires that request, including a previously valid response with the same ID,
without changing other correlations or publishing new CSRF headers. WebSocket
handshake validation follows the same ownership rule. Rejected request headers
do not install Authorization, API keys, or CSRF values. Previously completed
internal frames and accepted auth are not rewritten, but a failed probe returns
no `ProbeOutput`. First-party/noise filtering still precedes request-header
admission; unknown response IDs and other flattened page sessions stay ignored.
An unavailable mutation body still prevents a replayable frame while otherwise
valid, scoped metadata can contribute auth, preserving the existing policy.

This policy covers each decoded upstream header object, not raw duplicate JSON
keys already collapsed by the decoder, all CDP metadata, or a total probe/RSS
bound. Reify's small synthetic content-type/provenance fields are outside this
input budget. Existing CDP message/queue, capture-count, body and WebSocket
message limits remain independent. Browser-owned buffers, parsed CDP input,
URLs, command replies, and the cookie-extraction bundle are outside this slice.
The event backlog now has the independent source-byte policy below.
General-purpose `CdpClient` parsing retains its existing public API and behavior;
the new policy applies when the probe consumes correlated capture events.

```sh
cargo test -p reify-probe --lib metadata
cargo test -p reify-probe --lib websocket::tests
cargo build --release -p reify-cli
python3 scripts/smoke_capture_metadata.py --binary target/release/reify
```

The normal tests cover exact count/byte limits, Unicode, source case aliases,
malformed object/status/header variants, immutable rejection, ownership-preserving
success, stale-correlation retirement, credential isolation and recovery. A
512-case generated wire corpus is checked against an independent admission
model. Real loopback CDP tests verify propagated errors, zero response-body
commands on rejection, valid body capture and flattened-session isolation.
An exact-limit WebSocket observation also produces a validated subscription
schema. These are bounded regression/property checks, not exhaustive fuzzing.

The POSIX standard-library smoke uses a fake CDP peer and a child executable
launched by the actual CLI. It checks HTTP/WebSocket controls, exact limits,
eight metadata rejection cases, body-command counts, redacted errors, absence
of partial diagnostic output, synthesis, and profile cleanup. No external
service or installed Chromium is needed. The pre-fix optimized panic-abort CLI
reproduces SIGABRT on the malformed HTTP response control; normal observations
work on both revisions. Existing real Chromium integration tests separately
cover ordinary HTTP discovery and live WebSocket/SSE capture.

## CDP event backlog

Both general-purpose and probe-filtered `CdpClient` sockets admit at most
**1,024 queued events / 16 MiB of combined source JSON UTF-8 bytes**. The existing
**8 MiB per-message and per-frame** bounds still apply. The byte weight is the
complete received text message, including envelope metadata, whitespace, unused
fields and the encoded spelling of escaped characters. Exact limits pass.
Command replies and events discarded by the probe's method filter have no event
queue weight. Events from other flattened sessions still count if their method
passes that filter; session selection occurs later at the consumer.

The sole sender records FIFO byte weights and reclaims the consumed prefix from
the channel's available capacity before each admission. No sender clone or
reserved permit can bypass that ledger. An asynchronous receive racing that
snapshot can make admission conservative; it cannot increase the budget. Count
or byte rejection enqueues no part of the rejected event and stops the socket,
preserving the existing overflow behavior rather than dropping capture events
and continuing with an incomplete trace. Pending command callers receive the
existing redacted socket error. A receiver can drain the already admitted FIFO
prefix and then observes closure. `CdpEvent` and `take_events` retain their public
types; no receiver wrapper or per-event lifecycle token is required.

This is a queue source-byte budget, not a bound on RSS, decoded JSON node/string
overhead, the current message being parsed, browser buffers, consumer-owned
events, command replies or HTTP discovery/cookie payloads. Parsing still precedes
event admission, so one decoded message can transiently coexist with the queue.
The ledger retains at most 1,024 integer weights, including any consumed prefix
awaiting reclamation. This slice does not alter the standalone parser's
error-code handling.

```sh
cargo test -p reify-probe --lib cdp::backlog_tests
cargo test --release -p reify-probe --lib cdp::backlog_tests
cargo build --release -p reify-cli
python3 scripts/smoke_capture_metadata.py --binary target/release/reify
```

The tests include exact count/byte edges, reclaimed prefixes, failed admission,
closed consumers, `usize::MAX` arithmetic, 4,096 generated operations against an
independent FIFO model and 4,096 concurrent send/receive operations. Actual socket
tests exercise stalled consumers in both parser modes, retained order, pending
and subsequent command failures, filtered-event exemption, the exact 16 MiB wire
edge with unused fields, and encoded Unicode escapes whose source is six times
the decoded payload size. These are bounded adversarial checks, not exhaustive
fuzzing or throughput measurements.

Both CDP reply parsers accept `error.code` only as a signed or unsigned JSON
integer. Missing or wrong-typed codes produce the same fixed diagnostic; arbitrary
error fields and malformed code values are never copied into the returned
`ReifyError`. Valid integer codes, including negative CDP codes, retain their
numeric value. This protects emitted diagnostics from untrusted content and
unbounded code-string copying; it does not bound the already received message,
its parsed JSON value, or browser/process memory.

```sh
cargo test -p reify-probe --lib cdp::error_code_tests
```

The regression first reproduced an echoed private sentinel in the direct parser.
The focused checks then cover both parser paths, signed/unsigned integer controls,
missing codes, and string, null, boolean, fractional, array and object values.

The CLI fixture holds the attach reply while sending individually valid 6 MiB
events. Two events preserve ordinary capture and synthesis; a third stops setup
before navigation, response-body fetching or cookie extraction. The fixture
checks no partial output, no setup retry, redacted errors, and normal owned
child/profile cleanup. Three discarded-method events still allow normal operation.
Both the stalled-socket regression and the CLI overflow check fail against the
preceding revision, which retains the whole burst and returns success.

## DevTools HTTP discovery

Both public and probe-filtered `CdpClient` discovery admit at most **65,536
response-body bytes** from the loopback `/json/version` endpoint before JSON
decoding. Exact limits pass. An excessive known Content-Length returns
`ReifyError::CapacityExceeded` without waiting for the body. Chunked and
close-delimited bodies use the same cumulative budget: each received chunk is
checked before it is appended, so the first excess ends the request even if the
peer keeps the connection open. Whitespace, ignored fields, UTF-8 bytes and JSON
escape spellings all count. HTTP chunk framing and headers do not count.

Discovery disables proxies, refuses HTTP redirects, and requires a successful
HTTP status before reading the body. It never requests a redirect destination.
The existing five-second request deadline covers headers and body together;
cancellation drops the in-flight HTTP request. Rejected discovery never starts a
CDP WebSocket or page setup. The probe propagates the error without retrying or
publishing partial output, and its ordinary process owner reaps the browser and
removes the isolated profile.

A typed decoder reads one required string `webSocketDebuggerUrl`, rejecting
missing, duplicate or non-string endpoint fields. Unrelated metadata is skipped
without constructing a generic JSON tree. The existing loopback WebSocket URL
validation still runs before connection. Network, status and JSON errors use
fixed descriptions rather than echoing body data, headers or redirect locations.
Normal Chrome metadata, escaped endpoint keys, arbitrary MIME types and other
successful HTTP statuses retain their previous behavior.

This bounds the admitted HTTP body, not browser memory, HTTP headers/trailers,
dependency receive buffers or the current incoming chunk, decoded endpoint
allocations, command replies, cookies, or process/RSS memory. No dependencies or
public signatures change. The new body, duplicate-field and redirect rejection
conditions intentionally tighten discovery admission. No speedup or ranking is
inferred from this work.

```sh
cargo test -p reify-probe --lib cdp::discovery_tests
cargo test --release -p reify-probe --lib cdp::discovery_tests
cargo build --release -p reify-cli
python3 scripts/smoke_capture_metadata.py --binary target/release/reify
```

The 14 regressions cover both parser modes, exact and excessive fixed/chunked/
close-delimited bodies, early rejection with no remaining EOF, the largest
dependency-supported Content-Length, malformed HTTP/UTF-8/JSON, redacted errors,
duplicate endpoints, Unicode and escaped source spelling, redirect destination
isolation, normal command dispatch, cancellation and the request deadline. A
128-case generated corpus checks byte edges against an independent admission
model. These are bounded adversarial checks, not exhaustive fuzzing.

The POSIX standard-library CLI fixture now has 24 cases, including ten discovery
cases. Three exact-limit framing controls still capture and synthesize a tool;
excessive bodies, an excessive header-only length, malformed/duplicate JSON and
redirects fail before any WebSocket, page setup, navigation, body or cookie
commands. Each case checks the single discovery request, no redirect request,
redacted errors, absent partial output, and child/profile cleanup. The preceding
optimized CLI accepts the over-limit document and passes its exact-limit control;
the new oversized-document regression fails against that baseline. No installed
Chromium or external service is needed for this fixture.

## Browser cookie extraction

The browser fallback admits the complete `Network.getCookies` array before
allocating a typed cookie vector or extracting auth. The limits are **128 source
cookies / 65,536 combined decoded UTF-8 bytes** across `name`, `value`, and
`domain`. Both limits are inclusive. Repeated names count independently, as do
foreign-domain and expired cookies; filtering and flat-map collapse occur after
admission. Byte accounting is cumulative across every cookie and uses checked
subtraction. JSON escapes count by decoded bytes, unlike the independent CDP
event queue's source-byte budget. An over-count array is rejected immediately.

Every entry requires string name/value/domain fields and, when present, a numeric
`expires`. Missing expiry retains the existing session-lifetime default; optional
Chrome fields such as `partitionKey` remain ignored. Malformed input returns
`ReifyError::ProtocolViolation` with a fixed description, rather than serde's
invalid-value diagnostic, which can echo a credential. Excess count or bytes
returns `ReifyError::CapacityExceeded` with a fixed description. Failed admission
leaves the original reply unchanged. Accepted strings move into the typed vector.
The whole vector is validated before the auth extractor receives any cookie.

An error propagates through the probe without publishing partial frames or auth,
retrying navigation, or issuing more CDP commands. Existing process ownership
reaps the browser and removes its isolated profile. Accepted cookies retain the
existing domain/expiry filtering, CSRF extraction, conservative earliest expiry
and last-observed-name precedence. Public `BrowserCookie`/`AuthExtractor` APIs
and the SSR cookie path retain their contracts. Outgoing credential headers still
have their independent validation and aggregate header budget.

This is an admission budget for the browser cookie fields the probe consumes.
The 8 MiB CDP message limit still bounds each wire reply, but JSON parsing occurs
before cookie admission. Ignored metadata, JSON syntax/source spelling, the
already decoded reply, other command results, browser memory and total RSS are
outside this budget. No throughput or global ranking claim follows from it.

```sh
cargo test -p reify-probe --lib auth::cookie_tests
cargo test --release -p reify-probe --lib auth::cookie_tests
cargo build --release -p reify-cli
python3 scripts/smoke_capture_metadata.py --binary target/release/reify
```

Eight regressions check empty and exact count/byte limits, cumulative bytes,
each retained field, Unicode, moved strings, immutable/redacted rejection,
malformed early/late fields, optional expiry, unknown Chrome metadata, scope,
CSRF and precedence. A 512-case generated wire corpus compares acceptance with
an independent count/type/byte model, including Unicode JSON escapes. These are
bounded adversarial checks, not exhaustive fuzzing.

The CLI fixture adds twelve cookie cases (36 total), including four controls.
Each reaches exactly one body fetch and cookie query; rejected cookie bundles
produce no partial output or credential-bearing error, then clean up the child
and profile. The preceding optimized CLI accepts 129 cookies and exposes the
credential sentinel from a malformed expiry; both regressions fail against that
baseline while the exact-count control passes. No installed Chromium or external
service is needed.

## Fallible Rust APIs

The following helpers now return `Result<_, ReifyError>` instead of asserting
that a fallible constructor succeeds:

| API | Success value | Error boundary |
| --- | --- | --- |
| `reify_core::html::Document::parse` | `Document` | HTML extraction rule initialization |
| `reify_core::mcp::encode_header_value` | `http::HeaderValue` | HTTP header construction |
| `reify_synth::schema::induce` / `induce_refs` | `serde_json::Value` | Built-in format-validator initialization |
| `reify_synth::prune::score` / `select` | Score / selected endpoint references | GraphQL lexical-pattern initialization |
| `reify_cli::commands::probe::as_json` | `serde_json::Value` | Diagnostic serialization |

Rust callers must handle these results, normally with `?`. The synthesis engine,
server, CLI, and native adapters do so. The Python and Node JSON entry points
retain their existing signatures and public error categories.

HTML extraction initializes a complete, cached rule set before publishing a
`Document`. An initialization error is returned rather than replaced with an
empty document. Optional SSR discovery treats that error as a miss, following
its existing browser-fallback policy. Direct document execution returns the
failure through the proxy boundary.

Schema induction partitions borrowed values by their actual Rust variants.
Object and string partitions need no asserted casts; single alternatives need
no asserted `pop`. Canonical alternative order, required-field intersections,
format unanimity, and the 64-level widening policy are preserved. Built-in
format and GraphQL-pattern initialization failures are cached and propagated,
rather than silently dropping validation or relevance checks.

MCP request IDs convert directly into their corresponding JSON variants,
preserving numeric precision. TTL headers use the HTTP library's integer
constructor and still clamp to `u64::MAX`. SSE serialization returns a shared
error through the response body. Failure results construct JSON primitives
directly, so reporting an earlier failure requires no fallible serializer.

## Recovery ownership and script lexing

Recovery startup admission returns `false` if either startup mutex is poisoned. It
acquires the task cleanup owner before consuming the only receiver, so failed
startup cannot create an unowned worker. Drop retrieves an installed abort
handle even from poisoned state. The cancellation regression checks that the
real pending builder's completion channel closes after coordinator destruction.

The SSR assignment lexer recognizes ECMAScript whitespace, including U+FEFF,
and terminates line comments at LF, CR, U+2028, or U+2029. It does not treat NEL
as JavaScript whitespace. This follows ECMA-262 sections 12.2 and 12.3; Rust's
Unicode whitespace predicate has different membership. Quoted strings,
truncated escapes, and multibyte script scanning use character boundaries.
The lexer remains a conservative hydration recognizer, not a JavaScript parser.

## Reproduce the checks

```bash
scripts/verify-hardening.sh
```

This runs formatting, both mandatory workspace gates, targeted Fat LTO release
tests, and a checked compiler fixture. The new normal tests include:

- 518 header names covering ASCII controls and printable bytes, Latin-1 code
  points, multibyte Unicode, sentinels, and injection-shaped text; full MCP
  header/request validation after encoding.
- Lossless request IDs, 256 generated malformed HTML documents, multibyte output
  truncation, and existing extraction limits on a large contact/link document.
- 256 generated JSON sample groups, each checked against a format-validating
  schema and against reversed, rotated, duplicated, and borrowed inputs; explicit
  six-type ordering, format candidates, and 128-level in-memory nesting.
- Poisoned startup/cleanup ownership, actual pending-build cancellation,
  JSON/SSE maximum TTL and escaping equivalence, and Unicode SSR lexer cases.
- QUIC varint widths and exact HTTP/3 metadata budgets, plus 256 arbitrary byte
  sequences checked under both stream kinds and five fragmentation patterns.

The poisoned-lock and SSR regressions fail against `f04ba01`; all preceding
workspace cases remain present. These deterministic corpora are bounded
regression/property checks, not an exhaustive fuzzing campaign.

## Compiler fixture

```bash
cargo run --release -p reify-synth --example schema_hardening -- 1000
```

The fixture contains twelve observed JSON request bodies (24,339 encoded bytes)
with nested objects, mixed arrays, nullable fields, and dates. It separately
times direct induction and full `SynthEngine::synthesize` calls. Every timed
output is compared with a warmed reference; each observation is validated
against the reference schema before measurement. Output includes operation/error
counts and BLAKE3 schema/tool digests. Equality checks and initial validation
are outside the timed regions. There is no browser, network, or MCP dispatch in
this fixture, so it does not measure mounting or user-request latency.

For revision comparisons, build each revision in a separate Cargo target
directory, copy this same fixture into the baseline, and alternate at least
five runs per side after builds finish. Its small adapter accepts both the old
and new induction return types. Require identical output digests and zero
errors before comparing timings. Profiling runs must be separate from reported
timing runs. Record the environment, ranges, and unresolved measurement limits
alongside any results in `PERFORMANCE.md`.
