# Reify for Node and TypeScript

NAPI-RS source scaffold exposing the actual Reify compiler and HTTP transport in
the Node process. Package: `@shaligram/reify`. Both CommonJS `require` and Node
ESM named imports are supported. The pinned NAPI-RS CLI generates `native.d.ts`;
`index.d.ts` adds the public response and disposal helpers.

Build from source with Rust, npm, and Node 24.12 or later for the development
toolchain (some CLI dependencies require that version):

```sh
cd bindings/node
npm ci --ignore-scripts
npm run build:release
npm test
npm run typecheck
```

```ts
import { HttpClient, induceSchemaJson, normalizeTargetJson, synthesizeJson } from '@shaligram/reify'

const targetJson = normalizeTargetJson('https://example.com', ' Read docs ')
const schemaJson = induceSchemaJson('[{"id":1},{"id":2,"name":"Reify"}]')
const catalogJson = synthesizeJson('https://example.com', '[]', 'read docs')

const client = new HttpClient({ timeoutMs: 20_000, connectTimeoutMs: 5_000 })
try {
  const response = await client.request('GET', 'https://example.com')
  console.log(response.status, response.protocol, response.body.length)
} finally {
  client.close()
}
```

The generated addon uses Node-API 8. This iteration verifies Node 20.20.2 and
24.12.0 on Linux x64. The package declares Node 20.17+; other runtime versions and
platforms require their own verification. The development toolchain has a higher
version requirement than the compiled addon.

The existing compiler functions remain synchronous. Their `Async` variants
(`induceSchemaJsonAsync`, `synthesizeJsonAsync`, `compileWorkflowJsonAsync`, and
`renderRequestJsonAsync`) return Promises and perform compilation on native
workers. Inputs retain the 4 MiB bound; at most eight compiler jobs are accepted
at a time per loaded addon. Preflight rejection can throw synchronously.
HTTP returns a Promise and
runs on NAPI-RS's persistent Tokio runtime. Each invocation copies request bytes
and owns its pool before returning the Promise, so GC or caller Buffer mutation
cannot invalidate an accepted request. Input/preflight errors throw synchronously;
execution errors reject the Promise. Both carry the same `REIFY_*` `error.code`.
The exported `ReifyError` class recognizes native failures with `instanceof`
while preserving those codes and throw timings.

`executeWorkflowJsonAsync` executes a compiled workflow with argument JSON,
optional origin-scoped credential JSON, and a timeout of at most 20,000 ms,
defaulting to 20,000 ms. Its deadline includes worker scheduling, preparation,
and all steps. `probeUrlJsonAsync` returns metadata from one public HTML request;
`probeAndSynthesizeJsonAsync` also returns standard document tools. Both probes
default to 5,000 ms with a maximum of 20,000 ms. These calls return JSON-string
Promises, share the eight-job admission limit, and run on native workers with a
process-lifetime Tokio runtime. Discarding the workflow Promise can leave later
steps running until completion or the original deadline.

Responses retain their `body` Buffer and provide `json(): unknown` and
`text(encoding?: BufferEncoding): string`. `HttpClient` and `PreparedSession`
implement `Symbol.dispose` through idempotent `close()`. Prepared sessions check
declared output schemas before caching eligible anonymous GET responses with
explicit freshness.

`parseDocumentMarkdown`, `parseDocumentLinks`, and `parseDocumentContacts`
extract explicit HTML without browser or network activity. Links and contacts
are returned as JSON strings. `lookupProfile` returns profile metadata and
compiled tools as JSON, or the JSON string `null`; `listProfiles` returns
embedded catalog summaries as JSON.

Discarding a Promise does not cancel native work. Every accepted HTTP exchange
has its own deadline. There is no AbortSignal API in this scaffold. Close rejects
new requests and lets accepted exchanges finish within their original deadlines.
Worker environments have independent JS objects; only Rust-owned data and
process admission are shared. No JS Env, Buffer reference, or class constructor
is cached across workers.

`reify.node` is generated locally and intentionally excluded from Git. The private
source package has no install-time build hook, runtime npm dependencies, platform
downloader, or published binary claim. `npm pack` includes the local binary,
loader, declarations, and this guide; build before packing. Automatic platform
distribution belongs to roadmap milestone 6.

See the repository's [shared binding contract](../README.md) for all APIs,
JSON/integer behavior, credentials, limits, and verification.
