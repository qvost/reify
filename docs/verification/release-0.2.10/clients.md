# Client verification for v0.2.10

Claude Code 2.1.319, OpenCode 2.2.7 and Codex CLI 0.172.0 executed useful
Reify calls and a controlled error on Linux x86-64 on December 12, 2026.
The clients used deterministic local provider fixtures. No paid cloud model
calls or provider credentials were needed. These checks establish the listed
client integration paths, not model quality or compatibility with every version.

## Tested matrix

| Client | Configuration and provider | Useful call | Controlled error | Result |
| --- | --- | --- | --- | --- |
| Claude Code 2.1.319 | Installer-generated unmounted `.mcp.json`, local Anthropic fixture | Returned token/schema, then `reify_call` | Missing mounted operation | Pass |
| OpenCode 2.2.7 | Installer-generated unmounted `opencode.json`, `codemode: false`, local Chat Completions fixture | Returned token/schema through text content, then `reify_call` | Missing mounted operation | Pass for native tools |
| Codex CLI 0.172.0 | Manual HTTP MCP configuration, local Responses fixture | Returned token/schema through namespaced tools, then `reify_call` | Missing mounted operation | Pass for manual configuration |
| Cursor | Runtime unavailable | Unverified | Unverified | Unverified |
| Windsurf | Runtime unavailable | Unverified | Unverified | Unverified |
| Claude Desktop | Runtime unavailable | Unverified | Unverified | Unverified |

Each passing client starts without a mount header, calls `reify` for the local
document, reads its actual `primaryToolName` and `inputSchema`, and dispatches
that operation with the returned token. The result must contain
`The client verification sample contains 27 observations.` The fixture then
requests `client_verification_missing_operation` and requires the client's
correlated rejection, `Tool is not in this mount`. The raw MCP error is
`-32602`; clients format it differently.

Each client completes in four tool-driving model requests. OpenCode also makes
one separate local title request. The fixture permits at most four tool-driving
requests and one title request. Tool execution never reads an answer directly
from the HTTP fixture in place of a client result.

OpenCode's default Code Mode is not verified. The verifier explicitly selects
native tools with `mcp.servers.reify.codemode = false`. Its separate historical
mounted configuration check loads the configuration, but `opencode mcp list
--standalone` reports `No MCP servers configured`. That output is retained and
does not count as a connection pass. The real native-tool run independently
discovers and executes both Reify tools. Codex has no `reify install` target;
the verified manual configuration uses a read-only sandbox and approvals scoped
to the two loopback Reify tools. No approval or sandbox bypass flag is used.

## Demonstrated defect and correction

On the baseline binary, OpenCode completes the bootstrap call but forwards only
its text content to the provider. Reify previously returned instructions in
`content` and the token/schema only in `structuredContent`. OpenCode therefore
could not construct its next call. The current verifier still reproduces that
failure against the preserved baseline binary.

`crates/reify-server/src/wire.rs` now adds one text block containing the exact
serialized mount/schema object already returned as `structuredContent`. The
structured object, instructions, routing, tenant boundaries and schema validation
stay intact. Focused assertions compare the JSON text with the full structured
object, including the mount token, escaped names and nested input schema, and compare the
whole JSON envelope with its single-event SSE encoding. Raw checks also compare
bootstrap content under JSON and SSE Accept preferences. Bootstrap currently
returns JSON for both preferences; no new bootstrap streaming behavior is claimed.

## Source and binary identity

The isolated build starts at
`8bc85b74eccbf3bf0fdca2f2f88ddc45e2816a42`. Both executables report `reify 0.2.9`
because this thread does not own the integrated release version bump.

| Executable | SHA-256 | Source |
| --- | --- | --- |
| Preserved baseline | `f108e9ba333fbbbbe12b390839591fcfee0dbf642ae31725baaf1831cc60b6b7` | Unchanged baseline Rust/Cargo sources |
| Client correction | `b5d36b7800c3ce5215a3cad87140f88fc4e6bd34e311521e766c154edd36af57` | Baseline plus `wire.rs` correction and assertions |

Build receipts record Git head, individual source SHA-256 values, binary
SHA-256, version, commands and source stability. The corrected `wire.rs` SHA-256
is `cb6114f5ea59f31c6e47574a827e7dfb8846d028cd391b8dced8179b0a55db20`.
Builds and Cargo tests used the exclusive `/tmp/reify-release-20261212.lock`,
`CARGO_BUILD_JOBS=2` and `target/reify-clients-build`. The lock was released after
each Cargo phase. The coordinator must repeat the client matrix on integrated
v0.2.10 before claiming release-wide validation.

## Verification and evidence

Generated evidence stays outside Git under
`target/reify-evidence/release-0.2.10/clients/` in the client worktree.

| Artifact | Result |
| --- | --- |
| `build-identity.json`, `build.log`, `baseline-reify` | Baseline source identity and preserved executable |
| `baseline-opencode-failure.json` | Expected pre-fix real-runtime failure, two tool-driving requests and one title request |
| `correction-build-identity.json`, `build-correction.log` | Correction build passes, source hashes unchanged |
| `wire-tests.log` | 4 passed, 0 failed, 0 ignored |
| `dispatch-tests.log` | 14 dispatch and 2 protocol tests passed, 0 failed, 0 ignored |
| `python-tests-final-02.log` | 29 passed, including process ownership, bounds, envelopes, correlation and isolation |
| `installed-clients-final-audit.json` | All three client scenarios pass, 12 tool-driving requests and 1 title request total |

The audited matrix reaped all 13 directly owned process leaders. A final Linux
process-group scan found zero live members and zero zombies in those groups.
The gateway exited, fixture workers joined, and disposable configuration was
removed. Escaped process groups and Windows descendant cleanup remain outside
this verifier's established boundary. An earlier Python run hit a `/proc` exit
race in its test helper; `python-tests-proc-race.log` retains that failure, and a
focused assertion now covers the process disappearing during the read.

Each run uses a disposable home plus XDG, Claude and Codex directories, an
allowlisted environment and a temporary working directory. Existing user
configuration is not loaded or edited. Mount capabilities are redacted before
evidence is retained. Chromium is disabled for this document-only fixture.
Client-reported token prices are estimates from synthetic usage and do not
represent a cloud charge.

Run from the repository root after building the source being evaluated:

```sh
python3 -m unittest discover -s scripts -p test_verify_clients.py -v
python3 scripts/verify_clients.py --binary ./target/debug/reify --installed-clients \
  --output target/reify-evidence/release-0.2.10/clients/installed-clients.json
```

`--client claude`, `--client opencode` and `--client codex` select individual
runtimes. Exit 1 records a failed scenario. Exit 2 records an unavailable or
unverified requested client. A configuration file or successful process exit
alone cannot satisfy the useful-call assertions.

## Documentation changes for coordinator integration

- Link this matrix from the root README, CLI guide and documentation index.
- Update the CLI verifier description to include Codex and the controlled error.
- Describe OpenCode native tools as verified with `codemode: false`; keep default
  Code Mode unverified and preserve the mounted-listing limitation.
- Keep Cursor, Windsurf and Claude Desktop runtime compatibility unverified.
- Record final integrated v0.2.10 source/binary identity and client results in
  `VALIDATION.md`, separately from this isolated baseline/correction evidence.
