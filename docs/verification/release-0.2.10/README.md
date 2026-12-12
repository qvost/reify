# Reify 0.2.10 release verification

The release combines fixes for selected npm metadata and native MCP client
bootstrap, a Chromium verification runner correction, and synchronized CLI and
binding versions. It also records the remaining Algolia discovery limitation.
The five investigations started from
`8bc85b74eccbf3bf0fdca2f2f88ddc45e2816a42` in isolated worktrees. Their changes
were reviewed and integrated as separate commits through `a5a6632a`.

## Changes and focused evidence

| Area | Result | Report |
| --- | --- | --- |
| npm | Explicit metadata selections use real distribution tags and their pinned latest manifest. Both frozen npm tasks pass on the candidate. | [npm](npm.md) |
| Installed clients | Claude Code, OpenCode native tools and manually configured Codex execute bootstrap, a useful call and a controlled error. Bootstrap now mirrors its structured object in text. | [Clients](clients.md) |
| Chromium | Nine exact correctness scenarios and five separate hydration, credential and policy selections pass with corrected temporary paths. | [Browser](browser.md) |
| Packaging | Cargo, Node and Python versions agree at 0.2.10. Release quality requests browser checks, and Intel macOS bindings use an Intel runner. | [Packaging](packaging.md) |
| Algolia | The frozen fresh-discovery task remains a failure. The observed cross-origin POST falls outside its allowed host and expected GET contract. | [Algolia](algolia.md) |

The individual reports identify their baseline or candidate binaries. They
preserve failed attempts and state which checks ran. Their results are distinct
from the integrated verification below.

## Integrated verification

The combined 0.2.10 source passed `cargo test --locked --offline --workspace`
with 1,331 passed, zero failed and 35 ignored tests. All-target Clippy with
warnings denied, formatting, production panic guards, 29 distribution tests,
26 evaluator tests and 29 client-verifier tests passed. Source fingerprints
remained unchanged during each gate.

The integrated Chromium lane passed all nine selected tests. Five separate
hydration, credential and tenant selections passed. Browser, source and
executable hashes matched, and owned temporary roots were removed. The
integrated binary reports `reify 0.2.10`; Claude Code, OpenCode native tools and
Codex each completed bootstrap, useful dispatch and a controlled error in four
local model requests. Gateway and fixture workers exited and disposable
configuration was removed. Both frozen npm tasks and the loopback CLI release
smoke also passed on this binary.

The optimized signed-profile sequence passed all 32 focused Rust tests,
independent OpenSSL signature verification, real CLI pull, idempotence, tamper
refusal and offline loading. The optimized CLI release smoke also passed.
All three client scenarios also passed on the optimized binary. Native binding
verification passed 29 Rust tests, 16 Python tests against the installed wheel,
the same 16 against a wheel rebuilt from its source distribution, and 15 tests
against the installed Node package. Generated declarations and TypeScript usage
checks passed.

The [machine-readable receipt](verification.json) records all 14 integrated
checks, binary identity, client versions and historical evidence verification.
[VALIDATION.md](../../../VALIDATION.md) retains the dated workspace history.
Hosted CI supplies the native archive, container and platform import checks.
The [release workflow](https://github.com/qvost/reify/actions/workflows/release.yml)
requires quality checks before assembling and publishing the 23-file bundle.
Published files and their checksums are available from
[Reify 0.2.10](https://github.com/qvost/reify/releases/tag/v0.2.10).

Local receipts, exact commands, source hashes and logs are retained under
`target/reify-evidence/release-0.2.10/`. Each expensive local phase uses two
Cargo jobs, the release target directory and the shared resource lock.

The [first hosted CI run](https://github.com/qvost/reify/actions/runs/48918292353)
passed the Linux and macOS workspace jobs. Windows exhausted 64 attempts to
reserve a shared TCP/UDP fixture port in three HTTP/3 tests. The fixture now
selects TCP first and retains rejected listeners until pair allocation finishes,
so retries cannot select the same rejected port. Protocol assertions are
unchanged. All 117 transport tests, focused Clippy and formatting passed locally
after the correction. The receipt records these checks separately from the
original 14 integrated gates.

## Support limits

The historical public-site result remains 19 of 21. The two selected npm tasks
were rerun separately; this release does not claim a complete new public-site
score. The frozen Algolia failure remains documented.

The bounded npm path requires explicit selection of `name`, `description`,
`dist-tags` or an individual tag. Description comes from the manifest referenced
by `latest`. Full documents and selections containing version history keep the
existing 4 MiB response cap. Each bounded upstream response and the combined
canonical JSON have separate 4 MiB limits, which do not establish a 4 MiB peak
memory limit.

OpenCode was verified with `codemode: false`; default Code Mode remains
unverified. Codex uses manual HTTP MCP configuration. Cursor, Windsurf and
Claude Desktop runtimes were unavailable. The client fixtures use deterministic
local providers and establish integration behavior rather than model quality.

HTTP/3 duplex upload support remains a documented follow-up. These release
checks do not expand that transport contract or establish production performance.
The earlier [runtime measurements](../../performance/measured-runtime-2026-12-11.md)
and their evidence retain their original revisions and counts.
