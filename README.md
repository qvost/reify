# Reify

Reify discovers website APIs and exposes them as typed MCP tools. It captures
HTTP, SSE, and WebSocket traffic, infers JSON schemas, and executes compiled
request plans through a local Rust gateway.

An embedded catalog supplies 25 profiles with 39 read operations. Matching
profiles mount without browser or network discovery. Other targets use live
discovery, which can require Chromium. API execution still needs network access
and the credentials required by the upstream service.

## Start a local gateway

Install Rust through [rustup](https://rustup.rs/), plus a C compiler and linker.
The repository pins Rust 1.99.1. Build from this checkout with the committed
dependency lockfile:

```sh
cargo install --locked --path crates/reify-cli
reify --version
reify profiles
reify serve
```

The gateway prints `http://127.0.0.1:8080/mcp` and stays in the foreground.
In another terminal, preview an agent configuration, then install it:

```sh
reify install --agent claude --local --dry-run
reify install --agent claude --local
```

Replace `claude` with `cursor`, `windsurf`, or `opencode` for those agents.
`install` updates the client configuration. Start the gateway separately with
`reify serve`. The client must support MCP revision `2026-07-28` and its
per-request metadata. See the [CLI guide](crates/reify-cli/README.md) for
configuration paths, protocol details, and troubleshooting.

The [distribution guide](DISTRIBUTION.md) covers release archives for Linux,
macOS, and Windows, checksum verification, the generated Homebrew formula,
and containers. The workflows build these assets when a matching version tag
is released. Until a release is published, use the source installation above.
Native Python and TypeScript packages have [separate build instructions](bindings/README.md).

## Mount and call a profile

This command mounts the Hacker News search plan and serves its tools at the
loopback endpoint. Stop an existing gateway on port 8080 first:

```sh
reify https://news.ycombinator.com 'search stories'
```

The output includes the selected profile, `search_stories`, a mount token, and
client configurations. Mounting this profile makes no upstream requests.
To execute a search from another terminal, use:

```sh
reify call https://news.ycombinator.com search_stories '{"q":"rust"}' \
	--goal 'search stories' --gateway http://127.0.0.1:8080/mcp
```

The call returns a JSON result. Its contents depend on the live upstream API.
Without `--gateway`, `call` resolves and executes the plan in its own process.
Profile selection skips browser discovery but does not cache a user's results
or grant API access. See the [embedded profile catalog](crates/reify-core/src/profiles/README.md).

## Discover a live site

Install Chrome or Chromium separately and select its executable when necessary:

```sh
reify --chromium /absolute/path/to/chromium --fresh https://example.com 'read pages'
reify --chromium /absolute/path/to/chromium probe https://example.com > capture.json
```

`REIFY_CHROMIUM_PATH` also selects the executable. `--fresh` bypasses cached
profile selection and invokes live discovery. Discovery can read server-rendered
documents, observe API exchanges, or infer tools from browser interactions.
Sites with unsupported protocols, anti-automation measures, or unobserved
operations may not produce a usable tool.

GraphQL discovery keeps observed operations and skips introspection-generated
duplicates for the same endpoint, operation kind, and root field. Same-origin
OpenAPI 3.x and Swagger 2.0 responses are synthesized into deduplicated typed
REST tools when observed on the site. Static document discovery adds
`inspect_page`, which returns Markdown, links, and contact points from one
fetch.

Verified public tool sets from live discovery are persisted in a private local
profile cache when profiles are enabled (never writing cookies or credentials to
disk), invalidated automatically on drift recovery, and bypassed with `--fresh`.
`tools/call` also supports per-call `_select` field projection and surfaces root
pagination hints when large repetitive payloads are compacted.

For repeated browser-backed discovery, start the gateway with
`reify serve --warm-browser`. This opt-in warm standby Chromium pool reuses one
process and gives each probe a fresh incognito context. Browser-backed probes run
one at a time; the process is recycled after 100 probes or 60 seconds idle.

Diagnostic captures can contain sensitive headers and bodies. Use the
[Chrome companion](extension/README.md) and [local bridge](crates/reify-bridge/README.md)
to share a browser session explicitly. A website cookie does not become an API
token for a different origin.

## Reproduce the benchmark

`reify bench` compares production MCP requests with actual Chromium form
submission against a versioned local fixture. It writes raw samples, work
checks, JSON evidence, and Markdown tables from the same run:

```sh
cargo build --release -p reify-cli --offline
./target/release/reify bench --iterations 5 --warm-calls 20 --pace-ms 100 \
	--output-dir /tmp/reify-bench-run
```

Use a new output directory. The offline build needs cached dependencies; run
`cargo fetch --locked` while online to prepare a new checkout. Chromium is
required, and a failed sample stops the run. The [benchmark guide](BENCHMARKS.md)
defines the timing boundaries, baseline, tokenizer, held-out schema cases, and
evidence format.

The following release verification comes from that guide (November 29, 2026,
audited code `ee6472e`, Linux x86-64, 16 logical CPUs,
`HeadlessChrome/156.0.8078.4`). All three suites used 100 ms pacing outside
timing and ran cleanly with zero errors:

**1. `catalog-v1` (5 alternating trials, 100 timed warm calls per side):**

| Metric | Reify HTTP MCP | Scripted Chromium and DOM constraints |
| --- | ---: | ---: |
| Cold readiness p50 / p95 | 462.657 ms / 515.279 ms | 82.994 ms / 86.418 ms |
| Warm dispatch p50 / p95 | 0.763 ms / 0.966 ms | 2.842 ms / 3.486 ms |
| Discovery context, `cl100k_base` tokens | 224 | 536 |
| Input classification | 100.0% (100/100) | 100.0% (100/100) |
| Errors | 0 | 0 |

**2. `multi-app-v1` (`--suite multi-app`, 5 alternating trials × 20 warm tasks per app):**

| Fixture | Output match | Complete (Reify / DOM) | Round trips (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` (REST + array compaction + mutation) | true | true / true | 3 / 3 | 1797 | 79177 | 3.803 / 5.022 | 12.828 / 15.784 |
| `tracker-v1` (GraphQL introspection + query + mutation) | true | true / true | 2 / 2 | 684 | 170 | 1.200 / 1.652 | 3.042 / 4.188 |
| `booking-v1` (Multi-step flight booking workflow) | true | true / true | 1 / 3 | 973 | 342 | 1.116 / 1.456 | 4.212 / 5.534 |
| `docs-v1` (Static HTML + Cloudflare XOR email) | true | true / true | 1 / 3 | 603 | 686 | 1.036 / 1.330 | 1.268 / 1.697 |

**3. `corpus-v1` (`--suite corpus`, 5 alternating trials × 20 warm calls per fixture):**

| Fixture | Output match | Complete (Reify / DOM) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) | Discovery tokens (Reify / DOM) |
| --- | :---: | :---: | ---: | ---: | ---: |
| `ssr-hydration-v1` (`__NEXT_DATA__` + cursor API) | true | true / true | 1.242 / 1.534 | 3.559 / 4.339 | 217 / 187 |
| `auth-csrf-v1` (Cookie + CSRF workflow, zero leak) | true | true / true | 1.186 / 1.499 | 3.373 / 4.366 | 347 / 68 |
| `drift-heal-v1` (`404` -> passive healing -> retry) | true | true / true | 0.700 / 0.871 | 3.509 / 4.234 | 223 / 39 |
| `stream-sse-v1` (`text/event-stream` 3 events) | true | true / true | 0.837 / 1.102 | 2.451 / 3.001 | 216 / 56 |

Round trips count Reify tool calls versus scripted Chromium task steps. The
booking macro executes three upstream requests in one tool call; `inspect_page`
retrieves document text, links, and contacts in one call and one fetch.

Cold Reify readiness includes live Chromium discovery, compilation, and mounting.
Browser readiness does not compile an MCP server. Warm calls verify complete results
and upstream work. These controlled local observations do not establish a global
ranking or a general speedup on arbitrary websites.

## Use streaming, workflows, and community profiles

The implemented capabilities have separate contracts and executable examples:

| Capability | Contract |
| --- | --- |
| SSE and WebSocket subscriptions | [Streaming](STREAMING.md): bounded subscriptions, message schemas, cancellation, and supported protocols |
| Multi-step JSON API workflows | [Workflows](WORKFLOWS.md): typed JSONPath extraction, sequential calls, one deadline, and partial-progress results |
| Native Python and TypeScript APIs | [Bindings](bindings/README.md): in-process core, synthesis, workflow, and transport functions |
| Signed community profiles | [Community profiles](COMMUNITY_PROFILES.md): `reify pull`, scoped Ed25519 trust, expiry, revisions, and offline loading |

Discovery automatically synthesizes multi-step workflow macros when adjacent
successful REST exchanges reuse response values in later request fields with
related names. These `workflow_*` tools bind intermediate results and expose the
remaining inputs in one typed tool call.

Workflow execution is sequential and fail-fast. Earlier upstream writes cannot
be rolled back. Registries and trusted signing keys require explicit local
configuration. No hosted public registry or production signing key is assumed.

## Architecture and operating limits

The engine has eight Rust crates and three binding crates:

| Crate | Responsibility |
| --- | --- |
| [`reify-core`](crates/reify-core) | Domain types, request plans, MCP envelopes, cache keys, and verified profiles |
| [`reify-transport`](crates/reify-transport) | Bounded HTTP/2 and HTTP/3 clients, TLS, streamed bodies, and shared deadlines |
| [`reify-probe`](crates/reify-probe) | Server-rendered documents, managed Chromium, CDP capture, and subscription observation |
| [`reify-synth`](crates/reify-synth) | Endpoint clustering, schema induction, task selection, and workflow compilation |
| [`reify-server`](crates/reify-server) | MCP routing, mounts, validation, caching, execution, and background drift recovery |
| [`reify-bridge`](crates/reify-bridge) | Loopback credential bridge and explicitly shared browser sessions |
| [`reify-telemetry`](crates/reify-telemetry) | Opt-in OTLP traces and metrics, plus Prometheus exposition |
| [`reify-cli`](crates/reify-cli) | Developer commands, gateway lifecycle, benchmark, installer, and profile downloads |
| [`reify-bindings`](bindings/common) | Shared native binding validation and runtime boundary |
| [`reify-python`](bindings/python) | PyO3 and maturin package |
| [`reify-node`](bindings/node) | NAPI-RS package and TypeScript declarations |

The gateway uses in-process mount and response caches. A restart discards cached
generations. Mount tokens route requests within one server instance. They are
not client authentication. For shared agents, use scoped bearer identities with
`reify serve --tenant-tokens PATH`; credentials, cookies, mounts and response
caches are isolated by tenant. See [tenant setup and limits](TENANCY.md).
Keep the gateway on loopback or behind a secure access boundary with an
appropriate outbound network policy.
Authorized tools can send upstream mutations.

The shared transport validates certificates and limits work through admission
and deadlines. Redirects, ambient proxies, automatic cookies, and decompression
are disabled. QUIC early requests require explicit anonymous, replay-safe
provenance. See [the transport design](TRANSPORT_DESIGN.md) for the exact policy
and [the state design](STATE_DESIGN.md) for ownership and capacity limits.

Reify is a native service. The repository does not supply a Cloudflare Workers
or WebAssembly deployment adapter. Background drift recovery attempts live
discovery after eligible failures. It cannot guarantee that a changed upstream
API will remain compatible with a previously generated tool.

## Develop and verify

Run the required workspace gates from the repository root:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
python scripts/test_dist.py
```

Tests include local HTTP, TLS, QUIC, and malformed-input fixtures. Some browser
and release benchmarks are opt-in. See [hardening and Rust API migration](HARDENING.md),
[validation](VALIDATION.md),
[performance measurements](PERFORMANCE.md), and [distribution verification](DISTRIBUTION.md#verify-a-local-package).

Rust workspace tests do not build and exercise the installed Python and Node
packages. With Python 3.10+, Node 24.12+, npm, and Rust available, run:

```sh
scripts/verify-bindings.sh
```

On November 29, 2026, this verifier passed 15 shared Rust binding tests, all 12
Python tests against both the installed wheel and an offline source-archive
rebuild, and all 11 Node tests against the packed and installed native addon on
Node 24.12.0 and CPython 3.14. Generated TypeScript declarations matched and
strict TypeScript checks passed. These package checks used development builds on
Linux x86-64. See the [binding contract](bindings/README.md) for supported APIs
and the [benchmark guide](BENCHMARKS.md) for the separately verified release CLI.

## Contribute

Use the [contributor guide](CONTRIBUTING.md) for a 10-minute signed-profile
walkthrough, framework example conventions, and required checks. Pick one of
[12 starter issues](GOOD_FIRST_ISSUES.md), or browse the
[examples index](examples/README.md). Profile requests and reproducible bug
reports have dedicated GitHub issue forms.

## License

Reify is available under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.
