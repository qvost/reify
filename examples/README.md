# Reify examples

Start with the [contributor guide](../CONTRIBUTING.md) to add an example.
The committed [find-and-save workflow](workflows/find-and-save.json) composes
typed search, detail, and save operations. Follow the
[workflow guide](../WORKFLOWS.md#compile-and-invoke) for its request format.
Run `scripts/verify-workflows.sh` from the repository root to exercise that JSON
against the compiler, gateway, and loopback upstream fixture.

Run [`community-profiles`](community-profiles/README.md) for a local signed
profile publisher, loopback registry, and CLI pull. The script uses temporary
keys and local state only.

## Add an example directory

Use these paths for new contributions. The framework and profile directories
below are contribution targets, not completed integrations:

- `profiles/<service>/` for unsigned profile source, a generator when needed,
	redacted fixtures, and local verification instructions.
- `langgraph/<task>/` for a Python graph that uses a Reify tool.
- `crewai/<task>/` for a Python crew that uses a Reify tool.
- `vercel-ai-sdk/<task>/` for a server-side TypeScript task that uses a Reify tool.

Each directory needs a README with prerequisites, exact install/run/test commands,
expected output, environment variable names, and cleanup steps. Commit dependency
manifests and lockfiles for executable framework examples. Explain how to build
the [native packages](../bindings/README.md) locally if the example uses them.

Include a deterministic test with loopback fixtures and a fake model when the
framework requires one. Keep hosted model runs optional. Test a successful typed
call and a failure without live credentials. Do not commit secrets, signing seeds,
browser captures with private data, generated native binaries, or dependencies.

Gateway examples must implement the
[current MCP headers and metadata](../crates/reify-server/README.md#stateless-routing)
and preserve the bootstrap mount on every scoped request. Verify compatibility
with the pinned client SDK. Native examples must respect the documented request
deadlines and client lifecycle. Close clients and stop subprocesses on exit.

Add a link and verification command here when your example works locally.
The [12 starter issues](../GOOD_FIRST_ISSUES.md) include the initial framework
adapters and follow-up examples for streaming, workflows, and tenant isolation.
