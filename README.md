# Reify

**Reify turns websites and API specifications into typed MCP tools.**

Give Reify a URL and a goal, such as `search stories`. Its local Rust gateway
describes the available tools with JSON Schema, validates each call and returns
the result. Once Reify knows the API, it can call it directly over HTTP.

Reify first checks 25 embedded profiles covering 40 read operations. These
profiles load offline. For other sites, it looks for an API specification,
server-rendered content or embedded data. When a site needs JavaScript, Reify
can launch Chromium to observe requests and discover multi-step workflows.

Document text and non-JSON response text are framed in `<untrusted-upstream-content>`.
Credentials remain in tenant-scoped process memory, separate from tool schemas.
The disk-profile cache checks public URLs, bindings, and literals and rejects
tool sets with declared authentication keys.
Upstream `404` / schema drift triggers passive background self-healing. Live API execution still requires network access and any credentials expected by the upstream service.

See the [documentation index](docs/README.md) for setup, API contracts,
architecture, verification, and performance reports.
The [0.2.10 release verification](docs/verification/release-0.2.10/README.md)
records the release checks, client compatibility and current support limits.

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

Replace `claude` with `codex`, `cursor` or `opencode` for those agents.
Codex reads `.codex/config.toml` in trusted projects. To use the gateway
across projects, run `reify install --agent codex --global`. Windsurf uses
user-scoped configuration. Run `reify install --agent windsurf --global`.
`install` updates the client configuration. Start the gateway separately with
`reify serve`. The gateway supports MCP revisions `2026-07-28`, `2025-11-25`,
`2025-06-18`, and `2025-03-26`. The latest revision requires its routing metadata;
older revisions use their standard request format. See the
[CLI guide](crates/reify-cli/README.md) for
configuration paths, protocol details, and troubleshooting.

An ordinary client initially sees `reify` and `reify_call`. Call `reify` with a
site URL, then call `reify_call` with the returned `mount`, a returned tool name
such as `primaryToolName`, and an `arguments` object matching that tool's
`inputSchema`. This works without adding a mount header or changing the client
configuration after bootstrap. The dispatcher validates the selected schema at
runtime. Advanced clients can supply the mount token in request metadata or a
`Reify-Mount` header to list and call the compiled definitions directly.

The [distribution guide](DISTRIBUTION.md) covers release archives for Linux,
macOS, and Windows, checksum verification, the generated Homebrew formula,
and containers. Download CLI archives from [GitHub Releases](https://github.com/qvost/reify/releases)
or use the source installation above.
Native Python and TypeScript packages have [separate build instructions](bindings/README.md).
The release workflow also builds Python `abi3` wheels and native Node packages
for five targets, records them in `bindings.json`, and checks their SHA-256
digests before attaching them to a GitHub release. It does not publish to PyPI
or npm.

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

If you have a public OpenAPI 3.x or Swagger 2.0 JSON URL, set `SPEC_URL` to it.
To start from a page that links to `openapi.json` or `swagger.json`, set
`PAGE_URL` and use `--deep`. These commands list tools without executing them.

```sh
reify --fresh call "$SPEC_URL" --goal 'list items' --list
reify --fresh --deep call "$PAGE_URL" --goal 'list items' --list
```

The [HTTP probe](crates/reify-probe/README.md#zero-browser-ssr-fast-path)
can read anonymous, same-origin specifications up to 1 MiB without Chromium.
Use a URL without a query or fragment. Linked specifications count toward the
three-link limit. For [nullable filters](crates/reify-synth/README.md#openapi-contracts),
omit optional values and send concrete values for required fields.

The [discovery benchmark](scripts/benchmark-openapi-discovery.py) runs eight
local cases with Chromium unavailable. It checks the tool listing, exact HTTP
requests and returned data for both commands.

For sites that need browser discovery, install Chrome or Chromium separately
and select its executable when necessary.

```sh
reify --chromium /absolute/path/to/chromium --fresh https://example.com 'read page'
reify --chromium /absolute/path/to/chromium probe https://example.com > capture.json
```

`REIFY_CHROMIUM_PATH` also selects the executable. `--fresh` bypasses cached
profile selection and invokes live discovery. Discovery can read server-rendered
documents, observe API exchanges, or infer tools from browser interactions.
Sites with unsupported protocols, anti-automation measures, or unobserved
operations may not produce a usable tool.

Managed Chromium requests its platform sandbox by default. This changes the
previous unconditional `--no-sandbox` launch. Use a non-root account and a browser
supported by your operating system's sandbox policy. Startup failures do not
trigger a retry with weaker protection. An operator can explicitly disable the
browser sandbox with `--chromium-sandbox disabled` or
`REIFY_CHROMIUM_SANDBOX=disabled`, which reduces protection from hostile pages.
An explicit CLI value overrides the environment. See the
[deployment requirements](DISTRIBUTION.md#chromium-sandbox-requirements).

The goals `read page`, `read document`, `read webpage`, and
`inspect page` preserve the requested document. Browser discovery skips active
page controls for these goals, and incidental API traffic cannot replace the
document reader. API profiles and cached API plans cannot override these goals;
valid cached document readers remain reusable.

The v0.2 discovery controls are opt-in:

- `--deep` follows up to three high-signal same-origin pages at depth one.
- `--allow-api-host HOST` permits read-only discovery on an exact public API host
  or an explicit `*.domain` suffix. Repeat the flag for additional hosts.
  Cross-origin requests use a separate HTTP client without page cookies,
  Authorization, CSRF, or API-key headers. The flag does not permit mutations.
- `--render-search` renders a public HTML search response when its results need
  client-side JavaScript. Rendering has a twelve-second cap. An observed search
  that still contains an unfinished JavaScript shell returns an MCP tool error
  and a nonzero CLI exit status. Any retained partial page is marked untrusted.

For example, discover and run the Python documentation search:

```sh
reify --fresh --render-search call https://docs.python.org/3/ \
	search_3_html '{"q":"rust"}' --goal 'search Python documentation'
```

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

`reify serve` enables browser pooling by default. Use
`reify serve --warm-browser=false` to disable it. The pool reuses one Chromium
process and gives each probe a fresh incognito context. Browser-backed probes run
one at a time; the process is recycled after 100 probes or 60 seconds idle.

Diagnostic captures can contain sensitive headers and bodies. Use the
[Chrome companion](extension/README.md) and [local bridge](crates/reify-bridge/README.md)
to share a browser session explicitly. A website cookie does not become an API
token for a different origin.
The companion popup accepts a loopback host and port, including `[::1]`, and
explicit origin-scoped Authorization and CSRF headers. Bridge tokens use session
storage by default; device persistence requires opting in.

## Reproduce the benchmark

The latest [runtime measurement, December 11, 2026](docs/performance/measured-runtime-2026-12-11.md)
compares a frozen current baseline with a document-formatting optimization. Both
builds identify as v0.2.9. Five alternating pairs completed 32,000 useful calls
with zero errors: 12,000 mixed calls and 20,000 cached large-document calls,
covering JSON and SSE.

| Cached large-document metric | Current baseline | Formatting optimization | Reduction |
| --- | ---: | ---: | ---: |
| Median gateway CPU per call | 0.345 ms | 0.285 ms | 17.4% |
| Pooled complete-call p50 | 0.625 ms | 0.550 ms | 12.0% |

These gains apply to the measured synthetic cached-document workload. No general
mixed-throughput or production speedup was demonstrated. The report retains two
mixed-stratum guard signals and a separate 2,000-call paced investigation,
excluded from the scored total. See the [paired analysis](docs/performance/evidence/measured-runtime-2026-12-11/result-analysis.json)
and [evidence archive](docs/performance/evidence/README.md).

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

The v0.2 integration was measured on December 4, 2026, from code commit
`17465cffd8068e7a72bf6060ce63dc37e65b785d` on Linux x86-64 with 16 logical CPUs and
Chrome/156.0.8078.4. The `24,365,296`-byte Fat-LTO binary and
installed executable have matching SHA-256
`fe3ca04b291c2b3533e656c375221682da1f8baaead3e6645f305f6a67cb4294`.

All three suites used five alternating trials, twenty warm tasks per trial, and
100 ms pacing outside timing. An independent audit checked raw samples, output
hashes, request counts, schema cases, and source digests. All 900 output pairs
matched, with zero benchmark errors.

| Suite | Checked pairs | Reify warm p50 (ms) | Chromium warm p50 (ms) |
| --- | ---: | ---: | ---: |
| `catalog-v1` | 100 | 0.588 | 2.194 |
| `multi-app-v1` | 400 | 0.791 to 2.450 | 1.176 to 7.804 |
| `corpus-v1` | 400 | 0.388 to 0.867 | 1.343 to 2.722 |

Ranges span fixtures within each suite. Catalog warm p95 was 0.801 ms for Reify
and 2.798 ms for Chromium; discovery context was 256 and 536 tokens respectively.
The [v0.2 benchmark record](BENCHMARKS.md#v02-integration) includes all fixture
p95s, five-trial medians and ranges, digests, live checks, and evidence paths.
These local observations do not establish a general speedup. The separate process
sample did not isolate the warm latency limiter, so a causal performance claim
remains inconclusive.

The [December performance campaign](docs/performance/README.md) records later
changes to rendered search, records, remote CLI calls, and synthesis. It also
records rejected candidates, exact measurement scopes, and remaining coverage
gaps. Those results are separate from the v0.2 benchmark above.

## Check completion on public sites

The [public-site evaluator](SITE_EVALUATION.md) checks named read-only tasks
through an explicit CLI executable. It checks the expected tool, discovery mode,
and useful result data. Profile execution and fresh discovery have separate
totals. An incomplete result or document fallback cannot pass an API-search task.

```sh
python3 scripts/eval_sites.py --binary ./target/debug/reify --list
python3 scripts/eval_sites.py --binary ./target/debug/reify --allow-network \
	--output-dir /tmp/reify-sites-run
```

The output directory must be new. Reports retain assertions, failure reasons,
revision and binary digests without saving raw upstream content. Public-site
outcomes describe the observed run and can change with upstream behavior.

## Use streaming, workflows, and community profiles

The implemented capabilities have separate contracts and executable examples:

| Capability | Contract |
| --- | --- |
| SSE and WebSocket subscriptions | [Streaming](STREAMING.md): bounded subscriptions, message schemas, cancellation, and supported protocols |
| Multi-step JSON API workflows | [Workflows](WORKFLOWS.md): typed JSONPath extraction, sequential calls, one deadline, and partial-progress results |
| Native Python and TypeScript APIs | [Bindings](bindings/README.md): in-process synthesis, direct public-URL probes, workflow execution, and transport functions |
| Signed community profiles | [Community profiles](COMMUNITY_PROFILES.md): `reify pull`, scoped Ed25519 trust, expiry, revisions, offline loading, and a [local registry example](examples/community-profiles/) |

Discovery automatically synthesizes multi-step workflow macros when adjacent
successful REST exchanges reuse response values in later request fields with
related names. These `workflow_*` tools bind intermediate results and expose the
remaining inputs in one typed tool call.

Python and Node probes make one public HTTP(S) HTML GET without Chromium. They
reject private addresses, redirects, and URL credentials, disable ambient proxies,
and have a maximum 20-second deadline. Binding workflows share one deadline across
preparation, worker queue time, and every step. Public binding errors redact URLs,
credentials, and response bodies.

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
cargo test --workspace --offline
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo fmt --all -- --check
python3 scripts/test_panic_guards.py
python3 scripts/test_dist.py
python3 scripts/test_eval_sites.py
```

The [December 11 verification receipt](docs/performance/evidence/measured-runtime-2026-12-11/final-verification.json)
records 1,319 workspace tests passed, zero failures, and 34 ignored opt-in tests.
Workspace all-target Clippy with warnings denied and formatting passed. The
ignored public-network and general browser suites were not executed by that
workspace run.

Tests include local HTTP, TLS, QUIC, and malformed-input fixtures. Some browser
and release benchmarks are opt-in. See [hardening and Rust API migration](HARDENING.md),
[validation](VALIDATION.md),
[performance measurements](PERFORMANCE.md), and [distribution verification](DISTRIBUTION.md#verify-a-local-package).

Rust workspace tests do not build and exercise the installed Python and Node
packages. With Python 3.10+, Node 24.12+, npm, and Rust available, run:

```sh
CARGO_NET_OFFLINE=true bash scripts/verify-bindings.sh
```

On December 4, 2026, this verifier passed 29 shared Rust binding tests, all 16
Python tests against both the installed wheel and an offline source-archive
rebuild, and all 15 Node tests against the packed and installed native addon on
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
