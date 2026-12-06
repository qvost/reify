# Shaligram Reify — Agent Session Bridge

Share the cookies available to your current tab with Reify on your computer.
The popup uses Shaligram Labs' bone/carbon palette and an original spiral emblem.
No bundler, dependencies, content scripts, or remote assets are required.

## Load unpacked

1. Build Reify: `cargo build --release -p reify-cli`.
2. Open `chrome://extensions` in Chrome 120 or newer and enable **Developer mode**.
3. Choose **Load unpacked** and select this repository's `extension/` directory.
4. Pin **Shaligram Reify** to your toolbar.

## Connect and share

Use one token for the bridge and the MCP gateway. For example, in one terminal:

```sh
export REIFY_BRIDGE_TOKEN="$(openssl rand -hex 24)"
reify bridge
```

In another terminal, set `REIFY_BRIDGE_TOKEN` to the same value, then start the gateway:

```sh
reify install
reify serve
```

The bridge listens on `127.0.0.1:9099`; the MCP gateway listens on
`127.0.0.1:8080/mcp`. Both processes are needed. `reify serve` does not start the
bridge automatically. The popup defaults to `127.0.0.1:9099`. You can set another
port and use `localhost` or `[::1]` for the loopback host.

Open the extension popup, enter the loopback host, port, and bridge token under
**Bridge connection**, then select **Connect**. The token stays in
`chrome.storage.session` until Chrome exits or the extension reloads. Select
**Keep token on this device** to save it in `chrome.storage.local` instead. The
popup never displays the token again after connecting. Profile storage is not
encrypted, so use that option only on a trusted Chrome profile.

## Custom auth headers

Expand **Custom auth headers** in the popup to enter `Authorization` or
`X-CSRF-Token`. These values are sent only when you click **Bridge Current Tab**.
They can replace cookies or accompany them. New values are saved for the current
browser session and are scoped to the active tab's origin. Leave both fields blank
to reuse saved values. The fields clear after a successful share, and status
messages show whether headers are saved without exposing their values.

Headers are validated and are never read from page storage or captured
automatically. Reserved browser and transport headers are rejected. Cookies are
still extracted only when sharing and are never persisted. **Revoke** removes the
bridge session and its saved custom headers after the server confirms success.
Changing the endpoint or bridge token clears saved custom headers.

## Loopback connection policy

Only HTTP loopback origins at `127.0.0.1`, `localhost`, or `[::1]` are accepted,
with ports 1-65535. Paths, URL credentials, queries, fragments and alternate
numeric IP spellings are rejected before the token is sent. Chromium's CSP host
source parser rejects IPv6 literal syntax, so `connect-src` permits HTTP
connections. The background validates each endpoint against the three loopback
hosts before sending a request. The policy still restricts scripts to extension
files and blocks objects. The extension does not rewrite an IPv6 literal to
another host.

Sign in to a website, open the popup, check the displayed domain, and click
**Bridge Current Tab**. Cookie extraction happens only on that click. Use the
Reify MCP meta-tool from your agent to compile that website, or run:

```sh
reify probe https://github.com 'search repositories'
```

When `REIFY_BRIDGE_TOKEN` is set, probing reads the current origin's session and
seeds an isolated Chromium profile before navigation. Tool execution reads live
credentials again on every request. Revoke a session in the popup to prevent
subsequent tool calls from reusing its cached cookies. Requests already sent
cannot be canceled by revocation. Start a new compilation after sharing a session
if an earlier public compilation is already cached.

## Session behavior

- Sharing lasts at most one hour, shortened to the earliest cookie expiration.
- **Revoke** deletes the backend session, then its local metadata. Failed or
  offline revocations remain visible so you can retry.
- The bridge and gateway keep session credentials in memory. Restarting the
  bridge clears its shared sessions; the popup reconciles its origin list when
  it reconnects. Cached gateway credentials cannot bypass a live revocation.
- Local extension storage contains origins, expiration times and explicit origin
  scopes. Bridge tokens and user-configured headers are saved there only by opt-in.
  Cookies are sent directly to loopback, never written to extension storage or logs.
- `reify probe` prints raw captured request/response headers and bodies as its
  diagnostic output. Authenticated captures can contain private site data.
- Backend lookup matches the exact origin, including scheme and port. Sibling
  hosts require an explicit `allowedOrigins` entry. Every listed origin receives
  the full bundle; unlisted siblings and suffix lookalikes do not. Revocation and
  expiry apply to the source's entire scope within its tenant. Isolated Chromium uses ordinary host-scoped
  browser cookies; browser cookie rules do not distinguish ports.
- Extraction includes applicable unpartitioned cookies, including HttpOnly
  cookies. It does not copy localStorage, IndexedDB, partitioned cookies, OAuth
  access tokens, or page-specific CSRF fields. Those headers must be configured
  explicitly through the popup message API.
- The wire format carries a Cookie header without path metadata. If duplicate
  names exist, forwarding preserves their order; Chromium seeding uses the first
  value for each name at `/`. Incognito and browser-internal tabs are excluded.
- Reify does not recreate browser TLS fingerprints. A site can still reject an
  authenticated HTTP client or require another interactive challenge.

## Loopback API

| Endpoint | Purpose |
| --- | --- |
| `GET /health` | Public health and protocol version; no credentials |
| `POST /session` | Store `{ origin, headers, ttl_seconds }` |
| `GET /sessions` | List live origins and expiration times only |
| `DELETE /session` | Revoke `{ origin }`; safe to repeat |
| `GET /session/auth?origin=…` | Native gateway credential lookup; extension origins are rejected |
| `POST /forward` | Forward an authenticated tool request with matching session headers |

All endpoints except health require `Authorization: Bearer <REIFY_BRIDGE_TOKEN>`.
Normal web page origins are rejected. Extension CORS is limited to health and
session management, and requires a valid Chrome extension origin. Credential
reads and forwarding remain native-client operations.

The example payload is in [tests/fixtures/session.json](tests/fixtures/session.json).
The Rust integration tests consume that same fixture.

## Verify

```sh
node tests/background.test.cjs
node tests/popup.test.cjs
node --check background.js
node --check popup.js
cargo test -p reify-bridge --test extension_bridge # from the repository root
```

The Node suite uses mocked Chrome APIs and loopback responses to exercise cookie
sharing, token pairing, TTL, revocation, offline behavior, and message permissions.
The Rust suite exercises real Axum handlers in process without TCP sockets.

From the repository root, verify the actual browser action popup with a disposable
Chrome profile and local bridge:

```sh
cargo build --locked -p reify-cli
REIFY_CHROME_EXTENSION_E2E=1 CHROME_BIN=/absolute/path/to/chrome \
	REIFY_CHROME_EXTENSION_HEADED=1 \
	REIFY_BIN=./target/debug/reify node scripts/test_extension_chrome.mjs
```

Headed mode needs a display. Omit `REIFY_CHROME_EXTENSION_HEADED` for headless
execution. The check covers pairing, session-only token storage, explicit token
persistence, HttpOnly cookie sharing, revocation, popup sizing, keyboard controls,
and reduced motion. It removes its disposable profile and stops its owned
processes. Screenshots and a result summary are written to `target/extension-e2e`.
Set `REIFY_EXTENSION_ARTIFACT_DIR` to retain them elsewhere.

Use **Inspect views → service worker** in `chrome://extensions` for Chrome's
extension lifecycle diagnostics. Regenerate the icons with
`python3 icons/generate.py`.
