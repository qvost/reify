# reify-bridge

A loopback development HTTP proxy using explicitly configured target credentials.
`reify bridge` runs it at `127.0.0.1:9099`; `--port` changes the loopback port.
Embedders can construct `BridgeServer::new()` and retrieve its generated local
bearer token through `token()`, or use `with_transport` with `HttpTransport` and an
explicit token. `store()` exposes the thread-safe `SessionStore` configuration API.
`serve_with_shutdown` and `serve_listener` support graceful caller-driven shutdown.
Non-loopback listeners are rejected, including pre-bound listeners.

For multiple agents, provision named identities with `--tenant-tokens PATH` /
`REIFY_TENANT_TOKENS` and pair each extension with its own token. Every credential
read, session list/update/revocation and forward is confined to that identity.
The original bridge token remains confined to `default`; `X-Reify-Tenant` cannot
override a token's namespace. Native stores use `store().for_tenant(tenant)`.
See [tenant isolation](../../TENANCY.md) for setup, probe/dispatch identity flow,
the loopback `REIFY_BRIDGE_ENDPOINT` override, limits and adversarial tests.

## API

GET `/health` returns public status and protocol version, without credentials:

```json
{"status":"ok","protocol_version":"2026-07-28"}
```

POST `/forward` requires `Authorization: Bearer <local bridge token>`. Browser
origins are rejected on forwarding and native credential reads. Chrome extension
origins can access only health and authenticated session management through CORS.
The local bridge authorization header is not forwarded to the upstream target.

```sh
curl http://127.0.0.1:9099/forward \
  -H "Authorization: Bearer $REIFY_BRIDGE_TOKEN" \
  -H 'Content-Type: application/json' \
  --data '{"target_url":"https://api.example.com/items","method":"POST","headers":{"X-Developer-Request":"example"},"body":{"enabled":true}}'
```

The typed `ForwardRequest` includes `target_url: Url`, `method`, a string header
map, and an optional JSON body. Omitted body means no body; explicit `null` sends
JSON null. URL credentials and non-HTTP(S) schemes are rejected. CONNECT/TRACE,
hop-by-hop/Host/length overrides, malformed header names/values, and duplicate
case-insensitive names are rejected before the transport is called. A JSON request
body is serialized by Reqwest; this API is not a raw binary-body tunnel.

Forwarding admits at most 128 header fields and 64 KiB of header name/value
bytes, both before and after merging stored credentials. Effective request
overrides count once; excessive merged requests return HTTP 400 before dispatch.
Credential bundles also admit at most 128 source entries and 64 KiB before
encoding, including all cookies and CSRF tokens. Their encoded headers must fit
the same byte budget. A rejected session update preserves the previous session.
See [the admission contract](../../HARDENING.md#request-header-and-credential-admission).

Successful dispatch returns HTTP 200 containing a typed `ForwardResponse`, even
when the upstream status is a failure:

```json
{
  "status": 418,
  "headers": {"content-type":["application/json"],"set-cookie":["a=1","b=2"]},
  "body": {"type":"json","value":{"message":"upstream status preserved"}}
}
```

Response body variants are `json`, UTF-8 `text`, or binary `base64`. Repeated
response headers retain all values. Non-ASCII and sentinel-shaped literal header
values use `=?base64?...?=` encoding; decode one layer to recover exact bytes.
Credentials do not appear in `/health`, error messages, or Debug implementations
of the request, server, or session store. Upstream response bodies/headers remain
visible to the authorized developer, including upstream Set-Cookie values.

The production pooled client supports Rustls HTTPS, disables inherited system
proxies and automatic redirects, and has a 5s connect / 20s total timeout. It reads
responses incrementally with a 4 MiB limit. At most 32 forwards execute at once;
overload returns HTTP 503. The handler also enforces a 25s outer transport timeout
and a 1 MiB inbound request limit. Transport failures return HTTP 502 with a
sanitized JSON error. Requests are never automatically retried.

## Session-header storage

`SessionStore::insert(domain, auth).await` validates and installs an `AuthContext`.
Keys are normalized bare hostnames, including IDNA and canonical IP addresses;
trailing DNS dots/case are normalized. Exact host matching deliberately excludes
implicit subdomain or sibling-domain credential sharing. Ports are not part of a
domain key. `get` hides expired entries; `remove` deletes a configuration.

Native `/session/auth` lookups use the same tenant-scoped resolution as forwarding.
An exact origin takes precedence, followed by an exact bare-host key. This makes
CLI `--session-file` bundles available to `BridgeClient::auth_for` as well as
`/forward`. A named tenant never falls back to the default tenant's file entries.

Stored cookies, Authorization, API-key custom headers, and CSRF tokens are encoded
using core's shared `AuthContext::to_headers`. Header values are marked sensitive
on real requests; reserved credential transport/body headers and invalid Cookie
octets are rejected. Explicit headers in a forward request override configured
headers by case-insensitive name. The domain store is independent of the MCP
server's compiled-app cache and contains only developer-supplied state.

## Chrome companion

The [Shaligram Reify extension](../../extension/README.md) shares cookies from the
current tab only when the user clicks **Bridge Current Tab**. It pairs with the
existing bridge bearer token; session headers stay in bridge memory.

- `POST /session` accepts `{ "origin": "https://github.com", "headers": {
  "cookie": "session=…", "user-agent": "Mozilla/5.0…" }, "ttl_seconds": 3600 }`.
- `GET /sessions` returns live origin/expiration metadata without credentials.
- `DELETE /session` accepts `{ "origin": "https://github.com" }` and removes only
  that origin. Repeating it succeeds.
- `GET /session/auth?origin=https%3A%2F%2Fgithub.com` returns the current
  `AuthContext` for native clients. Browser and extension origins are rejected.

All session endpoints require the bridge bearer token. Only HTTP(S) origins
without paths or credentials are accepted. Sessions expire after 1-3600 seconds.
Cookie-less Authorization, CSRF and custom auth headers are accepted. The shared
core credential encoder rejects reserved transport headers, duplicate names,
header injection and excessive bundles. A User-Agent alone is not authentication.

Sessions match scheme/host/port exactly. Optional `allowed_origins` contains at
most 32 additional exact origins that the user explicitly authorizes. For example,
sharing `https://app.example.com` with `allowed_origins: ["https://api.example.com"]`
allows that API origin only. It does not infer trust from subdomains, registrable
domains, DNS suffixes or shared public suffixes. Each authorized origin receives
the whole bundle, including cookies. Use this only for origins that should receive
those credentials. Lists expose scope metadata without header values.

`SessionStore::insert_origin_scoped` exposes this opt-in scope for native callers.
`insert_origin`, `auth_for_origin`, `origins`, and `remove_origin` retain their
existing roles. Replacing a source session replaces its scope; expiry and source
revocation remove its scoped credentials. Multiple overlapping source scopes fail
closed unless an exact origin or bare-host entry takes precedence. Every operation
uses the selected tenant only. The older bare-host API remains available for
developer-configured bundles, including CLI session files.

With `REIFY_BRIDGE_TOKEN` set to the same token as the bridge, probing seeds the
shared cookies into isolated Chromium before navigating. The MCP proxy reads
current credentials for the rendered tool URL on every invocation, so revoking
a session prevents subsequent calls from reusing its compiled credentials.
An unavailable bridge fails credential lookup instead of reusing stale state.

This component does not read local browser profiles or promise a WAF bypass.
Requests originate through the local network's normal HTTP client; a target
still applies its own authorization and security policies.

## Tests

Tests exercise health/version reporting, typed forward/header/status/body
preservation, repeated Set-Cookie values, exact-domain store roundtrips and expiry,
origin/auth/header rejection, loopback binding restrictions, explicit null
body handling, extension payloads, exact-origin matching, expiry, and revocation.
The forwarding fixture dispatches a real in-process Axum request
through an injectable transport so it works without opening a socket. Production
`HttpTransport` uses Reqwest sockets and requires normal network permissions.

```sh
cargo test -p reify-bridge
```
