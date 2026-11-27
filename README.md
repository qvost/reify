# Reify

**Turn any live website into a typed, stateless MCP server in seconds.**

No pre-existing OpenAPI specs. No manual MCP server code. No slow browser screenshot loops.

```
Agent ("Check flights on airline.com")
   │
   ▼
[1. Edge Cache Lookup] ──► Hit (<10ms) ──► Stateless MCP Endpoint
   │ (Miss)
   ▼
[2. Headless Sniffer (Probe)] ──► Strips 99% static noise, captures real XHR/GraphQL frames
   │
   ▼
[3. Schema Compiler (Synth)] ──► Infers JSON Schemas, extracts auth, compiles 3–5 task tools
   │
   ▼
[4. Hot-Mounted Edge MCP Server] ──► Serves stateless 2026-07-28 HTTP MCP; auto-heals on drift
```

---

## The Problem

Giving an AI agent access to the web currently forces a bad trade-off:

1. **Static MCPs don't scale.** Someone has to manually write, host, and maintain a server for every internal portal or service. Loading dozens of static MCP servers dumps 30,000–50,000+ tokens of schema bloat into the agent's context window before it even starts.
2. **Browser-use agents are too slow.** Running headless Chrome to take screenshots, parse DOM accessibility trees, and guess coordinates takes 15–30 seconds per step, burns expensive VLM tokens, and collapses whenever CSS classes shift.

**The Insight:** 95% of modern web apps are thin frontends talking to structured internal XHR, Fetch, or GraphQL endpoints. Instead of making an agent parse pixels, Reify sniffs the underlying wire traffic and compiles a task-scoped, typed MCP server on the fly.

---

## Quickstart

### Install from source

```bash
cargo install --path crates/reify-cli
```

### 1. Compile any site on demand

```bash
reify https://news.ycombinator.com "search stories and read comments"
```

Output:
```text
✓ Probed https://news.ycombinator.com in 680ms (dropped 43 static assets, captured 3 API frames)
✓ Synthesized 3 task-scoped MCP tools in 14ms:
    • search_stories(query: string, tags?: string) -> json
    • get_story_comments(id: integer) -> json
    • get_top_stories(limit?: integer) -> json

✓ Mounted Stateless 2026-07-28 MCP Server:
    Endpoint: http://127.0.0.1:8080/mcp
    Blake3 Cache Key: 4f8a129d8b74c2...
```

### 2. Run the Long-Lived MCP Gateway

```bash
reify serve --host 127.0.0.1 --port 8080
```

Agents connect once to `http://127.0.0.1:8080/mcp` with a single bootstrap meta-tool:
```json
{
  "name": "reify",
  "arguments": {
    "url": "https://any-site.com",
    "goal": "search products and get prices"
  }
}
```

The gateway checks its content-addressed cache (<10ms). On a cache miss, it explores the site, compiles 3–5 dedicated tools, and returns the mounted tools directly to the agent.

### 3. Inspect Captured Wire Traffic (Diagnostic Mode)

```bash
reify probe https://example.com
```

### 4. Execute a Synthesized Tool from CLI

```bash
reify call https://news.ycombinator.com search_stories '{"q": "rust"}'
```

### 5. Share an Authenticated Browser Session

Load the [Shaligram Reify Chrome companion](extension/README.md) unpacked, run
`reify bridge`, and connect the popup with your bridge token. **Bridge Current
Tab** shares the tab's cookies for up to one hour. Run the gateway with the same
`REIFY_BRIDGE_TOKEN` to use those sessions for probing and tool execution; revoke
individual origins from the popup. The companion guide includes the full setup.

### 6. Mount an Embedded Wire Profile

```sh
reify profiles
reify https://news.ycombinator.com 'search stories'
reify --fresh https://news.ycombinator.com 'search stories'
```

Eight embedded profiles provide 16 typed API tools and skip browser/network
discovery for matching domains and goals. `--fresh` (alias `--no-profile`) forces
live discovery. The [profile guide](crates/reify-core/src/profiles/README.md)
documents the catalog, API authentication, and timing measurements.

---

## Architecture

Reify's engine is organized across seven Rust crates, with native language
adapters and a shared binding boundary under [`bindings`](bindings/README.md):

| Crate | Responsibility |
| :--- | :--- |
| [`reify-core`](crates/reify-core) | Domain types, Blake3 content-addressed keys, and the stateless **2026-07-28 Streamable HTTP MCP** protocol implementation. |
| [`reify-transport`](crates/reify-transport) | Bounded per-origin HTTP/2 and native HTTP/3 pools, validated TLS, replay-safe QUIC early requests, streamed bodies, and shared execution deadlines. Used by SSR pages, presentation scripts, and tool execution. |
| [`reify-probe`](crates/reify-probe) | Direct Chrome DevTools Protocol (CDP) client over WebSocket. Discards static assets (images, CSS, fonts, audio, video) and third-party trackers (Segment, Datadog, Google Analytics) at the network socket layer. Captures raw XHR, Fetch, and GraphQL frames with session cookies and CSRF tokens. |
| [`reify-synth`](crates/reify-synth) | Algorithmic path clustering (`/items/{id}`), deterministic JSON Schema Draft 2020-12 type induction, optionality inference, and goal-directed tool pruning (strictly 3–5 tools to prevent context bloat). |
| [`reify-server`](crates/reify-server) | High-performance `POST /mcp` handler with `Mcp-Method` / `Mcp-Name` routing, streaming support, and in-memory Blake3 store. Proxies tool calls upstream and passively monitors status codes (`401/403` auth drift, `404/400` schema drift) to trigger background re-synthesis before agents fail. |
| [`reify-bridge`](crates/reify-bridge) | Loopback session bridge (`127.0.0.1:9099`) for explicit credentials and user-shared Chrome sessions. |
| [`reify-cli`](crates/reify-cli) | Production CLI providing `reify`, `reify bench`, `reify install`, `reify pull`, `reify profiles`, `reify serve`, `reify probe`, `reify call`, and `reify bridge`. |

---

## Key Technical Decisions

### The 2026-07-28 Stateless Streamable HTTP MCP Spec
Legacy MCP implementations required persistent WebSocket connections, sticky sessions, or Redis backplanes. Reify uses the July 2026 stateless specification:
- Single entrypoint: `POST /mcp`
- Headers: `Mcp-Method: tools/call`, `Mcp-Name: <tool>`, `Mcp-Stream: true|false`
- Edge caching directives: `Mcp-Cache-Scope: domain|task`, `Mcp-Ttl-Ms: <ms>`
- Fully edge-compatible: Runs on serverless edge runtimes, Cloudflare Workers, or native local binaries with zero persistent session overhead.

### HTTP/2 and HTTP/3 transport

TCP connections negotiate HTTP/2 when supported. Certificate-validated HTTPS
responses can advertise same-port HTTP/3 through Alt-Svc. Eligible bodyless calls
then reuse a native QUIC connection; bounded pre-dispatch negotiation can fall
back to TCP. Uploads retain the HTTP/2 path. Redirects, cookies, decompression,
ambient proxies, and implicit network retries are disabled in the shared engine.

Cold QUIC calls interleave supported DNS families with two owned attempts and
100ms start spacing. One selected transport sends the request; losing handshakes
cannot publish resumption tickets. Each client pool caps pending, live and
draining native connections together at 320; local pressure permits TCP fallback.

System DNS uses one 64-job admission authority across clients and runtimes.
Queued/running lookups and retained successful results keep their slots after
caller cancellation. Local DNS pressure can reuse an existing H2 connection;
newly rejected lookups return typed capacity errors. OS resolver behavior is
retained; this is a work-count bound, not a byte or latency guarantee.
Native IPv6 URLs keep their bracketed HTTP authority while DNS and TLS use
the bare IP identity; literal IPv6 does not consume system-DNS admission.

TCP establishment shares one process-wide 256-operation quota across clients
and origins. Its slot follows the connector when Hyper continues it in the
background after a request or client ends. Cold pressure fails immediately with
a typed capacity error; ready pooled H1/H2 connections remain usable. This
counts pending connector operations, including their DNS/TCP/TLS stages, rather
than all live sockets. Established pools retain their existing limits.

QUIC 0-RTT requires explicit anonymous provenance, a body-absent GET/HEAD/OPTIONS,
no query or URL credentials, and an allowlist of nonsensitive headers. TLS tickets
are single-use and scoped to an origin and its remembered HTTP/3 settings. A
rejected early request or HTTP 425 can receive one confirmed replacement;
uncertain mutations are never replayed. Responses retain original deadlines and
stream leases through completion or cancellation. See [the transport design](TRANSPORT_DESIGN.md)
and [verification record](VALIDATION.md) for limits and protocol fixtures.

### WebSocket and SSE subscriptions

Live discovery captures EventSource events and sent/received WebSocket JSON
messages. Synthesized WebSocket tools expose ordered initialization arguments
and an inferred message `outputSchema`; MCP calls can stream typed notifications
over SSE or return a bounded structured result. Upgrades use the shared transport
with TLS verification, explicit credentials, cancellation, and capacity limits.
See the [subscription contract](STREAMING.md) for invocation examples, bounds,
and supported protocol scope.

### Workflow macro chaining

Compile an explicit sequence of existing HTTP JSON tools into one MCP tool with
`reify`'s optional `workflow` recipe. Steps pass typed JSONPath selections into
later path, query, or body arguments. Each macro gets an isolated mount, one
bounded execution deadline, and a fail-fast result with partial-progress evidence.
Earlier writes cannot be rolled back. See [WORKFLOWS.md](WORKFLOWS.md) for the
executable recipe, protocol contract, limits, and verification commands.

### MCP resources and prompts

Mounted document tools expose resource listings and reads, including
`reify://<domain>/content`, `reify://<domain>/links`, and page-specific views.
Prompt listings and retrieval provide inert task templates tailored to the
compiled tools, with warnings for mutations. Private catalogs are prepared once
per application generation; IDs, remaining TTLs and metadata are written per request.

### Native Python and TypeScript bindings

Use core target/cache-key operations, schema induction, capture-to-tool synthesis,
workflow compilation, request rendering, and bounded HTTP transport directly in
Python or Node. The source scaffolds include a PyO3/maturin `abi3` wheel package,
a NAPI-RS addon with generated TypeScript declarations, and tests against installed
artifacts and local HTTP servers. See the [binding contract and build guides](bindings/README.md)
for exact APIs, runtime ownership, limits, and supported scope.

### Signed community profiles

Use `reify pull <domain> --registry <HTTPS-directory-URL>` to install signed JSON
HTTP plans beyond the 25 embedded profiles. A local trust file scopes each
Ed25519 key to exact website domains and approved API origins. Installed plans
work offline at mount time, with expiry, revision rollback checks, atomic storage,
and ordinary MCP validation/execution. Registries and production keys are
explicitly configured. See [COMMUNITY_PROFILES.md](COMMUNITY_PROFILES.md) for
trust setup, publisher tooling, supported plans and reproducible verification.

### Amortized Zero-Latency (<10ms)
The first agent to access a site pays a ~1–2s probe and compilation cost. Every subsequent agent request hits Reify's content-addressed Blake3 cache in `<10ms`.

### Passive Drift Detection & Self-Healing
Reify proxies tool executions upstream. If an internal API changes its schema or returns `400/404`, Reify flags schema drift, initiates an asynchronous re-probe in the background, and hot-swaps the updated tool definitions into cache without interrupting running agents.

---

## Reproducible benchmark

Compare the production MCP path with an actual Chromium form baseline using a
versioned local catalog fixture:

```sh
cargo build --locked --release -p reify-cli
./target/release/reify bench --output-dir /tmp/reify-bench-run
./target/release/reify bench --format json > /tmp/reify-bench.json
```

The command measures cold readiness, warm dispatch, actual `cl100k_base` context
tokens, and held-out input-schema classification. A new output directory receives
JSON evidence and Markdown tables from the same run. Every timed call must return
the complete expected result and reach the upstream exactly once. Chromium is
required; failures never become successful timing samples. See
[BENCHMARKS.md](BENCHMARKS.md) for measurement boundaries, baseline definitions,
reproduction, and limitations. This controlled fixture is not a global ranking.

## Testing & Quality

Run the comprehensive unit and integration test suite:

```bash
cargo test --workspace
```

Run lints and formatting checks:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The workspace includes local HTTP, TLS and QUIC fixtures. Release benchmarks are opt-in;
see [VALIDATION.md](VALIDATION.md).
The performance audit and scoped release measurements are in
[PERFORMANCE.md](PERFORMANCE.md).

---

## License

MIT OR Apache-2.0
