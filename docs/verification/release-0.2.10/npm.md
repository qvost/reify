# npm metadata verification

Verified on 2026-12-12 against baseline
`8bc85b74eccbf3bf0fdca2f2f88ddc45e2816a42`. Full React metadata was
7,209,119 bytes, above the existing 4,194,304 byte upstream limit. The abbreviated
installation representation was smaller but omitted `description`. Projection
previously ran only after the full response was downloaded.

Explicit selections containing only `name`, `description`, `dist-tags` or one tag
such as `dist-tags.latest` now use the unchanged embedded `get_package` schema
with two reads. Reify fetches the actual tags, then the exact manifest identified
by `latest`. The selected description comes from that manifest and can differ
from the full document's most recently published description. Missing descriptions
stay absent. All returned tags remain available for projection. Identity
mismatches, invalid tag paths and malformed responses fail without a full metadata
fallback. Modified or installed plans retain their existing execution behavior.

Each upstream response keeps its 4,194,304 byte cap. The two reads share one
20 second execution timeout. Accepted tags and manifest must together serialize
to at most 4,194,304 JSON bytes. The final metadata JSON, before the MCP envelope,
has the same separate limit. This does not cap peak memory at 4 MiB. The retained
tags coexist with the second body buffer and parsed JSON. Proxy caches,
allocations and serialization can retain additional copies. There is no combined
raw download or process memory budget across the reads. Each read uses the
existing proxy validation, tenant, credential, sandbox, retry and rate limit
path. The composite result advertises zero freshness.

Focused checks passed:

- 23 handler tests, including nine npm cases for scoped encoding, real tags,
  absent descriptions, identity mismatches, hostile version paths, schema errors,
  upstream failures, individual and aggregate byte limits, and the shared deadline.
- Six core profile tests and seven deterministic npm MCP tests. The latter cover
  unchanged full documents, other plans and JSON/SSE schema error equivalence.
- One explicitly invoked live MCP test. React and `@types/react` returned
  equivalent selected JSON/SSE content and preserved multiple tags. Unselected
  React metadata and selections containing `versions` still hit the 4 MiB cap.
- Server library clippy with `-D warnings`, formatting and diff checks.
- The two unchanged frozen CLI tasks. The baseline failed `npm-react` and passed
  `npm-react-version-manifest`. The candidate passed both. This selected run does
  not rescore the complete suite or erase the historical 19/21 result and npm
  failure. The manifest remains SHA-256
  `d9899b67a7771dbf772f702e464425f8018ff5345c3dafb01edb7dbfda41cd68`.

The first focused attempt failed seven fixture assertions because the HTTP client
adds `Accept: */*`. The corrected assertion rejects the abbreviated npm media
type. The failed log is retained alongside the successful rerun. Three earlier
lock acquisition attempts timed out without executing Cargo or CLI checks.
All subsequent Cargo and CLI phases held `/tmp/reify-release-20261212.lock`, used
two Cargo jobs and `target/reify-npm-cargo`. No browser phase was needed.

Both binaries report `reify 0.2.9`; release version changes belong to integration.
The verified baseline binary SHA-256 is
`f108e9ba333fbbbbe12b390839591fcfee0dbf642ae31725baaf1831cc60b6b7`.
The candidate is
`c650faa15bdda3b62f70d540f21490d1a175174fb775f21b508c059adba99a7f`.
Its build receipt records the command, task target, binary digest and 276
Rust/TOML/Cargo.lock hashes unchanged across the run. The frozen evaluator's
generic provenance field is unchanged; this separate receipt identifies the build.

Local evidence is under `target/reify-evidence/release-0.2.10/npm/`:

- `diagnosis.json`, `bounded-upstream.json`, `historical-npm.json` and
  `acceptance-and-bounds.json` preserve public summaries, hashes and bounds.
- `baseline-cli/report.json` retains the reproduced failure.
- `attempt-2/focused-identity.json` records build and check identity.
- `attempt-2/candidate-cli/report.json` records both frozen task passes.
- `handler-tests.log` retains the initial fixture failures; `attempt-2/*.log`
  contains the successful focused checks.

Upstream bodies, request headers and raw CLI diagnostics are not retained.
