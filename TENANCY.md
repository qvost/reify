# Tenant isolation

One `reify serve` gateway can serve independent agents. Each tenant owns its
compiled applications and upstream credentials, cookie bundles, mount-token
secret, response cache, dispatch client, workflow mounts, and recovery state.
An identical target and goal in two tenants has the same compilation digest but
different routing tokens and separate stored generations. Reads, replacements,
expiry, revocation and recovery never fall back to another tenant.

## Require a scoped bearer identity

Create a private token file containing independent random secrets:

```sh
umask 077
python3 - <<'PY'
import json, secrets
with open('/tmp/reify-tenants.json', 'x') as file:
    json.dump([
        {'tenant': 'agent-a', 'token': secrets.token_urlsafe(32)},
        {'tenant': 'agent-b', 'token': secrets.token_urlsafe(32)},
    ], file)
PY
reify serve --tenant-tokens /tmp/reify-tenants.json
```

`REIFY_TENANT_TOKENS` supplies the file path instead of `--tenant-tokens`.
Configuration is loaded once before listening; restart to rotate/revoke gateway
bearer identities. Keep the file outside version control and distribute each
secret only to its tenant. The operator owning the gateway process and its
configuration remains trusted.

Every MCP request must include `Authorization: Bearer <that tenant's token>`.
This selects the tenant even without `X-Reify-Tenant`. If supplied, that header
must match the authenticated identity exactly. A valid token for `agent-a`
cannot select `agent-b` or `default`. Missing, unknown, duplicate or conflicting
bearers return HTTP 401. Malformed/duplicate namespace selectors return HTTP 400
on `/mcp`. Errors omit token and credential values. GET `/metrics` also requires
a valid identity when bearer authentication is configured; it exposes aggregate
service instruments without tenant names or credential labels.

Add these headers to a request carrying normal MCP protocol headers:

```text
Authorization: Bearer <agent-a token>
X-Reify-Tenant: agent-a
Reify-Mount: <agent-a mount token>
```

The gateway authenticates before resolving any mount. Stolen routing tokens
cannot list tools, invoke them, read resources or render prompts in another
tenant, including JSON and SSE responses. The gateway bearer and namespace
selector are never copied to target requests. Upstream Authorization, cookies
and CSRF headers come only from the selected tenant's application or companion.

## Trusted header routing

Without a token file, `X-Reify-Tenant` selects a namespace and omission selects
`default`. This is suitable for a loopback owner or an authenticating intermediary
that removes client-supplied selectors and inserts the authorized namespace.
**The header is a selector, not proof of identity.** An untrusted direct caller
could claim a known namespace in this mode. Use scoped bearer configuration for
a shared gateway whose clients are not already authenticated at that boundary.
An Authorization header without bearer configuration is rejected rather than
silently being treated as authenticated access.

Namespace values are exact and case-sensitive: 1–64 ASCII characters, starting
with an alphanumeric character and continuing with alphanumerics, `.`, `_` or `-`.
Whitespace, combined values, duplicates, Unicode and encoded path syntax are
rejected. No lowercasing, trimming or URL decoding creates aliases.

## Tenant-scoped Chrome companion

Use the same named-tenant token file for the gateway and bridge:

```sh
# In both processes; create an independent random default bridge token first.
export REIFY_BRIDGE_TOKEN="$(python3 -c 'import secrets; print(secrets.token_urlsafe(32))')"
export REIFY_TENANT_TOKENS=/tmp/reify-tenants.json
reify bridge
# In another terminal with the same environment:
reify serve
```

Pair each Chrome companion with its tenant's token from the file. The existing
extension's token field works without an additional selector: the bridge binds
that token to its namespace. `/session`, `/sessions`, `/session/auth` and
`/forward` all use that identity. Sharing, listing, revoking or expiring a session
affects only that tenant. Both exact-origin browser sessions and legacy host
bundles are partitioned. There is no fallback to another tenant's host bundle.

The independent `REIFY_BRIDGE_TOKEN` always belongs to `default`; it cannot select
a named tenant. The bridge token file adds named identities and must not contain
a conflicting `default` record. `--session-file` remains an explicit preload for
the default tenant only. Native embedders use `store().for_tenant(tenant)` to
preload another namespace deliberately.

`REIFY_BRIDGE_TOKEN` enables companion integration. Once enabled, each gateway
tenant uses its own provisioned token for both browser seeding and every upstream
dispatch, including live/fresh compilation and recovery. A named tenant without
a matching companion identity fails authorization; it never borrows default
cookies. Revocation and expiry are checked live. Missing sessions supply empty
auth rather than previously captured credentials, and required credentials still
fail validation. Revocation applies to subsequent lookups; requests already
dispatched are not retroactively canceled.

The default companion endpoint is `http://127.0.0.1:9099/`. For an alternate
bridge `--port`, set `REIFY_BRIDGE_ENDPOINT` to that HTTP literal-loopback origin
in the gateway environment. Non-loopback hosts, URL credentials, non-root paths,
queries and fragments are rejected. No token is sent to an unvalidated endpoint.

## Native APIs and ownership limits

- `TenantId`, `TenantContext` and `TenantTokens` in `reify_core::tenant` centralize
  validation, identity binding and redacted errors. Secrets implement neither
  Debug nor Serialize. Bearer matching uses fixed BLAKE3 digests and constant-time
  digest equality; duplicate tokens cannot authorize two namespaces.
- `ReifyServer::with_tenant_tokens` configures HTTP authentication before sharing
  the server. `mount_for_tenant` and `store_for_tenant` are trusted embedding APIs;
  they do not authenticate their caller. Existing `mount`, `mount_fresh` and
  `store` address only `default`.
- `AppBuilder::build_for_tenant` receives the selected `TenantContext` on initial,
  forced live and recovery builds. Its default implementation rejects named
  tenants. Custom builders must explicitly implement this hook and isolate their
  own private state. Both production builders bind the probe to that context.
  `ProbeEngine::for_tenant` discards inherited seed credentials and retains fresh
  browser profiles; its shared HTTP discovery pool has no cookie jar.
- `SessionStore::for_tenant` creates a view confined to an exact namespace for
  every credential operation. `BridgeServer::with_tenant_tokens` provisions named
  identities; `BridgeClient::for_tenant` binds requests to one namespace.

There are at most **64 gateway partitions**, including the reserved default
namespace: **63 named tenants**. Token files are at most **64 KiB**, and tokens
are 16–256 ASCII alphanumeric or `-._~` characters. Duplicate tenants/tokens,
unknown fields, empty configurations and malformed records are rejected before
listening. Partitions remain stable until restart so mount identities survive
expiry/remount; namespaces are not silently evicted.

Generation capacities and response-cache capacity targets apply per tenant.
The gateway shares its 32 pending-compilation slots and configured physical
preparation admission across tenants; production builders also retain their
shared live-build/browser limits. Each tenant's recovery queue and authority
state remain separately bounded. Caller-owned snapshots, arbitrary schema/body
bytes, per-origin bridge entry counts and total process RSS are outside these
count limits. These are in-process isolation boundaries, not protection against
a malicious host operator, custom native builder or process-memory access.
The host still controls outbound target access and secure exposure of the gateway.

## Verification

```sh
cargo test -p reify-core --test tenants
cargo test -p reify-bridge --test tenant_isolation
cargo test -p reify-server --test tenant_isolation
cargo test -p reify-probe --lib engine::tenant_tests
cargo test -p reify-cli --test tenants
```

Adversarial cases cover forged/duplicate/combined selectors, scoped bearer replay,
default-token impersonation, identical-origin cookies/Authorization/CSRF,
cross-tenant mount replay through tools/resources/prompts, concurrent JSON/SSE
dispatch, response-cache isolation, scoped recovery, legacy-builder rejection,
live revocation and bounded admission. The CLI fixture runs the real gateway
process through a real HTTP bridge and local signed-profile upstream, and observes
tenant identities at the companion during forced live probing. The fixture's
missing Chromium executable deliberately stops that probe after authenticated
session lookup; it does not claim to exercise Chromium itself.
