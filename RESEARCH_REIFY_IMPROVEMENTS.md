# Reify improvement brief: context, completion, and warm dispatch

Date: 2026-11-28

This note tracks verified changes and measured evidence for three outcomes:
fewer tokens spent describing tools, more tasks completed on the first attempt,
and lower warm in-process dispatch cost. Claims from the public Shaligram Labs
site are product context, not a substitute for this repository's controlled
fixture.

The [Reify research page](https://shaligramlabs.vercel.app/research/reify)
reports 380 versus 24,100 initial schema tokens, 92.5% task completion, 4.15 µs
in-process router dispatch, and 9.0 µs profile mounting. These are author-reported
paper/system results.

## Latest verification and measurement — 2026-11-28

The release benchmark used five cold trials and 100 paced warm calls per side
against the controlled `catalog-v1` loopback fixture. Reify measured 269
discovery-context tokens, 100/100 repeated held-out input classifications,
0.790 ms warm p50 / 1.044 ms p95, and 1825.071 ms cold p50. The scripted
Chromium/DOM side measured 536 tokens, 100/100 classifications, 3.503 ms warm
p50 / 4.511 ms p95, and 316.640 ms cold p50. The cold paths do different work
and should not be compared as a speed ratio. Each five-run schema score repeats
the same twenty cases; it is not 100 unique examples. Full measurements,
boundaries and local artifact paths are in [BENCHMARKS.md](BENCHMARKS.md).

The measured Fat-LTO binary SHA-256 is
`131a9c85f600a0b4fcfc454cefd486ce904520cfc61b18caa110878af44508c5`. This run
verifies the public benchmark path and compact bootstrap context; it does not
isolate binding-call or in-process `tools/call` latency or prove a causal
improvement against the earlier benchmark.

### Implemented and verified

- **Workflow schema access:** the `reify` tool points to the
  `reify://schemas/workflow-recipe` resource. The complete schema is directly
  readable there without adding it to empty or per-mount resource catalogs.
  Workflow requests still pass through the workflow compiler's full validation.
- **Compact bootstrap:** the workflow property uses a small object schema and
  the detailed contract is available as the resource above. The real benchmark
  measured 269 context tokens, below the 280-token guard. The broad object
  property is a discovery hint; server-side recipe validation remains
  authoritative.
- **Search-form constraints:** read-only probing captures requiredness, text
  length bounds, and small single-select enums for the matching GET form, and
  synthesis conservatively merges compatible hints. This is a subset of HTML
  form semantics, not a general task-completion claim.
- **Validation errors:** invalid MCP tool arguments return JSON-RPC `-32602`
  with a bounded path and expected schema hint, without echoing submitted values.
- **Prepared bindings:** Rust, Python and Node expose reusable prepared plans
  and sessions with pooled HTTP transport. Packaging verification passed for
  Rust, both Python wheel paths, generated Node declarations, TypeScript, and the
  packed Node addon on Node 24.12.0.
- **Bounded results and lookup:** large repetitive JSON arrays are compacted
  with an explicit partial-result notice and retained long strings are shortened;
  prepared server generations use indexed tool-name lookup.

Verification passed: `cargo fmt --all -- --check`, warning-denied workspace
Clippy, `cargo test --workspace`, and `scripts/verify-bindings.sh`. These checks
cover the changed behavior, not end-to-end task completion across arbitrary
websites or binding performance improvements.

## Historical Sprint #2 ablation

The earlier ablation proposed shrinking the always-loaded `reify` bootstrap.
Its retained Sprint #2 representation had 866 `cl100k_base` tokens: 707 for the
bootstrap tool and 158 for the task tool. Removing the `workflow` property in a
static ablation counted 263 tokens; shortening the description as well counted
232. These are counterfactual measurements on that saved representation, not
runtime measurements of the current schema. The current real `tools/list` result
is measured at 269 tokens and includes the bootstrap plus synthesized tool.

The ablation re-encoded the saved compact JSON from
`/tmp/reify-sprint2-iteration5-bench/report.json` with `tiktoken` 0.14.0 and
`cl100k_base.encode_ordinary`. Its original context SHA-256 was
`315f830596fdb4fb9acf5de3abd8a32c7fd49b2f25a7761e4c13fa78cb64e974`. That
artifact may not exist in another checkout; the versioned benchmark can
regenerate the current measurement.

## Verified code and benchmark status

The new benchmark measures an HTTP `tools/call` with validation, production
resilience policy, upstream fetch, and full JSON result handling. Its 0.790 ms
warm p50 and 1.044 ms p95 are end-to-end fixture observations, not an isolated
router dispatch measurement. The earlier 5.9 µs figure remains scoped to the
in-process `tools/list` fixture; these timings must not be compared directly.
See [PERFORMANCE.md](PERFORMANCE.md) and
[`crates/reify-server/examples/hot_paths.rs`](crates/reify-server/examples/hot_paths.rs)
for that separate boundary.

`PreparedApp` retains validators, renderers, headers, raw definitions, and an
indexed tool-name lookup ([`store.rs`](crates/reify-server/src/store.rs)). Shared
Rust, Python, and Node APIs now provide `PreparedPlan` and `PreparedSession`;
the latter uses a reusable HTTP pool. The binding tests verify request behavior
and connection reuse, but no before/after binding performance claim is made.

The probe and synthesis path now conservatively incorporates matching form
constraints. Five repeated held-out runs classify 100/100 cases, representing
20 unique labelled examples. This is input-schema classification, not
end-to-end autonomous task completion. Broader tasks and protocol coverage
remain useful follow-up evaluation work.

## Remaining design and evaluation work

### Reduce the schema/context bill

### Keep workflow discovery compact and its contract strict

The bootstrap now points to the directly readable
`reify://schemas/workflow-recipe` resource, while the workflow property remains
small in `tools/list`. The workflow compiler continues to validate recipes
against the full schema before execution. The actual fixture measured 269
context tokens. Keep the resource available without advertising it in empty or
unrelated per-mount catalogs, and retain the strict compiler contract.

This is consistent with provider guidance to defer rarely used tools and load
only the tools needed for a task ([OpenAI tool search](https://developers.openai.com/api/docs/guides/tools-tool-search),
[Anthropic advanced tool use](https://www.anthropic.com/engineering/advanced-tool-use)).
It also fits MCP's rule that `tools/list` is a current set that must not change
as a side effect of another request; a search call should return a handle or
explicit tool definition, rather than silently mutating a connection's list
([MCP tools specification](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)).

### Remove redundant schema bytes, preserve constraints

Run a byte/token ablation pass over every generated schema:

- Omit `$schema` when the emitted schema is Draft 2020-12. MCP says that is the
  default when `$schema` is absent.
- Keep `required`, `additionalProperties: false`, enums, bounds and formats when
  they are supported by evidence. They are cheap compared with a retry caused by
  an invalid call. For an empty-input tool, use the explicit empty object form
  recommended by MCP.
- Sort properties and tool definitions deterministically. MCP explicitly connects
  deterministic tool ordering with client caching and LLM prompt-cache hit rate.
- Give each tool one compact description containing operation, when to use it,
  and the important limitation. Avoid repeating endpoint URLs and transport
  details already represented in metadata. Anthropic's tool guidance recommends
  clear descriptions, meaningful namespacing, consolidation of related operations,
  and high-signal responses ([Define tools](https://platform.claude.com/docs/en/agents-and-tools/tool-use/define-tools)).

Do not add examples to every tool by default. Anthropic documents roughly 100–200
tokens per input example; reserve examples for nested or format-sensitive
arguments and validate them against the schema first.

### Add lazy search only when the catalog warrants it

Reify's current per-mount selection cap is five endpoint tools, so a generic
search layer is unlikely to beat the bootstrap split for small mounts. For
multi-target sessions or embedded profile catalogs, add a compact stable
`search_tools(query, domain?, capability?)` surface that returns names, short
descriptions and opaque tool IDs; load the full schema only with
`describe_tool(id)`. A client adapter can map that to OpenAI/Anthropic deferred
tool loading. Gate this mode by measured catalog size (for example, >8 tools or
>2,000 context tokens), because search adds a model/tool round trip and a
selection failure mode.

## 2. Raise task completion and fidelity

### Extend page-derived constraints carefully

The read-only probe now extracts requiredness, text length bounds, and small
single-select enums for a matching GET form. Further candidates include
`pattern`, richer input types, checkbox semantics and disabled controls. Merge
new observations conservatively into JSON Schema, binding hints only to the
verified matching form, observed endpoint and named control. Matching a
coincidental parameter on another form is insufficient. Retain source authority
and conflicts instead of overriding an API contract. Never infer an enum from
one selected value or treat a speculative form as permission to mutate. The HTML
standard defines these controls and constraint validation ([HTML form-control
infrastructure](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#constraint-validation)).

The Sprint #2 held-out cases exposed false accepts for an empty query and an
unsupported category. The current fixture's extracted schema rejects both while
retaining all 20 valid and invalid classifications. Keep those cases as
regressions and require new constraints to improve rejection without reducing
valid-case acceptance.

### Improve results and failures safely

The server returns bounded JSON-RPC `-32602` errors for invalid arguments, with a
JSON path and expected-schema hint; submitted values are not echoed. Broader
failures could use structured stage and retryability data where safe. Preserve
the security boundary: never include credentials, compiler internals, or full
request bodies. MCP recommends actionable tool errors so callers can self-correct
([MCP tool errors](https://modelcontextprotocol.io/specification/2026-07-28/server/tools#tool-result)).

Output schemas and result projection remain potential improvements for ordinary
wire tools. Advertise output constraints only when the server can keep satisfying
them; a closed schema inferred from a few samples could reject legitimate new
fields. Keep full-result access when callers need fidelity. MCP defines
`outputSchema` and recommends client validation ([MCP tools specification](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)).

### Measure completion as a task metric

The benchmark's 20-case schema classification is diagnostic, not task completion.
Build a balanced corpus of 20–50 deterministic end-to-end tasks per protocol
family: read, search, pagination, optional fields, malformed inputs, auth failure,
stale-schema recovery, workflow partial failure, SSE/WebSocket cancellation, and
one explicitly authorized mutation. A task passes only when final results,
upstream call counts, arguments and side effects match the fixture. Report pass@1
and repeated-run consistency, and publish per-task failures rather than only an
aggregate. Anthropic recommends balanced task evaluations and pass@k/pass^k
where reliability matters ([Demystifying evals](https://www.anthropic.com/research/demystifying-evals-for-ai-agents)).

## 3. Measure warm dispatch at each boundary

### Prepared native plan/session

The shared binding API now exposes `PreparedPlan` and `PreparedSession`. A plan
retains the compiled tool and validator; a session combines it with a reusable
HTTP pool and validates/renders each call before dispatch. Rust, Python and Node
tests exercise these paths and connection reuse. Keep one-shot APIs as
compatibility wrappers. No before/after binding latency or allocation claim has
been measured.

### Separate benchmark scopes

The in-process `tools/list` fixture in `hot_paths.rs` measures cached definitions
and serialization. The public `reify bench` command measures production HTTP MCP
`tools/call`, including validation, resilience policy, upstream fetch and full
result checking. A dedicated native-session benchmark should measure persistent
`Transport` plus `PreparedSession` separately. Each sample should verify the
complete result, exact upstream call count and absence of cache shortcuts. Report
p50/p95, allocations if available, bytes copied and preparation time; run first
at concurrency 1, then a bounded concurrency matrix. Do not compare microsecond
in-process values directly with millisecond HTTP measurements.

## Remaining implementation and evaluation order

1. Add 20–50 deterministic end-to-end tasks per supported protocol family.
2. Add output schemas or projection only where evidence supports them without
   rejecting legitimate response fields.
3. Extend page-derived constraints beyond the currently supported form subset.
4. Measure in-process `tools/call` and native binding sessions independently,
   including preparation cost and full-result checks.
5. Add lazy search/describe only if larger catalogs show a benefit over its extra
   round trip.

## Limits and risks

- Token counts depend on the selected tokenizer and serialized metadata. Keep
  the existing `cl100k_base` count for continuity and add raw bytes plus the
  target client's actual tool payload.
- A shorter schema can hide useful constraints. Every ablation must run the
  balanced valid/invalid corpus and the end-to-end task suite.
- Tool search can improve large-catalog selection but can hurt small tasks by
  adding a round trip. Gate it by measured catalog size.
- Output projection can improve context usage while losing fields needed by a
  caller. Make projection explicit or retain a full-result mode.
- Prepared handles must remain generation- and tenant-scoped. Never share
  validators, headers, credentials or response caches across those boundaries.
- The public Shaligram Labs product page and its aggregate research claims are
  useful for prioritization, but this repository's fixture, exact boundaries and
  retained evidence remain the basis for release decisions.

## Primary sources

- [MCP Tools specification, 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- [OpenAI tool search](https://developers.openai.com/api/docs/guides/tools-tool-search)
- [Anthropic advanced tool use](https://www.anthropic.com/engineering/advanced-tool-use)
- [Anthropic: Define tools](https://platform.claude.com/docs/en/agents-and-tools/tool-use/define-tools)
- [Anthropic: Code execution with MCP](https://www.anthropic.com/research/code-execution-with-mcp)
- [Anthropic: Programmatic tool calling](https://platform.claude.com/docs/en/agents-and-tools/tool-use/programmatic-tool-calling)
- [Anthropic: Demystifying evals for AI agents](https://www.anthropic.com/research/demystifying-evals-for-ai-agents)
- [Cloudflare: Code Mode](https://blog.cloudflare.com/code-mode/)
- [JSON Schema 2020-12 validation vocabulary](https://json-schema.org/draft/2020-12/json-schema-validation)
- [HTML form-control infrastructure and constraint validation](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#constraint-validation)
