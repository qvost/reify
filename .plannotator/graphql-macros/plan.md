# GraphQL deduplication, page inspection, and captured workflows

## Goal

Keep observed GraphQL operations as the callable tools and use introspection to enrich them without listing duplicate root-field tools. Add one `inspect_page` tool that returns the document, links, and contact points from one fetch. Synthesize bounded workflow tools when adjacent REST exchanges show an unambiguous captured response-to-request value flow.

The MCP multi-app benchmark will demonstrate the behavior: tracker discovery should list only its two observed GraphQL operations, booking should complete with one macro call while executing its three upstream requests, and docs should return the combined result with one call and one fetch.

## Decision and execution path

```mermaid
flowchart LR
  A[Captured frames] --> B[Observed GraphQL operations]
  B --> C[Match endpoint and selected root fields]
  C --> D[Compile observed tools with introspection schema]
  A --> E[Adjacent successful REST exchanges]
  E --> F[Match response JSON values to later request inputs]
  F --> G[Compile bounded workflow recipe]
  D --> H[tools/list]
  G --> H
  I[Static document request] --> J[Parse once]
  J --> K[document + links + contacts]
```

For GraphQL, coverage is endpoint-local and operation-kind-specific. Expand root-level fields from observed selections, including fragments, and skip only covered query, mutation, or subscription fields during introspection discovery. Observed operations continue through the normal compiler path, where the same endpoint schema enriches their input and output schemas.

For workflows, keep the existing individual endpoint tools. Build a macro only from adjacent, successful, same-origin HTTP JSON exchanges whose non-null scalar response value exactly reappears in the next request and whose field names support the same relationship. Use the observed value only to establish the binding; runtime values come from the earlier live response. Expose other required request inputs by step, and use the existing workflow compiler and executor for validation, limits, and fail-fast execution. Skip ambiguous relationships and captures that cannot be represented by the existing workflow schema.

For `inspect_page`, add a document execution kind. Reuse the existing document parser and fetch/cache path, then return `{ "document": ..., "links": ..., "contacts": ... }` as one JSON result. Keep the three existing focused tools available.

## File responsibilities

| Files | Change |
| --- | --- |
| `crates/reify-synth/src/graphql.rs`, `engine.rs` | Filter covered introspection fields; enrich observed operations; append eligible auto workflows. |
| `crates/reify-synth/src/workflow.rs` | Infer and compile eligible captured REST sequences using the existing recipe compiler. |
| `crates/reify-core/src/domain/mod.rs`, `html.rs` | Add the inspector kind and expose its combined parsed result. |
| `crates/reify-server/src/proxy.rs` | Execute the combined document result from one upstream fetch. |
| `crates/reify-synth/tests/` | Cover GraphQL tool deduplication/enrichment and automatic workflow synthesis. |
| `crates/reify-server/tests/document_execution.rs` | Verify one inspector call returns all three views and causes one fetch. |
| `crates/reify-cli/src/commands/bench/multi_app.rs` | Exercise the lean GraphQL list, booking macro, and combined document tool; report MCP calls separately from upstream requests. |

`crates/reify-probe/src/process.rs` and browser process pooling are outside this change.

## Acceptance checks

- The tracker fixture lists its two observed GraphQL tools, no generated duplicates, and their schemas include introspected types.
- The booking fixture produces a workflow that binds the flight identifier from a successful search response into the selection request and carries its live result into the booking request. A generated workflow call executes the full sequence once.
- Ambiguous, unrelated, failed, cross-origin, or non-JSON captures do not create an automatic workflow.
- `inspect_page` returns the same document, links, and contacts as the focused tools, with a single upstream page request.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass.
- Commit the feature on `feat/graphql-macros`; do not push.

## Scope and evidence limits

The named fixtures are the representative proof. Automatic inference is deliberately limited to exact, semantically named scalar links that fit the existing workflow model; it will not guess from merely similar values. The MCP benchmark will verify behavior and count calls. Token changes will be measured from the fixture output rather than claimed in advance.
