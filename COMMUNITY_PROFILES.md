# Signed community profiles

`reify pull <domain>` installs authenticated JSON HTTP plans beyond the 25
embedded profiles. You configure the registry and its scoped public keys. This
release does not assume a hosted public registry or ship a production signing
key. A registry can be an ordinary static HTTPS directory.

For a complete local publisher/consumer demonstration, including independent
OpenSSL verification, run `scripts/verify-profiles.sh`. It creates temporary keys
and a loopback registry, checks a real pull, and removes its temporary files.
For a smaller runnable example with the profile payload and setup documented
under [`examples/community-profiles`](examples/community-profiles/README.md), run
`examples/community-profiles/run.sh`. It creates its seed and trust file in a
temporary directory and commits no key material.

## Install and use

Obtain the publisher's public key through a separately verified channel. Review
which exact website domains and API origins it may authorize, then create a local
trust file. The `public_key` value below describes the required encoding; replace
it with the publisher's actual public key.

```json
{
  "version": 1,
  "keys": [{
    "key_id": "team-2026",
    "public_key": "BASE64_OF_THE_32_BYTE_PUBLIC_KEY",
    "domains": ["service.example"],
    "origins": ["https://api.service.example"]
  }]
}
```

Domains are exact DNS names. There are no wildcard scopes or automatic subdomain
permissions. Origins must be canonical origins, without paths or trailing `/`.
Only endpoints in these locally approved origins can compile. One key can
authorize several domains and origins; every domain under that key can use any
of its listed origins. Use separate keys when those authorities must differ.

```sh
export REIFY_PROFILE_TRUST=/path/to/reviewed-trust.json
export REIFY_PROFILE_REGISTRY=https://registry.your-organization.example/profiles/v1/
reify pull service.example
reify profiles
reify https://service.example 'search'
reify call https://service.example search_items '{"q":"rust"}'
```

These `.example` addresses illustrate your own deployment; they are not hosted
Reify services. `--registry` can replace `REIFY_PROFILE_REGISTRY` on `pull`.
The download is `<registry-directory>/<canonical-domain>.json`. A successful pull
prints one JSON receipt with `domain`, `revision`, `key_id`, `payload_digest`,
`tools`, and `changed`. Repeating the same signed envelope returns `changed:false`
without rewriting the snapshot. Invalid downloads exit nonzero without a receipt.

`--profile-dir` / `REIFY_PROFILE_DIR` selects the local profile directory. The
default is `$XDG_DATA_HOME/reify/profiles`, falling back to
`$HOME/.local/share/reify/profiles` on Unix, or
`%LOCALAPPDATA%\reify\profiles` on Windows. Relative `XDG_DATA_HOME` values are
ignored. `--profile-trust` / `REIFY_PROFILE_TRUST` selects the trust file; its
default is `<profile-dir>/trust.json`. Put global options before a root URL:

```sh
reify --profile-dir ./local-profiles --profile-trust ./reviewed-trust.json \
  pull service.example --registry https://registry.your-organization.example/v1/
reify --profile-dir ./local-profiles --profile-trust ./reviewed-trust.json serve
```

Downloads require HTTPS. HTTP is accepted only for literal loopback IPs such as
`http://127.0.0.1:8123/v1/` or `http://[::1]:8123/v1/`, for local fixtures. DNS
`localhost`, remote cleartext URLs, embedded credentials, fragments and registry
queries are rejected. Redirects, proxies, cookies, decompression and implicit
retries are disabled. Only HTTP 200 is accepted. The body is capped while reading
even without Content-Length. The full request/body deadline is `min(--timeout,
30s)`; connection establishment is capped at ten seconds within that deadline.
Registry responses and request URLs are not included in network error messages.
Downloads use the shared transport's DNS, pending TCP and stream admission;
early data is disabled. Dropping a response releases its stream lease.

## Mount and refresh policy

The normal mount order is the process cache, an embedded profile, an installed
community profile, then live SSR/Chromium discovery. Community matching requires
the exact canonical target domain, a default HTTP(S) port and no URL credentials.
Unlike embedded domain-family matching, a profile for `service.example` does not
match `api.service.example`. A goal selects all tools tied for the strongest
keyword match; singular/plural variants match. Unrelated goals fall through to
live discovery. Without a goal, all tools are advertised, including mutations.
Advertising a tool never executes it.

Embedded plans always take precedence. Community tools receive derived
`community`, `signed-profile`, method, domain, revision and key provenance tags;
they cannot impersonate the embedded `prewarmed` fast path. Their schema
validators and MCP definitions use the usual generation preparation path.
Mutation annotations are derived from the actual HTTP method.

`serve`, root compile/mount, local `call`, `profiles`, and `watch` load a verified
offline snapshot once at process startup. Mounting does not contact the registry.
Expiry is rechecked on each profile selection, and a community mount's ordinary
five-minute TTL is capped at the profile's remaining validity. Watch refreshes
also recheck validity. `--fresh` / `--no-profile`, MCP `fresh:true`, and the server
builder's live recovery path bypass both catalogs. Probe and benchmark commands
continue to use live discovery. Remote `call --gateway` uses the gateway's catalog.

Restart a gateway/watch process after installing an update or changing trust.
Existing immutable catalogs, mounts and in-flight operations are not a live
revocation service. A new process re-verifies every installed envelope against
current policy and the current clock. Individual expired, revoked, or invalid
profiles are disabled with a diagnostic; built-in/live discovery remains
available. An invalid snapshot structure or a missing/malformed required trust
file is an error. `--fresh` bypasses local community storage when recovery is needed.

Profiles contain no session bundle or configurable request headers. Mount auth
starts empty. Credentials still resolve for the actual rendered API origin via
the ordinary execution/bridge policy. A website cookie is not automatically an
API token. Publishers must not embed secrets in static URL or body literals.

## Publisher format

The decoded payload is strict version-1 JSON. Timestamps are Unix seconds in UTC;
`issued_at` must not be in the future, `expires_at` must be later than now, and
validity cannot exceed 90 days. Use a trusted local clock. The domain must already
be canonical lowercase ASCII (IDNs use their `xn--` representation). Revisions
are positive `u64` integers, increasing per domain across key rotations.

For example, write the following structure with current timestamps before signing:

```json
{
  "version": 1,
  "domain": "service.example",
  "revision": 1,
  "issued_at": 1795737600,
  "expires_at": 1795824000,
  "name": "Service API",
  "description": "Public item search.",
  "tools": [{
    "name": "search_items",
    "description": "Search public items.",
    "method": "GET",
    "endpoint": "https://api.service.example/items?format=json",
    "keywords": ["search", "find"],
    "parameters": [{
      "name": "q",
      "type": "string",
      "description": "Search words.",
      "required": true,
      "binding": {"in": "query", "name": "query"}
    }]
  }]
}
```

The timestamp literals are illustrative, not a permanently valid published
profile. The verification script generates current timestamps automatically.

Supported methods are uppercase GET, HEAD, OPTIONS, POST, PUT, PATCH and DELETE.
All plans execute buffered HTTP; subscription, workflow, document-reader and raw
compiled-tool formats are not accepted by this registry version. Tool/argument
names use lowercase ASCII letters, digits and `_`, begin with a letter, and are
at most 64 bytes. The bootstrap name `reify` is reserved. Tool names must be unique.

Arguments are strictly typed `string`, `integer`, `number` or `boolean`; arbitrary
schemas, `$ref` resolution and executable plugins are not accepted. Bindings are:

| Binding | Contract |
| --- | --- |
| `{"in":"query","name":"wire_name"}` | Percent-encoded query input. May be optional. Duplicate/shadowed wire names are rejected. |
| `{"in":"path"}` | One whole `{argument}` path segment. Required string/number; encoded as one segment at invocation. Empty/dot arguments fail execution. |
| `{"in":"body"}` | Required primitive inserted into an exact `"{argument}"` string in `body_template`, preserving its JSON type. |

Endpoint templates must be canonical URLs with a path and a locally approved
origin. Placeholders cannot occur in the scheme, authority, query or fragment,
or inside a partial path segment. Every placeholder must have a matching declared
binding, and every path/body binding must be used. Optional `body_template` is a
JSON value; absent/null means no body. GET, HEAD and OPTIONS cannot carry one.
Optional `required_auth_keys` lists unique lowercase HTTP header names only,
without credential values. Other fields and duplicate keys are rejected at every
level, including inside body templates.

The signed envelope contains exactly `format`, `key_id`, `payload` and `signature`.
Its format is `reify-profile-v1`. Payload is standard padded Base64 of the exact
UTF-8 JSON bytes; signature is standard padded Base64 of a 64-byte Ed25519
signature. The key ID is 1–64 ASCII letters, digits, `_` or `-`. Sign these bytes
using ordinary Ed25519 (not Ed25519ph):

```text
b"reify:profile:v1\0" || key_id.as_bytes() || b"\0" || payload_bytes
```

JSON does not need canonicalization: verification authenticates the original
bytes before interpreting the payload. Reformatting the payload changes the
signature. The format context and key identifier prevent cross-format reuse or
key relabeling. Verification uses `ed25519-dalek::VerifyingKey::verify_strict` and
rejects weak public keys.

The publisher example accepts a raw 32-byte private seed file and never prints
it. Store that file outside the repository, with restricted permissions. It
creates a new envelope file and prints only public key material:

```sh
umask 077
openssl rand -out /secure/path/profile-signing.seed 32
cargo run --locked -p reify-core --example sign_profile -- \
  /secure/path/profile-signing.seed team-2026 service-profile.json service.example.json \
  > publisher-public.json
```

Supply an existing secure parent directory. Keep the key ID stable for that key;
publish the envelope at your registry's `service.example.json`. The signer signs
the supplied bytes; consumers still validate the full plan and local policy.
Do not publish or commit the seed. No example/test key is a production trust root.

## Persistence, rotation and bounds

`installed.json` is one bounded snapshot containing original signed envelopes
and domain revision/digest receipts. A stable `.install.lock` serializes the
rollback check and publication across processes. Contending writers fail with a
capacity error and can retry. Writers sync a private temporary sibling, atomically
replace the snapshot, and sync its directory on Unix. Handled failures remove the
temporary file. The lock releases when its handle closes, including process exit;
the lock filename persists intentionally. A crash may leave an orphan temporary
file. New directories/files use Unix modes 0700/0600; Windows inherits local ACLs.
CLI compilation requires Rust 1.89+ for portable native file locking.

A lower revision is rejected. A different payload at the same revision is also
rejected, even with a valid signature. An identical payload may be re-signed by
a newly trusted key without resetting its revision. Revoke a key by removing it
from local policy; `{"version":1,"keys":[]}` explicitly disables every key.
Expired/revoked entries retain their receipts so re-pulling an older revision
does not silently restore it. A valid higher revision can replace a disabled row.

Rollback protection is relative to retained trusted local state. Deleting,
editing or restoring an older snapshot can defeat its watermark. Protect and
back up that directory. This is scoped publisher trust, not proof of website
ownership or a full TUF repository: there is no global latest-version authority,
automatic root rotation, transparency log, or protection against a registry
withholding an update until an already signed profile expires. Embedded plans
remain available independently. Full catalogs do not evict existing receipts;
administrative removal must account for the loss of rollback history.

| Boundary | Limit |
| --- | --- |
| Signed envelope / decoded payload | 256 KiB / 128 KiB |
| Local trust JSON / signing keys | 64 KiB / 64 keys |
| Domains and origins per key | 128 each, explicit and unique |
| Installed/catalog entries | 64, including disabled retained receipts |
| Tools per profile / arguments per tool | 32 / 32 |
| Keywords per tool / credential names | 32 / 16 |
| JSON body template | Depth 16, 4,096 value nodes |
| Validity | At most 90 days |
| Snapshot bytes | `64 × (256 KiB + 1 KiB)` |

These are input/count bounds, not whole-process memory or total disk bounds.
The local directory and policy are operator-owned state, not a sandbox against
a hostile filesystem owner. Normal JSON/plan failures use `ReifyError`; no new
library unwrap/expect/panic paths are introduced.

## Rust embedding and verification

`reify-core::profiles::registry::TrustStore::from_json` loads local policy;
`verify(envelope, expected_domain, now)` returns an immutable `VerifiedProfile`.
`ProfileCatalog::new` accepts only those verified values and rejects duplicates
or excess entries. Supply `Arc<ProfileCatalog>` through
`BrowserAppBuilder::with_community_profiles`; library construction performs no
implicit filesystem or registry access. The CLI's `profiles::load` and `install`
functions expose the bounded persistence boundary separately.

```sh
scripts/verify-profiles.sh
scripts/verify-profiles.sh --release
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The profile script needs Python 3 and OpenSSL in addition to Cargo. It covers
the publisher example and independent signature verification as well as real
CLI pull/idempotence/tamper/offline use. Rust tests cover malformed JSON and plans,
domain/origin limits, signatures, expiry, rollback, key rotation, full storage,
atomic publication, writer contention, server TTL/freshness/precedence, watch
selection, MCP annotations, and real encoded GET/POST dispatch.
