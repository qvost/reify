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
