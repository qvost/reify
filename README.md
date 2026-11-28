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

The following Sprint #3 release verification comes from that guide (November 28,
2026, Linux x86-64, 16 logical CPUs, `HeadlessChrome/156.0.8078.4`, Fat-LTO
executable SHA-256 `3a4be58e...`). Both suites ran cleanly with zero errors:

**1. `catalog-v1` (5 alternating trials, 100 timed warm calls per side):**

| Metric | Reify HTTP MCP | Scripted Chromium and DOM constraints |
| --- | ---: | ---: |
| Cold readiness p50 | 1592.339 ms | 82.992 ms |
| Warm dispatch p50 / p95 | 0.627 ms / 0.840 ms | 2.475 ms / 3.062 ms |
| Discovery context, `cl100k_base` tokens | 269 | 536 |
| Input classification | 100.0% (100/100) | 100.0% (100/100) |

**2. `multi-app-v1` (`--suite multi-app`, 3 alternating trials × 10 warm tasks per app):**

| Fixture | Output match | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |
| --- | :---: | ---: | ---: | ---: | ---: |
| `shop-v1` (REST + array compaction + mutation) | true | 2589 | 79177 | 3.599 / 5.062 | 12.378 / 16.949 |
| `tracker-v1` (GraphQL introspection + query + mutation) | true | 1470 | 170 | 0.930 / 1.374 | 2.786 / 3.870 |
| `booking-v1` (Multi-step flight booking workflow) | true | 823 | 342 | 1.384 / 2.255 | 3.956 / 4.533 |
| `docs-v1` (Static HTML + Cloudflare XOR email) | true | 668 | 686 | 1.554 / 2.083 | 1.015 / 1.415 |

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

On November 28, 2026, this verifier passed 15 shared Rust binding tests, all 12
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
