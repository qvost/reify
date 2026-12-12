# v0.2.10 packaging verification

Checked 2026-12-12 from baseline
`8bc85b74eccbf3bf0fdca2f2f88ddc45e2816a42` in the packaging worktree.
These checks cover release metadata, workflow configuration and distribution
contracts. Final integrated binaries, native imports and published assets need
their own evidence.

## Changes

| File | Change |
| --- | --- |
| `Cargo.toml` | Workspace version 0.2.9 to 0.2.10 |
| `Cargo.lock` | The same version change for all 11 local Reify packages, with dependency records unchanged |
| `bindings/node/package.json` | Node package version 0.2.10 |
| `bindings/node/package-lock.json` | Root and root-package versions 0.2.10, with dependencies and integrity records unchanged |
| `bindings/python/pyproject.toml` | Python project version 0.2.10 |
| `.github/workflows/release.yml` | Pass `browser_contracts: true` to reusable CI and select `macos-15-intel` for Intel binding imports |
| `DISTRIBUTION.md` | Current archive examples, 40-tool smoke inventory, browser lane, native binding runners and separate local checks |
| `ROADMAP_PROGRESS.md` | Current release preparation status and an explicit boundary around historical counts and push status |

Every crate manifest inherits the workspace version, including both native
bindings. The CLI, MCP server identity, user agents, telemetry service version
and Python `__version__` consume Cargo's package version. Distribution tooling
reads `workspace.package.version` for tags, filenames and provenance. Node and
Python package manifests must agree with it before their artifact identity checks
can pass.

The independently versioned session-bridge extension stays at 0.1.0. Frozen
0.2.8/0.2.9 benchmark inputs and historical reports/checksums remain unchanged.

## Focused checks

Evidence is local under
`target/reify-evidence/release-0.2.10/packaging/`.

| Check | Result | Evidence |
| --- | --- | --- |
| `python3 scripts/test_dist.py` before changes | 29 passed | `dist-tests-before.txt` |
| Same suite with 0.2.10 metadata | 29 passed | `dist-tests.txt` |
| `RELEASE_TAG=v0.2.10 python3 scripts/dist.py plan` | 0.2.10 and five native CLI targets | `plan.txt` |
| Same plan with stale `v0.2.9` tag | Rejected with exit 1 and required-tag error | `stale-tag-rejected.txt` |
| Manifest and lock inventory assertions | 11 Cargo members and all Node/Python version fields agree; dependency records unchanged | `version-checks.json` |
| `cargo metadata --locked --offline --no-deps --format-version 1` | 11 workspace packages at 0.2.10, with the packaging target directory | `cargo-metadata.json` |
| Parsed release and reusable CI YAML | 13 assertions passed, including browser input, native macOS runners, quality dependencies and publication order | `workflow-checks.json` |
| Node metadata and declared package file inventory | Version, private-package flag and loader/declaration/addon file list preserved | `node-metadata.json` |
| Synthetic full release assembly | Five CLI targets, five binding targets, 23 files and 22 verified checksum entries | `synthetic-assembly.json` |

The assembly proof uses the existing synthetic executable and binding fixtures.
It verifies formats and gates, and does not execute native binaries. The suite
covers deterministic packaging, architecture/linkage rejection, traversal,
duplicate/link members, decompression limits, provenance mismatch, mixed sources,
dirty checkouts, missing/stale assets, changed binding bytes and checksum coverage.
No distribution or smoke script change was needed.

## Release gates audited

`scripts/dist.py`, `scripts/test_dist.py`, `scripts/smoke_release.py` and both
workflow files were read end to end. Each CLI archive must contain only its
executable, README, both licenses and matching `release.json`. Its external
manifest pins the archive and binary hashes, target, linkage, commit, dirty state,
lockfile and compiler. Each extracted CLI smoke checks its exact version,
25 profiles, 40 tools, installer dry run, real JSON/SSE MCP calls, useful local
HTTP output and shutdown.

The metadata command held `/tmp/reify-release-20261212.lock` with
`CARGO_BUILD_JOBS=2` and task-specific `CARGO_TARGET_DIR=target/reify-packaging`.
The first 45-second lock attempt timed out without running Cargo; the bounded
retry acquired the lock and passed. Attempts are recorded in
`cargo-lock-attempts.json`. No Cargo build, browser or benchmark phase ran here.

Binding assembly requires one Python wheel and one Node tarball per target.
It checks package identity, wheel compatibility tags, macOS compiled-library
architecture, build provenance and artifact hashes. Linux and Windows native
imports are verified by their host jobs rather than a separate binary-header
check in `dist.py`.

Assembly rejects extra files before creating the 23-file bundle. `SHA256SUMS`
covers the other 22 files, including `bindings.json` and `reify.rb`. Publication
checks hashes before creating a draft, uploads all assets, and publishes after
upload success. Existing releases/drafts fail creation. Manual dispatch stores
artifacts and does not publish. Only the publication job has repository write
permission.

The prior release quality call omitted `browser_contracts`, whose reusable
default is false. Releases now request all nine local Chromium correctness
scenarios before packaging. The Intel binding job previously used `macos-15` and
skipped native imports when `TARGET` differed from `HOST_TARGET`. It now uses
`macos-15-intel`, matching the existing CLI matrix. The current GitHub
[standard-runner table](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)
identifies these labels as ARM64 and Intel respectively. This table was retrieved
through Context7. Local source/YAML checks do not establish runner execution.

## Remaining release evidence

The full independent signed-publisher sequence in
`scripts/verify-profiles.sh --release` is absent from the default release
workflow. Its Rust cases run in workspace tests, but OpenSSL signature checking,
real CLI pull, idempotence, tamper refusal and offline catalog checks require the
separate script. The coordinator owns this run and the final installed CLI
refresh. The baseline installed CLI reported `reify 0.2.8`.

Installed MCP client useful calls, public-site attempts and the separate mounted
credential/hydration parent scenarios require their owners' reports. This
packaging check supplies no client compatibility or browser runtime claim.
Native final archives, installed Python/Node imports, container execution,
GitHub-hosted runner results, release publication and downloaded asset hashes
remain outside this worktree's checks. `actionlint` was unavailable; YAML parsing
and the focused workflow assertions passed. No push, tag or publication ran here.
