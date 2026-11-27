# Observed WebSocket and SSE subscriptions

Reify discovers subscriptions during a live Chromium probe and publishes them as
mounted MCP tools. Each invocation owns one bounded upstream subscription. The
mount token selects the compiled application; it does not identify a persistent
browser or WebSocket session.

## Discovery and synthesis

The probe subscribes to CDP's `Network.webSocketCreated`,
`Network.webSocketWillSendHandshakeRequest`,
`Network.webSocketHandshakeResponseReceived`, `Network.webSocketFrameSent`,
`Network.webSocketFrameReceived`, `Network.webSocketClosed`, and
`Network.webSocketFrameError`. Correlation is local to the attached page session
and request ID. Only first-party `ws:` / `wss:` connections with successful 101
handshakes and JSON text messages become WebSocket observations. Tracker URLs,
URL credentials, failed handshakes, binary/application-specific framing, invalid
JSON, and oversized messages are excluded. Ping, pong, and close control frames
are not schema samples.

Each received observation carries the JSON messages sent on that connection so
far as an ordered array. The compiler joins the input sequence schemas by
position, including minimum/maximum observed lengths. It joins received JSON
shapes separately into `outputSchema.properties.messages.items`. Different
origins, endpoints, negotiated subprotocols, and page origins remain separate
clusters. HTTP, SSE, and WebSocket traffic cannot merge into one execution plan.
Path and query arguments use the same validated, percent-encoded rendering as
other API tools.

The execution kind is `web_socket_subscription` (Serde's snake-case spelling of
`WebSocketSubscription`). `ExecutionSpec.websocket` holds the browser's page
origin and optional negotiated subprotocol. The offered protocol list and live
application payloads are not copied into argument defaults or body templates.
`body_template`, when present, remains the typed `"{body}"` argument reference.
Public definitions contain structural schemas and provenance without captured
scalar message/query values. Trusted serialized plans retain handshake context;
treat application subprotocols as potentially sensitive.

SSE uses `Network.eventSourceMessageReceived` and the existing
`stream_subscription` execution kind. It infers ordinary endpoint arguments from
observations. Its upstream response remains an SSE byte stream; it does not use
the WebSocket message output envelope or promise typed event boundaries.

Open WebSocket and identified EventSource connections do not prevent the
750 ms observation window from ending after page load and ordinary HTTP/body
activity has become quiet. This window samples live connections without waiting
for them to close. Other unfinished requests remain subject to the probe's
overall deadline.

## Calling a tool

Use the discovered tool name and schema; the following arguments illustrate an
endpoint whose browser sent one JSON initialization message:

```json
{
  "name": "subscribe_quotes",
  "arguments": {
    "symbol": "ACME",
    "body": [{"op": "subscribe", "channel": "prices"}]
  },
  "_meta": {"reify/mount": "<token returned by reify>"}
}
```

Send these as the `params` of the normal `tools/call` JSON-RPC request, with the
standard version/capability metadata and matching MCP routing headers. The
`body` array is sent as separate JSON text messages, in order, immediately after
the handshake. Every value must be supplied explicitly. A push-only endpoint
has no body argument and sends no application messages.

Prefer `Accept: text/event-stream` for incremental delivery. Each received
WebSocket JSON message produces a `notifications/message` SSE event:

```json
{
  "jsonrpc": "2.0",
  "method": "notifications/message",
  "params": {
    "level": "info",
    "logger": "reify.upstream",
    "data": {"message": {"price": 42.5}, "index": 1}
  }
}
```

A normal upstream close ends the call with the original JSON-RPC ID, portable
text content containing the message envelope, and matching `structuredContent`:

```json
{"messages": [{"price": 42.5}]}
```

`Accept: application/json` buffers the same bounded messages until normal close
and returns that envelope. A deadline, limit violation, malformed/binary message,
abnormal close, transport failure, or mismatch with the inferred received schema
returns a terminal tool error. Previously delivered SSE notifications remain
delivered; partial data is not published as a successful final envelope. Errors
do not expose raw handshake diagnostics, close reasons, or invalid payloads.
Drop/cancel the response body to close the owned upstream socket. There is no
detached reader or resumable server-side subscription to unsubscribe later.

For an SSE subscription tool, MCP notifications retain the existing
`data.chunk` / `data.index` byte-chunk convention. An upstream SSE event can span
chunks, and one chunk can contain several events. Clients needing SSE event
boundaries must parse the upstream SSE text.

## Bounds and execution policy

| Resource | Limit |
| --- | --- |
| WebSocket connections admitted during one probe, including closed connections | 32 |
| Probe request/message admission and retained observations | 512 |
| JSON text message / WebSocket frame payload | 64 KiB |
| Explicit initialization sequence | 16 messages, 64 KiB total serialized message bytes |
| Received WebSocket subscription data | 256 messages, 4 MiB total JSON text bytes |
| WebSocket ping/pong frames per invocation | 1,024 |
| Pending/open WebSocket invocations across proxy instances in one process | 64 |
| Execution budget, including preparation, admission, handshake, sends and reads | 20 seconds, capped by known credential expiry |
| Underlying TCP/TLS establishment | Existing shared 5-second connect budget |

The limits describe owned operations and payload bytes, not total process RSS or
wire bytes after MCP serialization. Probe admission includes failed/filtered HTTP
requests once admitted, plus retained stream messages; reaching the limit stops
retaining new observations. Server-side limit violations fail the invocation.
The deadline is enforced on operations and stream polling; cancellation or
dropping an unpolled stream destroys its socket and returns capacity.

WebSocket handshakes run through `reify-transport`. Each bounded origin lazily
owns a separate HTTP/1.1 client for upgrades so an existing HTTP/2 connection or
HTTP/3 advertisement cannot divert the handshake. It shares the normal validated
TLS roots, process-wide DNS and TCP admission, origin/exchange limits, proxy
policy, and redirect prohibition. The client validates the accept key, exact
negotiated protocol, and absence of unrequested extensions before sending any
application message. Duplicate accept/protocol headers are rejected. Cookies,
Authorization, CSRF and API-key headers come from the normal credential bundle;
reserved WebSocket handshake headers cannot be overridden by that bundle.
Bridge lookup uses the corresponding HTTP(S) origin, and known expiry caps the
entire session. Bridge revocation is checked at invocation, rather than on each
message of an already open connection.

There are no automatic WebSocket retries or reconnects, even when the opening
HTTP upgrade receives 429 or 503. WebSocket tools are conservatively annotated
as potentially mutating and non-idempotent. Invocations fence and invalidate
the response cache because explicit messages can have side effects. Both SSE
and WebSocket subscriptions bypass representation caching and use API mount
identity. Other wire calls keep their existing retry/cache behavior.

## Supported protocol scope

This implementation supports JSON text subscriptions with zero or more ordered
initialization sends followed by a receive stream. It does not schedule sends in
response to application acknowledgements, implement GraphQL subscription state
machines, decode Socket.IO/binary codecs, negotiate compression, or resume after
disconnect. Captured acknowledgement-dependent protocols may still yield useful
schemas, but their state machines require a dedicated executor before replay is
reliable. Tools state this limitation in their descriptions. A browser probe is
an observation of one workflow, not proof that arbitrary inferred inputs are
accepted by the application.

## Verification

`cargo test --workspace` includes a real Chromium page opening both live
WebSocket and SSE connections, deterministic malformed/capacity capture tests,
schema and serialization round trips, and loopback MCP JSON/SSE execution.
The browser fixture skips only when Chromium is not installed. TLS coverage
holds an HTTP/2 origin open while opening a trusted WSS connection and separately
rejects an untrusted certificate. Other regressions cover cancellation during
handshake and streaming, shared capacity recovery, original credential deadlines,
protocol/header validation, no-retry/no-redirect behavior, schema drift, and
message/control/byte limits.
