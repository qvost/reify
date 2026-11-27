# Workflow macro chaining

Reify can compile an explicit sequence of mounted HTTP JSON tools into one MCP
tool. A recipe supplies literal argument templates, typed dependencies on input
or earlier JSON responses, and a final output selection. The compiler pins each
source tool's execution plan and schema; no browser-captured response values or
credentials become recipe defaults.

“One atomic tool” means one `tools/call` request and one final result. Calls run
sequentially and stop at the first failure. HTTP APIs do not offer a shared
transaction: **earlier writes cannot be rolled back**, and a lost response may
follow a successful write. Reify reports partial progress and possible side
effects. Do not automatically retry a failed or disconnected mutation workflow.
Concurrent invocations can interleave upstream; there is no global transaction lock.

## Compile and invoke

1. Call the existing `reify` MCP tool with `{"url":"https://your-service.example"}`
   (and the same optional `goal` you will use below). Inspect the returned tool
   names and input schemas.
2. Author a recipe against those exact tool names. Call `reify` again with the
   URL, goal, and a `workflow` recipe. Compilation performs no workflow calls.
3. Use the **new** mount token returned by compilation when invoking the macro.
   The original website mount remains usable. Each composition gets an isolated
   mount containing just the macro.

For a service exposing `search_items(query)`, `read_item(item_id)`, and
`save_item(body)`, the executable example is
[`examples/workflows/find-and-save.json`](examples/workflows/find-and-save.json).
Its search response has an `items` array with string IDs; the detail response
has an integer `id`; the write response contains `saved`. The regression fixture
serves those real HTTP exchanges and executes this exact example file.

Bootstrap arguments (substitute the full example JSON for `workflow`):

```json
{
  "name": "reify",
  "arguments": {
    "url": "https://your-service.example",
    "workflow": {
      "name": "inspect_first",
      "description": "Search and inspect the first matching item.",
      "inputSchema": {
        "type": "object",
        "properties": { "query": { "type": "string" } },
        "required": ["query"],
        "additionalProperties": false
      },
      "steps": [
        {
          "id": "search",
          "tool": "search_items",
          "arguments": { "query": null },
          "bindings": [
            { "target": "/query", "source": { "from": "input", "path": "$.query" } }
          ]
        },
        {
          "id": "inspect",
          "tool": "read_item",
          "arguments": { "item_id": null },
          "bindings": [
            { "target": "/item_id", "source": { "from": "step", "step": "search", "path": "$.items[0].id" } }
          ]
        }
      ],
      "output": { "from": "step", "step": "inspect", "path": "$" }
    }
  }
}
```

This is the `params` object of a standard MCP `tools/call` request, not a separate
JSON-RPC method. Include Reify's usual protocol metadata and HTTP headers, as for
ordinary compiled tools (see [server routing](crates/reify-server/README.md#stateless-routing)).
The bootstrap tool's discoverable input schema includes the complete recipe shape.

Invoke the example macro with these `tools/call` parameters:

```json
{
  "name": "find_and_save",
  "arguments": { "query": "rust", "title": "A useful item" },
  "_meta": { "reify/mount": "TOKEN_FROM_WORKFLOW_BOOTSTRAP" }
}
```

On success, MCP `structuredContent` contains:

```json
{
  "result": { "id": 42, "ok": true },
  "completedSteps": ["search", "inspect", "save"]
}
```

Intermediate JSON stays inside the invocation unless explicitly selected as the
output. `Accept: text/event-stream` returns one final MCP message; workflows do
not publish incremental intermediate results. JSON delivery uses the same final
value. Disconnecting cancels the owned sequence; it does not undo upstream writes.

For in-process Rust consumers, use `reify_synth::workflow::compile(&recipe, &tools)`
and `reify_server::proxy::UpstreamProxy::execute(&tool, &arguments, &auth)`.
`ExecutionSpec.pipeline` stores the resolved steps and output selection. Old
single-request plans omit `pipeline` and retain their original behavior.

## Data binding and validation

- A step ID and macro name are ASCII identifiers, at most 64 bytes, beginning
  with a letter or underscore. IDs must be unique; references can only point to
  earlier steps. The output may reference any successful step or invocation input.
- `arguments` is a literal JSON object (defaults to `{}`). Each binding replaces
  an **existing**, distinct, nonoverlapping RFC 6901 JSON Pointer slot. Escape `/`
  as `~1` and `~` as `~0` in pointer keys. The root cannot be replaced. A `null`
  template slot does not make the resulting input nullable: the actual resolved
  arguments still have to satisfy the source tool's schema.
- Sources are `{"from":"input","path":"$.query"}` or
  `{"from":"step","step":"search","path":"$.items[0].id"}`. Values retain
  JSON types, including arrays, objects, numbers, booleans and null. There is no
  string interpolation or type coercion in bindings. Ordinary request rendering
  still percent-encodes path segments and query values and honors JSON/form bodies.
- JSONPath is a deliberately **singular subset**: `$`, `.member`, `[0]`, and
  `["quoted member"]`. Shorthand members use ASCII letters, digits and underscores
  and cannot begin with a digit. Use double-quoted selectors for all other keys.
  Null is a selected value; a missing member, wrong container type or out-of-range
  index fails. Negative indices, wildcards, recursion, slices, unions, filters,
  single-quoted selectors and executable expressions are rejected.
- Public inputs and every input-derived binding are checked before the first
  request. Steps with no response dependencies are rendered in that preflight.
  Dynamic step arguments are validated after their responses become available
  and before dispatch. A source tool's declared output schema is checked before
  its response can feed another call. The final macro output is also validated.
- Only ordinary HTTP JSON tools from the selected source catalog are accepted.
  Unknown or ambiguous tools, nested macros, document readers, subscriptions,
  dynamic destination authorities, URL credentials, fragments, CONNECT and TRACE
  are rejected. The recipe cannot invent a new endpoint. Static authorities
  remain those of the pinned tools; redirects remain disabled.

Recipes are explicit. Observing similar request/response values is insufficient
to infer causality safely, especially around writes. Branching, fan-out, loops,
compensation, cross-mount references, Set-Cookie propagation, and response-derived
credentials or headers are outside this version's contract.

## Failure and lifecycle contract

Input/preflight validation errors use JSON-RPC invalid-parameters responses.
After execution begins, failures use MCP `isError: true`, with a JSON failure
report encoded in the standard text content block:

```json
{
  "completedSteps": ["search", "inspect"],
  "failedStep": "save",
  "mayHaveSideEffects": true,
  "reason": "upstream_step_failed"
}
```

`completedSteps` lists only steps with a successful HTTP status, bounded JSON
body, and valid declared output schema. `failedStep` is null when final output
selection/validation failed after all steps. `mayHaveSideEffects` becomes true
before attempting any mutating step, conservatively including ambiguous writes.
Failure reports omit upstream bodies, URLs, arguments and credential values.
Cancellation by the caller may prevent any failure report from being delivered.

Reason codes are `invalid_step_arguments`, `upstream_invocation_failed`,
`upstream_step_failed`, `step_response_is_not_json`, `response_budget_exceeded`,
`step_response_schema_mismatch`, `invalid_workflow_output`, and `deadline_exceeded`.
A lower-level request deadline may report `upstream_invocation_failed` first.

Workflow steps bypass the HTTP response cache and its background revalidation.
The server does not replay a workflow or retry a step on HTTP overload. Transport
connection establishment retains the existing protocol negotiation rules; no
mutation is automatically retried. Mutating workflows fence response-cache fills
at both invocation boundaries, including failures and cancellation. Each step
uses the normal authentication, bridge-session lookup, credential expiry, rate
limit, circuit breaker, TLS, and bounded body paths. Bridge credentials are
resolved separately at every step. Static required credentials are also checked
for every step during preflight.

Composed mounts inherit the source snapshot's original `created_at`, TTL and
credential expiry. Composition cannot renew a session. They share the existing
bounded application store and physical preparation admission, and cannot evict
live mounts at capacity. Plans do not silently change after source healing;
recompile a recipe to adopt new source definitions. Workflow failures never
trigger website recompilation that would discard the recipe or replay its steps.

| Bound | Limit |
| --- | ---: |
| Ordered steps | 2–8 |
| Bindings per step | 64 |
| Recipe JSON bytes | 256 KiB |
| Resolved plan JSON bytes (including pinned source schemas) | 4 MiB |
| Invocation / resolved step argument JSON bytes | 1 MiB |
| One upstream response body | 4 MiB |
| Combined retained response JSON bytes | 4 MiB |
| Entire invocation deadline | 20 seconds |
| Concurrent owned workflow invocations per process | 64 |
| JSONPath UTF-8 bytes / selectors | 1,024 / 64 |

A workflow invocation owns its admission slot and current upstream request.
Dropping it releases capacity and prevents later steps from starting. No detached
workflow execution task survives a canceled call. Preparation workers retain
admission until their physical work completes even when their caller cancels.

## Reproduce verification

```sh
scripts/verify-workflows.sh
scripts/verify-workflows.sh --release
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The tests run the committed example through the real compiler, proxy, local HTTP
server and MCP router. They cover ordered typed bindings, path escaping, explicit
writes, cache bypass, JSON and SSE delivery, independent mount identity, failures
and schema drift, credential checks, response limits, deadline ownership,
admission, and cancellation. They require no external network or Chromium.
