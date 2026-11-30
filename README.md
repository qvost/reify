# Reify

**Compile live websites into typed MCP tools — no brittle CSS selectors, no DOM bloat.**

Most web agents burn tens of thousands of tokens clicking through rendered HTML. Reify inspects network traffic, hydration state, OpenAPI specs, and GraphQL schemas to synthesize strict JSON-Schema MCP tools, then executes them directly over bounded HTTP/2 and HTTP/3 from a local Rust gateway.

**How discovery works (3 tiers):**
1. **Instant embedded profiles:** 25 curated profiles (39 read operations) mount with zero browser or network overhead.
2. **Zero-browser SSR & schema synthesis:** Extracts Next.js, Nuxt, and Remix hydration payloads plus same-origin OpenAPI 3.x / Swagger 2.0 specs without launching a browser.
3. **Managed Chromium CDP capture:** Falls back to headless Chromium for debounced SPA inputs, GraphQL, SSE, WebSockets, shadow DOM, and multi-step `workflow_*` macro synthesis.

Extracted outputs are framed in `<untrusted-upstream-content>`, credentials stay isolated from tool schemas and caches, and upstream `404` / schema drift triggers passive background self-healing. Live API execution still requires network access and any credentials expected by the upstream service.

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

The final Fat-LTO release verification was measured on November 30, 2026, from
code commit `e243e52d0cacbf14945febed34a02b401b8360e3` on Linux x86-64 with 16
logical CPUs and Chrome/156.0.8078.4. The `24,216,304`-byte release binary and
installed executable have SHA-256
`08444f1d739ce4570f58a1e447d5cef940c58edc240534c98f2c198a7836396f`. The raw
Cargo.lock SHA-256 is
`cc824f9881426e430e0f500a4a67fcec5684ef0cf6e682df05e61aa234e921f9`.

All three benchmark suites used five alternating trials, twenty warm tasks per
trial, and 100 ms pacing outside timing. They exited 0 with zero errors and
matching outputs for all 900 checked pairs.

| Suite | Checked pairs | Warm p50 / p95 (Reify vs DOM) | Output parity | Errors | Report SHA-256 |
| --- | ---: | --- | ---: | ---: | --- |
| `catalog-v1` | 100 | `0.532 / 0.785 ms` vs `2.559 / 3.146 ms` (`224` vs `536` tokens) | 100% | 0 | `f3718e184fc8a97102a6bd5851833fb0b8488d05c541e26243eb4af7ec5bde7a` |
| `multi-app-v1` | 400 | `0.797–2.554 ms` vs `1.329–7.739 ms` (`shop-v1`: `1,807` vs `79,177` tokens) | 100% | 0 | `12eae49e404e9c1cb2ffbca187cff72c9af94449485baf89ead499d2519a372b` |
| `corpus-v1` | 400 | `0.516–0.844 ms` vs `2.164–2.903 ms` | 100% | 0 | `a6ebec526fd6a75949e4236ebe6d480b3cc0157ae7d772b2f59fdd3ea7b531f8` |

The [benchmark guide](BENCHMARKS.md#final-hardening-release) records the audited
latencies, fixture and harness digests, live checks, and output locations. These
controlled local fixtures do not establish performance on arbitrary websites.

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

On November 29, 2026, this verifier passed 22 shared Rust binding tests, all 14
Python tests against both the installed wheel and an offline source-archive
rebuild, and all 14 Node tests against the packed and installed native addon on
Node 24.12.0 and CPython 3.14.10. Generated TypeScript declarations matched and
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
