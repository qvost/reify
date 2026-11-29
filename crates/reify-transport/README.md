# reify-transport

`Client` clones share one HTTP/1.1 and HTTP/2 Reqwest client across origins.
It retains at most eight idle connections per host for 30 seconds and caches TLS
sessions for 16 server names. HTTP/1.1 upgrades use a separate lazy shared client
so an existing HTTP/2 connection cannot carry a WebSocket upgrade.

The bounded origin registry owns only HTTP/3 routing hints, suppression, QUIC
connections, ticket vaults and per-origin stream admission. Those remain isolated
by exact scheme, host and port. Evicting an unused registry entry does not discard
the shared TCP pool. Independent `Client::builder().build()` calls create separate
TCP and QUIC pools.

Redirect following, ambient proxies, automatic retries and TCP early data remain
disabled. Caller deadlines include body reads. Existing request header admission,
response header limits and process-wide connection admission still apply.

On 301, 302, 303, 307 and 308 responses, `response.extensions().get::<RedirectTarget>()`
returns diagnostic Location metadata when the field is unambiguous and valid.
The target URL resolves against the request URL. It accepts HTTP(S) hosts only,
rejects URL credentials, controls and backslashes, and removes query strings and
fragments. `same_origin` compares the exact scheme, host and port. A cross-origin
target is diagnostic information, not authorization to follow it or send credentials.
The original Location header remains available to the caller unchanged.

```sh
export CARGO_TARGET_DIR=/tmp/reify-target-w1-transport
cargo test -p reify-transport --offline
```

Socket tests require permission to bind local TCP and UDP listeners. Ignored
benchmarks require explicit opt-in. Connection counts in the pool tests verify
reuse; they do not establish a production latency improvement.
