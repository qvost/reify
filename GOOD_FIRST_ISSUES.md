# Starter issues

These 12 scoped tasks are proposals for contributors, not completed integrations
or published GitHub issues. Open an issue or comment on a matching request before
starting. Follow the [contributor guide](CONTRIBUTING.md) and its required checks.

For each profile task, add one or two read tools under
`examples/profiles/<service>/`. Verify the current contract against official API
documentation and link that documentation in the example. Use generated validity
timestamps and test signatures, exact trust scopes, redacted fixtures, and a
loopback execution test. Reuse the
[registry tests](crates/reify-core/tests/profile_registry.rs) and
[server profile tests](crates/reify-server/tests/community_profiles.rs).
Run `scripts/verify-profiles.sh` as well as the workspace checks. No hosted registry,
production signing key, live service account, or production trust-policy change
is required. Keep each task within
[profile v1](COMMUNITY_PROFILES.md#publisher-format); propose unsupported headers
or schema changes separately.

## 1. Add a Notion page-read profile

Add `examples/profiles/notion/` with one page-metadata read operation and a typed
page identifier. Document all required header names and how the caller supplies
them through the execution credential path, including any API-version header.
Done when a signed fixture renders the identifier correctly, returns the mock
page, and rejects missing required credentials. Keep search and writes separate.

## 2. Add a Figma file-metadata profile

Add `examples/profiles/figma/` with one file-metadata read operation and a typed
file key. Document the authorized API credential and exact origin.
Done when a local signed-plan test verifies path encoding, a successful metadata
response, and a missing-credential failure. Do not add asset downloads or writes.

## 3. Add a Discord channel-read profile

Add `examples/profiles/discord/` with one channel-metadata operation using
authorized bot credentials. Document the bot permissions needed for the task.
Done when local fixtures cover the typed channel ID, a successful read, and an
upstream permission error. Do not require a live bot or send messages in tests.

## 4. Add a Vercel deployment-list profile

Add `examples/profiles/vercel/` with one deployment-list operation. Expose only
primitive pagination and project filters supported by the verified API contract.
Done when a signed local fixture verifies query encoding, optional-filter omission,
and the returned pagination data. Keep deployment creation out of scope.

## 5. Add a Cloudflare DNS-read profile

Add `examples/profiles/cloudflare/` with a DNS-record list operation scoped to an
explicit zone identifier. Document the minimum read permission and header names.
Done when a local fixture verifies the zone path, optional record filter, and
credential rejection. Do not add DNS writes or account-wide enumeration.

## 6. Add a Jira issue-read profile

Add `examples/profiles/jira/` with one issue-detail read operation for a specific
reviewed deployment hostname. Document how another operator substitutes their
exact domain and origin before signing and trusting a profile. Never add wildcard
trust. Done when fixtures cover an encoded issue key, a successful read, and
rejection of a second deployment's origin. Keep discovery and writes separate.

## 7. Add a LangGraph tool-call example

Add `examples/langgraph/read-tool/` with a pinned Python manifest and lockfile.
Mount one read tool through the gateway and expose its schema to a graph node.
Follow the [MCP contract](crates/reify-server/README.md#stateless-routing), with an
explicit adapter if the selected client lacks the required headers or metadata.
Done when a fake-model test proves bootstrap, scoped listing, a typed call, and
rejection of invalid arguments against local fixtures. Document one run command.

## 8. Add a CrewAI tool-call example

Add `examples/crewai/read-tool/` with pinned Python dependencies. Wrap one mounted
read tool in a CrewAI tool and preserve the returned input schema and mount.
Done when a deterministic task with a fake model reaches the loopback upstream
once, returns its result, and reports an upstream failure. Document the client
adapter and required per-request MCP metadata. A hosted model run stays optional.

## 9. Add a Vercel AI SDK server example

Add `examples/vercel-ai-sdk/read-tool/` with a pinned TypeScript manifest and
lockfile. Discover one mounted read tool in server code and validate its arguments
before forwarding the call. Use a local provider stub in the test.
Done when the test verifies the result and invalid-input failure through the
gateway. Keep gateway credentials in server code and document MCP compatibility.

## 10. Add LangGraph stream cleanup to the first example

After task 7, add `examples/langgraph/subscription/` using a bounded local SSE
fixture. Reuse the existing client adapter and the
[streaming contract](STREAMING.md). Do not change gateway streaming behavior.
Done when a deterministic test observes a typed event, cancels the graph task,
and proves the upstream connection closes. Test the deadline error separately.

## 11. Add a CrewAI workflow example

After task 8, add `examples/crewai/workflow/` around the committed
[find-and-save recipe](examples/workflows/find-and-save.json).
Reuse the client adapter and [workflow contract](WORKFLOWS.md).
Done when fake-model tests verify the final result and partial-progress failure
against a local fixture, including that a failed write is never retried.
Explain possible side effects and keep live writes optional.

## 12. Add Vercel AI SDK tenant-isolation tests

After task 9, add `examples/vercel-ai-sdk/tenants/` with two independently
configured scoped bearer identities against one local gateway. Follow the
[tenant setup](TENANCY.md), keep credentials on the server, and use test tokens.
Done when a deterministic test rejects a swapped mount token and proves each
identity receives only its own fixture data. Include a missing-bearer failure
and document cleanup. Do not add a new authentication mechanism.
