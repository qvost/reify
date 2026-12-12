# reify-server

`ReifyServer::new(Arc<ProbeEngine>, Arc<SynthEngine>)` constructs a server without
starting tasks or requiring a runtime. `router()` returns an Axum router for
embedding or in-process tests. `serve(SocketAddr)` binds a Tokio TCP listener.
Cancellation drops the listener; dropping the final server/router owner also
aborts the healing worker and its in-flight browser jobs.

```rust,no_run
use std::sync::Arc;
use reify_server::ReifyServer;
use reify_probe::ProbeEngine;
use reify_synth::SynthEngine;

# async fn run() -> Result<(), reify_core::ReifyError> {
let server = ReifyServer::new(Arc::new(ProbeEngine::new()), Arc::new(SynthEngine::new()));
server.serve("127.0.0.1:8080".parse().unwrap()).await?;
# Ok(())
# }
```

One server can isolate named tenants using `X-Reify-Tenant` behind a trusted
authenticating intermediary or scoped bearer identities provisioned with
`with_tenant_tokens` / CLI `--tenant-tokens`. Each namespace owns its application
credentials, cookies, mount tokens, response cache and recovery state. See
[tenant configuration and adversarial tests](../../TENANCY.md) for the identity
contract, companion setup and limits. Mount selection tokens do not replace
caller authentication. No target-network restrictions are imposed beyond
HTTP(S): this supports local development APIs as well as live public sites. Hosts
must impose their own target-access policy for untrusted callers.

## Stateless routing

POST `/mcp` requires `Content-Type: application/json`. If supplied, `Accept` must
allow `application/json` or `text/event-stream`. Requests after initialization
require `MCP-Protocol-Version` with a supported revision. For `2026-07-28`, each
request also requires `Mcp-Method` and matching body version metadata. Tool calls
additionally require a matching `Mcp-Name`; Base64 sentinel names are decoded
before comparison. Revisions `2025-11-25`, `2025-06-18`, and `2025-03-26` allow
those method, name, and body-version mirrors to be omitted. Supplied mirrors
must still agree with the request.
Malformed/duplicate routing headers produce HTTP 400 / `-32020`; unsupported
matching header/body revisions produce `-32022` with supported versions. Parse
errors use `-32700`, malformed requests `-32600`, invalid parameters `-32602`, and
unknown methods HTTP 404 / `-32601`. The request body limit is 1 MiB.

Origins are denied by default when present, preventing unintended browser-origin
access. Configure canonical origins with `with_allowed_origins` before cloning the
server. This validates origins; it does not add cross-origin browser CORS grants.
Non-browser clients can omit Origin. GET/DELETE `/mcp` receive HTTP 405.

The server negotiates JSON or SSE responses from `Accept`. Observed SSE and
WebSocket subscriptions use the same mounted `tools/call` route; WebSocket
messages have inferred output schemas and structured final results. See the
[subscription contract](../../STREAMING.md) for examples, limits, cancellation,
and supported protocols. All successful results include server identity
in `_meta["io.modelcontextprotocol/serverInfo"]`. `server/discover` advertises modern
versions and tools capability. `initialize` accepts a supported body protocol
version and returns that revision and the server capabilities. It does not create
a connection session. Authenticated `notifications/*` messages without an `id`
receive an empty HTTP 202 response. The gateway acknowledges these notifications
without executing a tool or allocating tenant state. `ping` returns an empty
result object. Requests that invoke tools still require a non-null identifier.
See [Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
and [versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning).

An unscoped `tools/list` exposes `reify` first and `reify_call` second. Both
built-ins are available before bootstrap. Bootstrap example:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "reify",
    "arguments": {"url": "https://example.com", "goal": "search flights"},
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}
```

The result's `structuredContent` contains the actual `mount` token, full compiled
`tools` definitions, and `primaryToolName`. An ordinary client calls `reify_call`
with the following argument object, using those returned values:

```json
{"mount":"<returned mount>","tool":"<returned tool name>","arguments":{}}
```

Populate nested `arguments` according to the selected tool's `inputSchema`.
`mount` and `tool` must be nonempty strings. Omitted `arguments` means `{}`;
null, arrays, scalar arguments, and unknown outer properties are rejected. The
generic dispatcher validates the particular compiled schema at runtime. Its own
definition has no fixed output schema or read-only annotation because the target
can mutate. Dispatch shares prepared execution, projection, schema-bound output,
streaming, credential isolation, recovery and redacted diagnostics with direct
calls. Mutations are never automatically replayed. Both built-in names are
reserved and cannot be compiled targets or recursively dispatched.

Advanced clients can pass the opaque token in `params._meta["reify/mount"]` or
the `Reify-Mount` HTTP header on `tools/list` and direct compiled `tools/call`
requests. Both selectors must agree when supplied. On `reify_call`, existing
selectors must also agree with the explicit `mount`; invalid metadata cannot be
bypassed. Token resolution stays in the authenticated tenant. Unknown or expired
mounts fail before upstream execution. `Mcp-Name` checks the outer `reify_call`
name, not its nested target. Scoped lists include both built-ins in the same order,
followed by the compiled definitions. Each request routes independently; there is
no implicit last-used target, connection affinity, MCP session header, or global
listing of mounted credentials/tools.
Refresh a stale mount by calling `reify` again. Tokens remain stable for a cache
key within a tenant during the server's lifetime, including expiry, invalidation/remount, and
successful healing swaps. Cloned servers share a token namespace; independently
constructed servers reject each other's tokens. Treat the returned string as
opaque rather than parsing it as a UUID.

`Mcp-Cache-Scope`, `Mcp-Ttl-Ms`, `Mcp-Stream`, and companion bridge hints are Reify
extensions parsed through core's borrowed header view. Goal-specific mounts use
`task`; mounts without a goal use `domain`. A client hint cannot widen visibility
to `global`. Standard MCP list-result cache scopes remain `private`. HTTP responses
use `Cache-Control: no-store` so intermediary caches cannot share auth-dependent
mounts. Bootstrap/list TTLs describe remaining compiled-app freshness; invocation
HTTP envelope TTLs remain zero. Anonymous GET result hints can reflect upstream freshness; mutation result hints remain zero. Cache hints live in namespaced `_meta`.

For precompiled definitions using `x-mcp-header`, the handler validates statically
reachable annotations, duplicate names, primitive types, encoded strings, and safe
integer mirrors before proxying. Annotations under arrays, composition, definitions,
or conditional schemas are rejected when installing builder results. Generated
synth schemas currently do not emit these annotations.

## Cache concurrency

`ServerStore` uses a short Tokio read/write lock around immutable stored
generations. `get` returns an owned `CachedApp`; `snapshot` shares its Arc, while
`prepared` shares generation-bound validators, ordered execution plans, mirror
annotations, encoded credentials, and compact tool-definition JSON. General
preparation runs on a blocking worker before acquiring the write lock; embedded
profiles reuse their prepared parts. Retired schema and
validator graphs are dropped after unlocking. Repeated list/bootstrap requests
serialize borrowed wire views; tool execution borrows request bodies. This is not
a lock-free algorithm. No cache lock spans probing, synthesis, or upstream I/O.

`BrowserAppBuilder::with_community_profiles` accepts an explicit verified
`Arc<reify_core::profiles::registry::ProfileCatalog>`. Embedded profiles retain
precedence, community matching is exact-domain and expiry-aware, and the mount
TTL is capped by signed validity. Community tools use general preparation;
provenance cannot select the embedded fast path. Fresh requests and live healing
bypass both catalogs. Library construction reads no implicit profile files or
registry URLs. The CLI loads a verified offline snapshot at startup; restart
after installing profiles or changing trust. See the
[community profile contract](../../COMMUNITY_PROFILES.md) for the signed wire
format, configuration, rollback policy, bounds and publisher verification.

Optional local profile caching uses one private coordinator for each store's
lifetime, with one admitted blocking drainer and at most **64 pending intents**
across all cache configurations. Publications and invalidations record those
intents in commit order before releasing the publication mutex. Queued writes
hold weak references, not schema or credential graphs. The drainer checks exact
current-generation selection before and after writing. A retired or dropped
generation erases its old disk row, or disables restoration if cleanup fails.
Filesystem work and disk validation run outside the publication and entries
locks on the blocking worker. Warm prepared reads and memory publication can
continue while optional disk work is stalled.

Callers may observe persistence completion for up to **250 ms**, after releasing
preparation admission. Expiry or cancellation leaves the physical job owned.
Restoration queues behind earlier intents and rechecks its publication/configuration
fence before installation. Only a running restore claims a preparation slot;
waiting loads retain no prepared graph. A restored generation prepares validators,
renderers, mirrors and exports once. Normal server builds do not retry disk after
the store misses. Standalone `BrowserAppBuilder::build` still offloads validated
disk loads using its two existing build slots and skips disk if none is available.

Lock contention, I/O or cleanup failures, discarded mutations, queue/revision
overflow and reconfiguration during unfinished work disable restoration for the
remaining store lifetime. Reconfiguring the same directory cannot clear this
uncertainty. Optional failures preserve successful memory results. This bounds
job and intent counts, not filesystem syscall duration or process bytes. A stalled
job can remain owned after its receipt expires. Failed erasure does not establish
durable revocation across a new process. Named tenants and bearer-authenticated
partitions have no disk cache access.

By default each store retains at most **1,024 installed generations** and admits
**four preparation candidates**, including queued/running workers and completed
candidates awaiting publication. All clones, bootstrap, recovery and trusted
preload writes share those limits. A new key at capacity returns
`ReifyError::CapacityExceeded` without evicting live apps; replacing the same key
and reclaiming expired rows remain possible. Warm reads use neither write quota.
A canceled preparation awaiter leaves its permit with the actual blocking
worker/result. Heavy candidates release admission after destruction/publication.

Embedding API migration: `insert` returns `Result<(), ReifyError>` and
`replace_if_current` returns `Result<bool, ReifyError>` (`Ok(false)` is an obsolete
generation). Handle both results. `ServerStore::with_limits` accepts two
`NonZeroUsize` counts and rejects preparation limits above Tokio's supported
maximum; pass that store to `ReifyServer::with_builder_and_store`. Ordinary trusted
preload definition-validation errors remain installed and surface via `prepared`;
an actual preparation-worker failure returns an error and keeps the incumbent.
These defaults bound counts, not schema/auth bytes or caller-retained snapshots.

Freshness uses monotonic `created_at` and `ttl`, capped by any known credential
expiry. Stale snapshots are not served. New inserts prune unrelated expired
entries. Compiler and recovery results must be fresh both before preparation and
at publication under the writer, before replacing the incumbent or retiring its
document. Expired results return an error and preserve usable target generations.
Public trusted `insert` still accepts intentionally stale input; a stale expected
generation can be recovered with a fresh result. An obsolete recovery remains
`Ok(false)` before result validation/admission. A finite-lived app may naturally
expire after a successful commit.

Per-key weakly held async mutexes merge concurrent bootstrap misses;
waiters check the cache again after acquiring their target's gate. At most 32
cold/fresh mount futures, including gate/build waiters, are admitted per server.
Capacity is claimed before gate creation, so gate retention is bounded too.
Ordinary warm hits bypass this quota; excess cold/fresh work returns
`ReifyError::CapacityExceeded` locally and the usual sanitized bootstrap tool
error over MCP. This default is an initial count policy, not a workload SLA.

Cancellation releases mount admission/gates and drops the probe's browser owner.
The server and CLI production builders hold two live pipeline permits, probe
with their configured budget (30 seconds in the server builder), and transfer
permits into blocking synthesis. Started synthesis keeps its permit until it
actually finishes, including after awaiter cancellation. A separate process-wide
64-owner registry in `reify-probe` retains admission from queued Chromium startup
through physical child/reader/profile cleanup, including canceled probes. Failed
cleanup quarantines its slot until process restart. Custom detached builder work
and browser RSS are outside these count bounds.
Bootstrap and recovery have a cooperative 45-second outer budget, including
preparation/publication. Tokio timeouts do not preempt synchronous custom code
or kill started blocking work. Compiled apps normally live for five minutes.

Core's domain BLAKE3 key includes canonical domain/port plus normalized goal and
excludes path/query/scheme. Wire plans share that compilation scope. Pure document
plans instead include the full canonical page URL, preserving their fixed GET
destination; mount lookup prefers that document entry over a domain fallback.
Preloading via `store()` is a trusted embedding API; supply validated tools and
appropriately scoped auth. Fresh domain publication retires its exact document
entry in the same atomic commit, after admission succeeds. Internal mount receipts
retain their selected generation for bootstrap definitions/metadata even if a
concurrent preload or healer installs a newer generation. Subsequent calls select
the current generation.

Routing identity retains one 32-byte server secret rather than a collection of
historical keys/tokens. The current opaque token is 89 bytes: a version marker,
base64url compilation digest, and full keyed BLAKE3 tag. Fixed-width canonical
decoding and constant-time tag verification precede key lookup. The digest is
public routing data, not encrypted credentials; tokens still do not authenticate
users. Missing/expired generations still require recompilation, while remounting
the same key regenerates the same token. Caller-owned snapshots/clones, request
receipts, unpolled future inputs and arbitrary payload bytes remain outside the
store-owned row/candidate bounds. See [state ownership](../../STATE_DESIGN.md).

The warm-route test times five successful in-process bootstrap cache hits and
checks a median below 10ms. It is a small-fixture smoke budget, not a universal
latency guarantee or a production benchmark. See the root
[performance audit](../../PERFORMANCE.md) for a larger-schema warm route fixture
and [verification record](../../VALIDATION.md) for the latest workspace receipt
and historical environment restrictions.

The [December 11 runtime measurement](../../docs/performance/measured-runtime-2026-12-11.md)
compares frozen current baseline and document-formatting builds, both v0.2.9.
Five alternating pairs completed 32,000 useful calls with zero errors: 12,000
mixed calls and 20,000 cached large-document JSON/SSE calls. On the cached
workload, median gateway CPU fell from 0.345 to 0.285 ms/call, 17.4% lower, and
pooled complete-call p50 fell from 0.625 to 0.550 ms, 12.0% lower. This is a
complete gateway-call measurement, separate from the in-process warm-route
fixture above. Mixed throughput remained admission-limited. Original
mixed-stratum guard signals and a separate 2,000-call paced investigation remain
in the report. No general mixed-throughput or production speedup was demonstrated.

## Proxy execution

`UpstreamProxy` reuses a Reqwest connection pool with Rustls HTTPS, a five-second
connect timeout, and a 20-second total request timeout. `rustls-tls` extends the
requested JSON-only feature set because live HTTPS targets require a TLS backend.
System proxies and automatic redirects are disabled. Redirect responses are
returned as tool errors, so credentials cannot follow a redirect to a different
origin. Mutations are never automatically retried.

The proxy uses synth's validated renderer: path arguments are single encoded
segments, query names use the compiled mapping (including repeated values), and
`"{body}"` substitutes a complete typed JSON value. Invalid tool arguments fail
before network access. Required credential keys must resolve, and expired auth
is rejected. Cookies are sorted and joined using cookie syntax; Authorization,
custom API keys, and CSRF headers are marked sensitive. Conventional CSRF cookie
names map to `x-csrf-token`/`x-xsrf-token`. Invalid names/values, header injection,
Cookie separators, and reserved hop-by-hop/routing/body headers are rejected.

Responses are bounded to 4 MiB, read incrementally, and decoded as JSON when
possible, otherwise UTF-8 text with replacement for invalid sequences. Empty/204
responses become empty text. Upstream failures are tool-level `isError` results;
transport/configuration failures are sanitized tool failures. Core's wire projection
publishes internal JSON blocks as portable text blocks. Anonymous GET responses with explicit upstream cache policy can be reused by the response cache described below.

Known upstream HTTP failures include a namespaced diagnostic in JSON and terminal
SSE tool results:

```json
{"_meta":{"reify/upstream":{"httpStatus":429,"category":"rate_limited"}}}
```

`httpStatus` is an integer from 100 through 599, excluding 2xx responses. `category`
is `authentication` for 401/403, `rate_limited` for 429, `not_found` for 404/410, and
`http_error` for other statuses. Existing metadata and fixed error text remain.
The diagnostic includes no upstream body, headers, URLs, or credentials. Unknown
statuses, successful responses, and HTTP 200 schema failures omit it. Numeric
status records the observed response. It does not establish whether a public
failure is environmental or reproducible.

## HTTP response cache

Each upstream proxy owns a concurrent Moka TinyLFU cache with a 64 MiB weighted
capacity target and a 24-hour retention ceiling. Entries store immutable `Bytes`;
document readers, link extractors, and contact extractors share the fetched HTML.
Wire and document requests have separate keys because their Accept headers differ.
Full URLs, including query strings, distinguish representations.

Only anonymous, bodyless GET requests without required credentials are eligible.
Bridge-backed requests and requests with custom/auth headers always bypass storage.
Responses must be HTTP 200 and carry explicit `max-age`, `s-maxage`, or a valid
ETag. `private`, `no-store`, `Set-Cookie`, all `Vary` responses, malformed policies,
and unsupported cache extensions bypass admission. This deliberately supports a
conservative subset of RFC 9111 rather than claiming complete HTTP cache coverage.
`Age`, apparent age from `Date`, and request delay reduce freshness. `no-cache`
always validates; `must-revalidate`, `proxy-revalidate`, and `s-maxage` disable SWR.

Inside an explicit `stale-while-revalidate` window, callers receive stored bytes
while one background request refreshes that entry. An atomic guard suppresses
simultaneous refreshes and releases on cancellation. ETags become `If-None-Match`;
a matching 304 retains the body and merges policy headers. Failed refreshes never
extend the stale window. Successful mutations invalidate the cache and fence late
fills from requests started before the mutation.

Stored response metadata admits at most **128 fields** (including repeated values)
and **64 KiB of combined name/value bytes**. A larger initial response still
executes under the usual body limits, but bypasses storage and positive freshness hints;
wire SSE does not allocate a cache-fill buffer for it. Every cache insertion
checks this policy. Revalidation checks the effective merged headers before
allocating a new map, counting replacements only once and retiring old Age/Date
fields. Excessive merged metadata evicts the entry and returns a redacted
`ReifyError::ExecutionError`, counted as an upstream failure. JSON and SSE callers
receive a tool error; the next admitted request fetches without the old validator.
An already served SWR result remains usable, while its rejected background
refresh evicts the entry and releases its guard. These are cache-retention bounds,
not network decoder, transport trailer, or whole-process memory limits. See
[hardening checks](../../HARDENING.md#response-cache-metadata) for reproduction.

Compiled calls publish `X-Reify-Cache: HIT | MISS | STALE` and result metadata
`_meta["reify/cache"]`. A synchronously validated 304 reports HIT. Cold wire SSE
requests remain incremental and admit their bodies only after successful bounded
completion; interrupted or oversized streams are never admitted. The MCP HTTP
envelope itself remains non-cacheable by external caches.

Run `scripts/verify-roadmap.sh` from the workspace to reproduce workspace tests,
Clippy, and the release benchmark with Fat LTO. The benchmark measures a warmed
lookup using a precomputed key, Arc/Bytes clones, and freshness calculation for a
4 KiB body. It excludes rendering, JSON serialization, HTML extraction, scheduling,
and HTTP transport; its timing is not end-to-end MCP invocation latency.

## Recovery state machine

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Queued: drift evidence
    Queued --> Rebuilding: capacity and authority gate available
    Queued --> Idle: duplicate, cooldown, authority capacity, or deleted target
    Rebuilding --> Cooldown: successful conditional swap
    Rebuilding --> Cooldown: failure, timeout, or newer generation
    Cooldown --> Idle: 30 seconds elapsed
```

401/403 report auth drift; 404 reports endpoint drift. A 400 triggers schema drift
only for explicit field/schema rejection phrases. Ordinary business-rule failures
and 5xx responses do not trigger re-probes. Events contain sanitized categories,
not upstream credentials or arbitrary diagnostic bodies. The foreground returns
the actual failed call once and never replays it after rebuilding.

The coordinator lazily starts on first drift. Its queue holds 64 events, at most
two recovery jobs run at once, and **256 authority reservations** bound active
and cooling state together. Each job reserves authority state before it starts;
completion converts that reservation to cooldown without adding a row. Full
authority state drops excess recovery observations without evicting an active
or unexpired cooling authority. Expired cooldowns are reclaimed on admission.
Known-authority checks require no scan/allocation in the registry. These are
initial count policies, not whole-process memory or throughput guarantees.

Authority scope remains canonical host/explicit port, ignoring goal, page and
scheme. A different goal on a cooling authority can rebuild after cooldown on a
later failed invocation. The cooperative 45-second deadline includes building,
validation, store preparation and publication. Timed-out preparation cannot
publish later, while actual blocking work keeps its builder/store slot through
completion. Build errors, timeout and admission rejection retain the incumbent
and enter cooldown. Task-ID completion also accounts for panics under an unwinding runtime;
the production panic-abort build does not promise panic recovery.

Queue submission never waits for a rebuild. False means no runtime or a full/closed queue;
true means queued, not guaranteed rebuilding, since authority admission and
deduplication happen in the worker. A subsequent failed invocation can retry.

Internal buffered and streaming failures use `submit_observed(event, &generation)`.
The queue retains only the key and weak evidence of that exact generation, then
discards stale evidence before authority admission or builder entry. Replacement
and invalidate/remount races cannot redirect an old failure to a newer app. Weak
evidence retains no obsolete credential/schema graph, and diagnostic event
Strings are discarded before queueing. The public `submit(event)` remains manual
recovery of whichever generation is current at dequeue.

Once admitted, replacement compares the selected Arc under the write lock before
atomically swapping the entire app, including tools and auth. Invalidation or a
newer insert therefore wins over a late healer. Foreground calls also avoid
reporting drift from obsolete snapshots before queueing.
A successful swap can change tool names/signatures; agents should relist tools
after failures. Anonymous Chromium re-probing cannot manufacture interactive login
credentials, so auth healing may fail while retaining the previous generation.

## Verification

```sh
cargo test -p reify-server
cargo fmt --all --check
```

The original server integration suite contains 18 tests, including the five
requested named scenarios,
concurrent cold misses, generation checks, credential expiry, failure retention,
401 and 404 rebuilding, header/Origin rejection, schema-specific mirrors, and
credential injection prevention. HTTP tests use in-process Axum dispatch and a
real loopback mock upstream. The alternate `AppBuilder` fixture executes real
synthesis without Chromium; production uses `BrowserAppBuilder`. Additional
unit/integration suites cover bounded compilation/store ownership and recovery,
including virtual-time deadlines with a real held blocking pool. Current totals
and release checks are recorded in the workspace verification notes.

The suite requires loopback socket permissions for its mock-upstream cases.
See [workspace verification notes](../../VALIDATION.md) for sandbox results.

## CLI mounting and client configuration

`ReifyServer::mount(Target)` is the shared cache-first path used by both the HTTP
meta-tool and CLI. It returns the key, immutable app snapshot, token, and cache-hit
flag. Its outer deadline includes waiting for the per-key compilation gate.
`serve_listener(listener, shutdown)` supports a pre-bound listener and explicit
graceful termination.

Ordinary installer configurations require no mount header. Clients bootstrap
through `reify` and pass the returned token/name to the stable `reify_call` tool.
This does not require refreshing the client's callable tool definitions.

For direct typed definitions, clients may send the opaque token in `Reify-Mount`
instead of request `_meta`. Direct-mount CLI summaries include this header in
configuration snippets so clients can list the warmed definitions. Duplicate headers,
unknown tokens, and disagreeing header/metadata tokens are rejected. Requests
remain independently scoped; no connection session or implicit last-used target
is created.

## Workflow macros

The `reify` bootstrap accepts an optional explicit `workflow` recipe over the
selected source tools. Compilation creates an isolated macro mount with inherited
source freshness. Calls execute sequentially through the existing authenticated
proxy under one deadline, bypass cached representations, and return one final
result. Failure reports identify completed steps and possible side effects;
HTTP writes cannot be rolled back. See [the workflow contract](../../WORKFLOWS.md)
for JSONPath bindings, failure semantics, ownership bounds, and runnable examples.

## gRPC-Web and GraphQL execution

The proxy serializes gRPC-Web binary/text protobuf or JSON messages and sends
protocol content/accept headers plus `x-grpc-web: 1`. It bounds the complete
response to 4 MiB and 256 messages, verifies actual response encoding and terminal
status, and returns structured `messages`/`trailers`. Nonzero `grpc-status` marks
the MCP call as an error even with HTTP 200. Malformed, compressed, truncated, or
unrecognized responses fail explicitly. Finite server streams are buffered until
trailers validate; client/bidirectional RPC streaming is not supported. Requests
remain conservative POST mutations and bypass response caching/retries.

GraphQL operation text is fixed at synthesis time; only schema-validated variables
and explicit connection inputs are rendered. Observed introspection can generate
typed root operations without invoking them during discovery. GraphQL SSE
subscriptions request `text/event-stream`, decode split UTF-8/multiline events,
require `complete`, and produce bounded MCP JSON message notifications.
`graphql-transport-ws` waits for `connection_ack` before sending `subscribe`,
responds to protocol pings, accepts only the requested operation ID, and terminates
on `complete`. Connection closure before protocol completion, protocol errors,
and deadlines fail the call. Both subscription transports share the existing
credential checks, cancellation ownership, response limits, and no-cache policy.
The generic WebSocket path remains available for other negotiated protocols.

```sh
cargo test -p reify-server --test protocols
```

GraphQL SSE uses distinct connections per operation. Reservation-based multiplexed
SSE and the legacy `graphql-ws` acknowledgement protocol are outside this adapter.
The UTF-8-only binding request renderer can render gRPC-Web text; it explicitly
rejects binary gRPC-Web rather than altering its bytes. Binary execution is
available through the gateway and the shared byte-oriented codec.
