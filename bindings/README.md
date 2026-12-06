# Native in-process bindings

Roadmap milestone 4 provides working PyO3/maturin and NAPI-RS scaffolds for
`reify-core`, `reify-synth`, and `reify-transport`. These packages call the same Rust
implementations used by the CLI and gateway. Compilation performs no browser
discovery, server mounting, RPC, or upstream request. Network activity starts only
when the caller explicitly invokes an HTTP client, probe, or workflow executor.

| Component | Responsibility |
| --- | --- |
| [`common`](common) | Runtime-neutral JSON validation, compiler adapters, error categories, HTTP admission and response bounds |
| [`python`](python) | PyO3 `abi3` module, typed Python package, one lazily initialized process-lifetime Tokio runtime |
| [`node`](node) | Node-API 8 addon, CJS/ESM loader, generated TypeScript declarations, NAPI-RS runtime |
| [`fixtures/captures.json`](fixtures/captures.json) | Shared observations consumed by Rust, Python, and Node conformance tests |

## Compiler contract

Python uses snake_case names; Node uses camelCase. The `_json`/`Json` suffix is
part of the API. Inputs and outputs are UTF-8 JSON **strings**, using the existing
Rust protocol definitions rather than a parallel Python/TS model. The same
integer, null, optionality, URL encoding, schema validation, and workflow rules
therefore apply to both languages.

| Python / Node | Parameters | Result |
| --- | --- | --- |
| `normalize_target_json` / `normalizeTargetJson` | URL, optional goal | JSON core `Target` with normalized `url` and `goal` |
| `cache_key` / `cacheKey` | URL, optional goal | 64-character BLAKE3 domain/goal key, exactly `CacheKey::from_target` |
| `induce_schema_json` / `induceSchemaJson` | JSON array of observed samples | Inferred Draft 2020-12-compatible JSON Schema |
| `synthesize_json` / `synthesizeJson` | Target URL, JSON array of captures, optional goal, optional full `AuthContext` JSON | `{tools, primary_tool_name, synthesis_duration_ms}` JSON |
| `compile_workflow_json` / `compileWorkflowJson` | Recipe JSON, JSON array of compiled tools | Pinned compiled workflow JSON; no steps executed |
| `execute_workflow_json` / `executeWorkflowJsonAsync` | Compiled workflow JSON, arguments JSON, optional origin credentials JSON and timeout | Selected result and completed steps JSON, or a redacted execution failure report |
| `probe_url_json` / `probeUrlJsonAsync` | Public HTTP(S) URL, optional goal and timeout | `{status, responseBytes, durationMs, extractedFrames}` JSON |
| `probe_and_synthesize_json` / `probeAndSynthesizeJsonAsync` | Public HTTP(S) URL, optional goal and timeout | Standard synthesized tool catalog and a `probe` summary |
| `render_request_json` / `renderRequestJson` | One compiled HTTP tool JSON, arguments JSON | `{url, method, body, content_type}` JSON |
| `parse_document_markdown` / `parseDocumentMarkdown` | HTML, base URL, optional section | Extracted Markdown text |
| `parse_document_links` / `parseDocumentLinks` | HTML, base URL | Absolute links, Python list or Node JSON string |
| `parse_document_contacts` / `parseDocumentContacts` | HTML, base URL | Contact points, Python dictionary or Node JSON string |
| `lookup_profile` / `lookupProfile` | URL, optional goal | Embedded metadata and compiled tools, or no match; Python dictionary/None or Node JSON string |
| `list_profiles` / `listProfiles` | None | Embedded profile summaries, Python list or Node JSON string |
| `PreparedPlan(tool_json)` / `new PreparedPlan(toolJson)` | One compiled HTTP tool JSON | Reusable validator and request renderer; call `render_request_json(arguments_json)` / `renderRequestJson(argumentsJson)` for each invocation |

Python defaults `frames_json` to `"[]"`; Node requires the string explicitly.
Absent captures produce the engine's document tools. Rendering only accepts
ordinary `wire_rpc` HTTP tools. SSE/WebSocket execution, browser probing,
mounting, auth discovery, retries, healing, and MCP lifecycle remain in their
existing crates. Workflow plans use the explicit executor and cannot be passed
to the single-request renderer.

Probes perform one direct HTML GET with a network deadline of 1 to 20,000 ms,
defaulting to 5,000 ms, and an 8 MiB response cap. Every resolved address must be
public. Redirects, ambient proxies, and credential-bearing targets are rejected.
Raw HTML, response headers, cookies, and extracted state stay inside Rust.
Extracted SSR state is not treated as observed API traffic; synthesis returns
the engine's standard document tools.

Workflow execution follows the sequential validation and failure rules in
[WORKFLOWS.md](../WORKFLOWS.md). One deadline includes preparation and all steps,
with a maximum and default of 20,000 ms. Caller credentials are a JSON object
mapping exact pinned origins to header pairs, for example
`{"https://example.com":[["authorization","Bearer VALUE"]]}`. Required headers
are checked before any request. Intermediate responses stay inside the call;
the selected output cannot contain known credential values. Failures report
completed steps, the failed step, possible side effects, and a reason code.
Steps are never replayed automatically. Python asyncio cancellation and
discarding a Node Promise do not cancel accepted native work, which can continue
through later steps within its original deadline.

`body` in a rendered request is null or an already encoded **string**, not a JSON
value to serialize again. `content_type` is null, `application/json`, or
`application/x-www-form-urlencoded`. Supply that header explicitly and encode
the body as UTF-8 when calling the transport. For example, after selecting an
ordinary HTTP tool from a synthesized catalog:

```python
request = json.loads(reify.render_request_json(json.dumps(tool), json.dumps(arguments)))
headers = [] if request["content_type"] is None else [["content-type", request["content_type"]]]
body = None if request["body"] is None else request["body"].encode("utf-8")
response = client.request(request["method"], request["url"], json.dumps(headers), body)
```

For repeated calls, retain a prepared plan to avoid decoding the tool and
rebuilding its JSON Schema validator on every render:

```python
plan = reify.PreparedPlan(json.dumps(tool))
request = json.loads(plan.render_request_json(json.dumps(arguments)))
```

The prepared plan retains execution metadata and compiled validation state, but
never retains arguments or credentials. Keep the `HttpClient` separately to
reuse its connection pool; pass the rendered method, URL, headers and body to
that client for each explicit network call.

`CapturedFrame`, `CompiledTool`, and `AuthContext` formats are defined by
[`reify-core`](../crates/reify-core/src/domain/mod.rs); recipes follow
[WORKFLOWS.md](../WORKFLOWS.md). Optional auth must be a complete `AuthContext`
object, not a partial dictionary. Synthesis marks required credential **names**;
it does not attach credentials to rendered or raw requests. Treat capture and
plan JSON as sensitive caller-owned material.

JSON strings avoid implicit JS-number conversion at the native boundary. If a
Node caller parses an integer beyond `Number.MAX_SAFE_INTEGER` with `JSON.parse`,
that caller can still lose precision. Keep such payloads as raw strings, or use
a lossless JSON parser/serializer. Python integers retain their usual precision;
Rust's supported JSON number range remains authoritative. Measured synthesis
duration is intentionally nondeterministic; tools and primary names match the
direct Rust engine.

## HTTP contract and ownership

`HttpClient` is an isolated, reusable connection pool. Options are whole-exchange
timeout, connect timeout, and maximum response bytes. Requests accept an HTTP
method, absolute HTTP(S) URL, optional `[[name, value], ...]` headers JSON, and
optional bytes (`bytes` in Python, `Buffer` in Node). Query order and repeated
query fields are retained by the existing URL implementation. URL userinfo and
fragments, CONNECT/TRACE in any case, and caller-controlled framing, Host,
upgrade, hop-by-hop, and proxy headers are rejected before dispatch. Redirects,
ambient proxies, cookie jars, decompression, response caches, and HTTP overload
retries are disabled. The underlying engine retains public WebPKI TLS checking,
HTTP/2 negotiation, and same-origin Alt-Svc HTTP/3 handling. Binding requests
always disable application early data; they do not assert anonymous provenance.

HTTP statuses including 3xx, 4xx and 5xx return normally. A response contains
`status`, negotiated `protocol`, complete raw `body` bytes, and duplicate-preserving
headers. Python headers are `(name, bytes)` tuples; Node headers are
`{name, value: Buffer}` objects. Header names are lowercase. No text or JSON
decoding is implicit, and no response credentials are propagated to later calls.

`PreparedSession` combines a prepared HTTP tool and a transport pool. It validates
declared `outputSchema` on successful responses, including decoded gRPC-Web text
output. A mismatch raises `REIFY_SCHEMA` before caching. Non-success HTTP statuses
retain the raw transport behavior. Each session has an isolated cache of at most
64 responses and 4 MiB total. Only successful anonymous GETs without bodies,
caller headers, or required auth keys qualify, and explicit HTTP freshness is
required. `private`, `no-store`, and `Set-Cookie` bypass caching. `Vary` permits
only `Accept-Encoding` and `Origin`, compared without case sensitivity; other
fields bypass caching. Closing clears the cache and prevents accepted calls from
refilling it. Cache hits still require
valid arguments, an open client, admission, and an unexpired deadline.

Both response types have explicit `.text()` and `.json()` helpers; bytes remain
available. Python offers dictionary compiler helpers, synchronous/asynchronous
context managers, and asyncio worker methods. Node keeps all synchronous compiler
functions and adds native worker `Async` variants, `ReifyError` recognition, and
`Symbol.dispose`. See the language guides for their scheduling contracts.

Admission is immediate. Each accepted request owns its pool and one exchange
permit through complete body consumption, failure, or future cancellation. The
deadline starts at preflight and includes native runtime scheduling, headers,
and body reads; JS callback scheduling and Python/JS result allocation are outside
that network deadline. `close()` is idempotent, releases idle pool ownership,
and rejects subsequent requests. Already accepted exchanges finish within their
original deadlines. Their permits are not released early by close or wrapper GC.
Close does not roll back or cancel an upstream mutation. Binding callers must
decide whether it is safe to replay an ambiguous network failure.

| Bound, per loaded binding library | Limit |
| --- | --- |
| Each compiler JSON input and serialized output | 4 MiB UTF-8 |
| Samples, captured frames, or source-tool catalog entries | 1,024 |
| JSON nesting | serde_json's default recursion limit; schema induction widens after 64 levels |
| Live or accepted-work-owned client pools | 64 |
| Admitted requests, including pending runtime work and bodies | 64 |
| Request body | 4 MiB |
| Raw HTTP URL / method | 16 KiB / 32 bytes |
| Request or response headers | 128 fields and 64 KiB of names + values |
| Whole exchange | 1–60,000 ms, default 20,000 |
| Connect budget | Positive and no greater than whole exchange, default 5,000 ms |
| Complete response body | 1 byte–4 MiB configurable, default 4 MiB |

Existing transport DNS, connector, origin, stream, and QUIC limits still apply.
These are admission and retained-data limits, not a whole-process RSS bound or
a quota on objects/results the caller keeps. Compiler inputs are parsed with
bounded sizes; the compiler can allocate intermediate schemas before the output
serializer enforces its independent cap. Native runtime threads live for their
documented runtime lifetime rather than being recreated for each request.

Reify failures use `ReifyError` internally. Python raises `reify.ReifyError`; Node
throws/rejects `Error`. Both expose a stable `.code`, with redacted messages:

| Code | Meaning |
| --- | --- |
| `REIFY_INVALID_TARGET` | Invalid HTTP(S) target or unsupported URL credentials/fragment |
| `REIFY_JSON` | JSON syntax, shape, or nesting error |
| `REIFY_SCHEMA` | Invalid schema, capture, recipe, or arguments |
| `REIFY_HEADERS` | Invalid or unsupported request headers |
| `REIFY_PROTOCOL` | Invalid options, unsafe method, or unsupported operation |
| `REIFY_CAPACITY` | Input, output, header, pool, exchange, or response limit |
| `REIFY_EXECUTION` | Closed client, unavailable runtime, inherited Python fork state, or failed/timed-out network exchange |

Language-level type/range conversion and binding-framework failures retain their
standard errors. Python Reify exceptions preserve their public type and code
through standard exception pickling. No URL, credential, capture body, or schema
diagnostic is copied
into the public Reify error message. Node options reject non-integers, negative
values, nonfinite values, and integer overflow before converting to Rust.

## Reproduction

```sh
scripts/verify-bindings.sh
scripts/verify-bindings.sh --release
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

The binding script requires Python 3.10+, Node 24.12+ for build tooling, npm and
Rust. It uses temporary Python environments, builds and installs an actual wheel,
rebuilds a Python source archive, packs and installs the native npm package,
checks generated declaration stability and TypeScript usage, then runs both
language suites against installed artifacts and real local HTTP servers. No
browser, public endpoint, test framework dependency, or fallback implementation
is involved. Rust conformance tests compare results directly with core/synth;
real pending bodies exercise close/cancellation/admission ownership.

These local checks cover Linux x64 with CPython 3.14 and Node 24.12.0.
The release workflow builds packages for five native targets and attaches them
to GitHub Releases. See the [distribution guide](../DISTRIBUTION.md) for artifact
selection and checksums. It does not publish to PyPI or npm.
