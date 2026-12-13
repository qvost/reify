# reify-probe

```rust,no_run
use reify_core::domain::Target;
use reify_probe::ProbeEngine;
use std::time::Duration;

# async fn example() -> Result<(), reify_core::ReifyError> {
let target = Target::new("https://example.com", None)?;
let output = ProbeEngine::new().probe(&target, Duration::from_secs(20)).await?;
println!("{} exchanges at {}", output.frames.len(), output.final_url);
# Ok(())
# }
```

Anonymous discovery first attempts a bounded HTTP GET to capture an API
specification, extract embedded SSR JSON, or classify a static document.
A hit returns without discovering or launching Chromium. A miss starts a separate
Chromium with an isolated temporary profile. Executable
selection checks `REIFY_CHROMIUM_PATH` first (an invalid override is an error), then
Playwright's cache under HOME, then PATH. `with_chromium` overrides discovery.
Linux Chromium and Playwright headless-shell layouts are supported. Profile
directories use mode 0700 on Unix. It does not solve authentication flows or
drive arbitrary page tasks. For search-like goals it may excite one visible,
safe search control to observe the resulting API request.

## Chromium sandbox

Managed Chromium launches request the browser's native sandbox by default.
`ProbeEngine::new()`, `ProbeEngine::with_chromium(path)`, and
`ChromiumProcess::launch(path)` omit sandbox-disabling flags. Run a supported
Chromium executable as a non-root user with the runtime permissions its sandbox
requires.

Configure the executable and requested policy together before enabling pooling:

```rust,no_run
use reify_probe::{ChromiumLaunchOptions, ChromiumSandbox, ProbeEngine};

let engine = ProbeEngine::with_chromium_options(ChromiumLaunchOptions {
	executable: Some("/usr/bin/chromium".into()),
	sandbox: ChromiumSandbox::Enabled,
});
```

Use `executable: None` for normal discovery. Engine clones, tenant binding, pool
reuse, and replacement launches retain these options. `chromium_options()` borrows
the configured value. Direct process callers can pass the same options to
`ChromiumProcess::launch_with_options`.

`ChromiumSandbox::Disabled` explicitly adds one `--no-sandbox` flag and emits a
warning through tracing. This removes Chromium's normal sandbox protection and
requires a deliberate deployment decision. A launch failure never retries with
a weaker policy or another executable.

The setting records the requested policy. Reify does not attest that every OS
sandbox layer is active, especially for a custom executable or wrapper.

## Zero-browser SSR fast path

`ssr::SsrProbe` reuses a cookie-free Reqwest connection pool with Rustls HTTPS.
It requests uncompressed responses and follows up to three first-party redirects,
rejecting HTTPS downgrades and URLs with credentials. A redirect that sets cookies
falls back to Chromium so browser-managed authentication is preserved. Slow
requests, unsuccessful statuses, unsupported encodings, malformed data, and
ambiguous application scripts also fall back. Static pages without scripts use
the HTML response directly. Pages with up to eight same-origin classic scripts
inspect those scripts concurrently, bounded to 128 KiB each; network, hydration,
module, search-form, GET-form, or script-loading signals fall back to Chromium.
SSR gets at most 500ms or one quarter of the caller's budget; both paths share
one overall deadline.

For a direct URL, the HTTP probe recognizes OpenAPI 3.x and Swagger 2.0 JSON
with a `paths` object. The URL must stay on the original origin without a query
or fragment. Responses must use `application/json` or
`application/vnd.oai.openapi+json`, fit within 1 MiB, and set no cookies or CSRF
tokens. The probe saves the actual JSON response as a frame for synthesis.
It never calls operations described by the specification.

`ssr::extract_states` recognizes eight hydration markers: `__NEXT_DATA__`,
`__NUXT_DATA__`, `__remixContext`, `__INITIAL_STATE__`, `__reactRouterContext`,
`__next_f`, `__remixContext.stream`, and `__reactRouterContext.stream`. It accepts
nonempty inline JSON state and strict JSON assignments to supported state globals
(bare declarations, `window`, `self`, or `globalThis`), including `JSON.parse`
with a JSON string literal. Next's Pages Router
[documents its JSON state](https://nextjs.org/docs/messages/large-page-data);
Nuxt's [payload reader](https://github.com/nuxt/nuxt/blob/main/packages/nuxt/src/app/composables/payload.ts)
reads the inline `__NUXT_DATA__` script.

Supported Nuxt reference tables are decoded with a depth limit of 32 and a 1 MiB
output budget. If decoding fails, the original table is retained. The parser
collects supported Next `__next_f.push` chunks and literal Remix and React Router
`streamController.enqueue` strings in document order. JSON chunks are parsed;
other chunks retain their text and boundaries. Router streams require an
initialized global context. Nested router updates also require existing parent
objects. Restricted function wrappers containing only supported statements are
accepted. The parser does not execute JavaScript or infer unobserved endpoints.

The scanner borrows script/attribute slices, skips comments, inactive templates,
external scripts, strings, and raw-text elements, and avoids DOM construction. It bounds
HTML to 8 MiB and encoded input to 1 MiB per marker, shared across chunks and
updates. At most 256 hydration updates produce at most one state per marker.
JavaScript object literals beyond strict JSON, unsupported hydration expressions
and stream formats, external payloads, non-UTF-8 HTML, XHTML, and compressed
responses are left to Chromium. HTML entities inside script JSON remain untouched;
the optional page title decodes common named and numeric entities.

Each hydration frame uses the real final page URL, `GET`, and `ResourceType::Other`.
It is explicitly a **JSON projection of HTML**, with `content-type: application/json`,
`x-reify-source-content-type` retaining the actual HTML type, and
`x-reify-ssr-state` identifying its marker. These snapshots are usable by schema
synthesis; they are not evidence of a separate JSON API or a browser XHR. Replay
of the page URL still returns the upstream page representation. Final-response
cookies are checked for domain/path, Secure, deletion, and expiry; CSRF headers
and cookies feed the existing auth extractor. No cookies persist in the HTTP pool.

This path avoids browser startup and the browser's 750ms quiet window. Actual
duration includes DNS, TLS, response download, and parsing; approximately 15ms
is a workload target, not a guaranteed or measured network latency here.

## Lifecycle and deadlines

The browser announces a debugging port on stderr. A dedicated thread continuously
drains that pipe, with bounded line buffering. Startup has a 12-second limit for
direct launches and a 30-second limit for pooled launches, within the overall
probe deadline. Known root and unusable-sandbox failures return fixed diagnostic
messages. Arbitrary browser stderr is discarded.
HTTP `/json/version` discovery disables proxies, refuses redirects, and requires
a successful status. Its five-second request deadline covers headers and body.
It admits at most 64 KiB of response-body bytes, including whitespace, ignored
metadata and JSON escapes. Excessive Content-Length is rejected immediately;
chunked and lengthless responses are checked before appending each chunk. A
typed decoder requires one string `webSocketDebuggerUrl`; missing, duplicate or
non-string endpoints fail with a redacted error. Admission failure stops setup
and follows normal child/profile cleanup. See the
[discovery contract](../../HARDENING.md#devtools-http-discovery) for boundaries and
reproducible checks.
The client creates a page, attaches a flattened session, and enables Page, Network,
and Runtime before navigating. See the canonical
[Target](https://chromedevtools.github.io/devtools-protocol/tot/Target/) and
[Network](https://chromedevtools.github.io/devtools-protocol/tot/Network/) protocols.

One socket actor handles command correlation, interleaved events, ping/pong, and
closure. Each command has a five-second deadline, including queue submission.
Canceled command receivers are pruned when the pending-command limit is reached. Queues
are bounded (64 submitted commands, 256 awaiting replies, 1024 events); overflowing
the event queue terminates the connection and reports failure rather than silently
losing traffic. Socket messages are limited to 8 MiB. Dropping the client aborts
the actor and releases the socket and pending receivers.

The probe's socket parser borrows envelope strings and raw parameters while
skipping events it does not consume. Retained event payloads are decoded into
owned values, then moved into capture frames where possible. General CDP clients
retain the full event stream. Filesystem discovery/process spawning run off the
async executor, and the three independent enable commands run concurrently before
navigation. The stderr reader reuses its buffer throughout the browser lifetime.

The overall probe timeout covers SSR fetching, launch, setup, observation, page inspection, and
cookie extraction. A zero budget starts no browser. Observation completes after
page load and 750ms without retained pending requests or body retrievals. Failed
requests are removed; redirects replace state for the reused request ID, capturing
the final hop. Open WebSocket and identified EventSource connections are sampled
without preventing the quiet window from ending. Continuous ordinary requests,
long polling, and missing load events can
exhaust the overall deadline, which returns an error rather than partial output.

One shared process registry admits at most **64 queued launches, live browser
owners and unfinished reapers combined**. Explicit and discovered launches reserve
before entering Tokio's blocking pool; excess launches immediately return
`ReifyError::CapacityExceeded`. Cancellation transfers no capacity back while
the actual queued/startup work or physical cleanup still owns it. This is an
initial count policy, not a bound on browser RSS, threads or arbitrary descendants.

On success, failure, or future cancellation, the browser owner starts a runtime-
independent reaper thread. On Unix it signals the dedicated process group with
SIGTERM, allows 500ms, sends SIGKILL to remaining group members, waits for the child,
joins its stderr reader, and removes the profile. The child is deliberately not
reaped before the final group signal, preventing process ID reuse. Non-Unix
platforms use child kill/wait. Descendants that escape the dedicated Unix group
are outside that guarantee; an inherited stderr pipe can retain the reader and
its admission slot. Reaping can finish after `probe` returns. Failed native reaper
thread creation performs synchronous cleanup through the same owned task.

Failed child wait, reader completion, or profile deletion quarantines that slot
until process restart. Cleanup waiting reports the failure, and no public clear
operation can admit more work on an uncertain cleanup. Already-removed profiles
count as clean. OS termination of the host cannot guarantee Rust destructors run.

## Capture and credentials

The probe also correlates successful WebSocket handshakes with sent/received
JSON text messages and retains EventSource messages. Both use bounded capture
state and feed subscription-tool synthesis. WebSocket scope checks use the
corresponding HTTP(S) URL. The [subscription contract](../../STREAMING.md)
documents message/connection limits, schema inference, and unsupported codecs.

Static assets and the configured tracker substrings are discarded at the event
layer; they are not blocked from downloading, preserving normal page behavior.
Candidate traffic is restricted to the target host and its subdomains, with label
boundaries and HTTP(S) scheme checks. Sibling hosts are excluded: this deliberately
avoids insecure guesses at registrable domains. APIs on unrelated domains will
not be captured. Filtering is heuristic; no universal 99% reduction is claimed.

XHR/Fetch, JSON/GraphQL MIME types, and GraphQL request heuristics retain response
metadata. There are at most 512 admitted requests per probe (including requests
later rejected), 16 concurrent body reads, and 1 MiB per request/response JSON body.
Exceeding body concurrency fails the probe; reaching the admission count ignores
subsequent requests. Large responses and unavailable/evicted bodies retain their
metadata with `response_body: None`; valid JSON null is `Some(Value::Null)`.
Base64 bodies are decoded before parsing. Non-JSON payloads remain absent. Binary
and raw text are deliberately not coerced into JSON. Frames retain request-start
order; timestamps record local receipt time in UTC.

Captured HTTP request/response and successful WebSocket handshake header objects
admit at most 128 original fields and 65,536 combined name/value UTF-8 bytes.
Admission borrows the original object before allocating its retained map,
normalizing names, or extracting credentials; case aliases count separately.
Exact limits are accepted, and accepted string values move into retained frames.
These limits exclude the small synthetic provenance/content-type fields.

Malformed candidate metadata, non-string header fields and fractional/out-of-range
HTTP statuses return a redacted `ReifyError::ProtocolViolation`; excessive headers
return `ReifyError::CapacityExceeded`. Failed response/handshake validation retires
its correlation rather than leaving older metadata replayable. The error ends
the probe without publishing partial output or retrying navigation; child/profile
cleanup follows the normal owner lifecycle. Foreign/noise requests, unknown
response IDs and other flattened sessions remain ignored. This is a retained
header policy, not a bound on raw CDP input, URLs, cookies,
browser buffers or process memory. See [HARDENING.md](../../HARDENING.md#browser-capture-metadata)
for the exact boundary and reproducible adversarial/CLI checks.

The CDP event queue independently admits at most 1,024 events and 16 MiB of source
JSON UTF-8 bytes. The byte count includes each complete event envelope, including
whitespace, escaped text and unused fields. Command replies and events discarded
by the probe's method filter do not consume that budget. Receiving events releases
their budget for later admissions. Overflow stops the socket instead of silently
dropping traffic; pending commands fail and the receiver drains its admitted
prefix before closing. The public `CdpEvent` and receiver types are unchanged.
This bounds queued source bytes, not decoded JSON allocation overhead, input
currently being parsed, consumer-owned events or process memory. Individual CDP
messages and frames retain their existing 8 MiB limit. See the
[queue contract](../../HARDENING.md#cdp-event-backlog) for edge cases and checks.

Credentials are extracted only after first-party/noise checks: Authorization,
`x-api-key`, `api-key`, `apikey`, `x-auth-token`, `x-access-token`, and CSRF headers.
`Network.getCookies` queries the target URL plus captured URLs so API paths and
subdomain cookies can be included. Cookies are checked again against the original
target host's domain boundary, accepting its subdomains and applicable ancestor
cookie domains. Before typed conversion or credential extraction, the entire
`Network.getCookies` array must fit **128 cookies / 65,536 combined decoded UTF-8
name/value/domain bytes**. Duplicate names, expired cookies and foreign domains
all count. Exact limits pass. Required string fields and optional numeric expiry
are validated before consuming input; malformed fields return a fixed, redacted
`ReifyError::ProtocolViolation`, and excess returns `CapacityExceeded`. Rejection
ends the probe without publishing partial output, with normal child/profile
cleanup. This budget excludes ignored cookie fields and the already parsed CDP
reply; it does not bound browser or process memory. See the
[cookie contract](../../HARDENING.md#browser-cookie-extraction) for checks.
Expired cookies are skipped;
the earliest finite cookie expiry becomes `expires_at`. Cookie names retain case;
header names are lowercase. `csrftoken`, `xsrf-token`, and `_csrf` cookies are also
CSRF tokens. CSRF response headers are merged separately from outgoing API keys.
The resulting flat maps use last-observed values for repeated names; they cannot
represent cookies of the same name on different paths. No credentials are logged
or included in Debug output. This fresh browser has no pre-existing user login.

## Verification

`cargo test -p reify-probe` covers static/tracker and first-party filtering, API
retention, cookie/auth/CSRF assembly, protocol parsing, real loopback WebSocket
correlation and closure, mocked filesystem discovery, queued/canceled startup,
completion notification, and (Unix) real child/profile cleanup. Linux 64-bit tests
force native thread creation failures; filesystem and reader failures exercise
quarantine. Internal tests cover capture joins,
redirect/failure removal, Base64 JSON, and body limits. These deterministic fixtures
need no browser installation or external HTTP service. A live website smoke test
requires Chromium and network access and is separate from these unit tests.

The CLI shuts down its owning runtime before calling the blocking
`process::wait_for_cleanup` process-exit hook. Completion notifications include
queued startup, live children, stderr-reader joins and profile cleanup. Embedders
must stop new launches and drop or cancel browser owners before waiting. The hook
does not cancel live probes or forget owners on timeout; it reports poisoned or
quarantined state as an error. It needs no running async runtime and does not poll.
The opt-in real Chromium lifecycle benchmark requires an installed executable;
normal ownership fixtures need neither Chromium nor external network access.

## Speculative mutation discovery

For an explicitly requested search/find/filter goal, a safe same-origin GET form
may contribute read-only input constraints when its destination exactly matches
an observed API path. The probe records requiredness, text length bounds, and
small static enums for public-looking category/filter controls. It excludes
live field values, sensitive-looking control names, large/unsafe option sets,
and forms whose method, origin, or path does not match. The compiler applies a
constraint only when every observed value satisfies it; a conflicting hint is
discarded. This supplements traffic inference without treating a few observed
values as a complete enum.

Explicit mutation goals (`submit`, `send`, `create`, `update`, `checkout`, or
`purchase`) use Chromium and inspect up to 16 same-origin POST forms. Inspection
reads field structure without populating, focusing, clicking, or submitting any
control. Candidates exclude file/password forms, non-URL-encoded forms, external
actions, credential-bearing URLs, and oversized structures. Live values and hidden
credential defaults are replaced with empty typed placeholders. Candidates have
status 0 and `x-reify-speculative-form` provenance: no response was observed.

Observed POST/PUT/PATCH JSON and URL-encoded bodies are retained during normal
network capture, including form navigations whose response is HTML. Repeated
form names become arrays of strings. Malformed, oversized, or unavailable mutation
bodies are discarded rather than compiling an incomplete request. Discovery does
not submit contact requests, payments, or other mutation forms. Agents explicitly
invoke the compiled action later with their chosen arguments.

## Parallel document crawling

Static anonymous landing pages yield high-value same-origin links under research,
docs, blog, pricing, about, papers, and publications. The engine explores at most
eight additional pages, to depth two, with four concurrent Tokio tasks and a
1.5-second crawl ceiling inside the caller's overall deadline. Each child fetch
retains the existing 500 ms and 8 MiB SSR bounds. Root-page results survive child
404s, failures, and timeouts. Dropping the task set cancels unfinished fetches.

Candidate selection drops queries, credentials, external origins, asset links,
and operational paths such as logout, delete, and checkout. Child redirects are
checked for exact origin equality before following them, including scheme/port.
Credential-bearing landing pages are not expanded; credential-setting child
responses are not published. Successfully fetched URLs appear in
`ProbeOutput.documents`; landing-page candidates remain in `document_links`.

`with_deep(true)` limits discovery to three high-priority links at depth one.
These can include same-origin links named `openapi.json` or `swagger.json`.
Their JSON responses appear in `ProbeOutput.frames`. The probe skips these
files during ordinary document crawls and for explicit goals such as `read page`.

The HTTP server, CLI probe, CLI gateway, and watch compiler pass discovered pages
into `SynthEngine::synthesize_with_documents`. Dedicated tools such as
`read_research_page` and `read_blog_deep_page` preserve each exact fetched URL
and support the document reader's optional section filter. Existing synthesis
entry points retain their behavior when no discovery results are supplied.

## gRPC-Web and GraphQL capture

`protocol::{decode_request, decode_response}` share the bounded core gRPC-Web
codec with the executor. Binary `postDataEntries` take precedence over the
browser's potentially lossy UTF-8 `postData`. Both `application/grpc-web` and
`application/grpc-web-text` support the implicit protobuf format, explicit
`+proto`, and `+json`. CDP base64 and gRPC-Web text base64 are separate layers.
Independently padded text flushes are accepted. Compressed messages, invalid
lengths, missing/ambiguous status, and trailers followed by data are rejected.
Browser bodies remain limited to 1 MiB; unavailable request bytes never become
replayable mutation inputs.

GraphQL JSON envelopes, raw `application/graphql` documents, GET parameters, and
captured introspection responses are retained for typed synthesis. Finite
GraphQL SSE responses decode `next`/`complete` events. For negotiated
`graphql-transport-ws`, capture requires the connection acknowledgement, tracks
at most 16 active operation IDs, correlates each `next` with its own operation,
and discards connection-init payloads. It does not retain acknowledgement,
heartbeat, completion, or unknown-operation frames as application responses.
Legacy `graphql-ws` is not interpreted as this newer protocol.

```sh
cargo test -p reify-probe --test protocols
cargo test -p reify-probe graphql
```
