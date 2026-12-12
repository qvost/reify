# Algolia fresh discovery

The frozen `algolia-search` task remains **FAIL** on December 12, 2026. The source-identified CLI returned `expected_tool_missing_or_ambiguous`. Its separate unscored probe captured zero API frames and synthesized `read_document`, `list_links`, `get_contact_points` and `inspect_page`, each without endpoint provenance.

The live landing page uses `POST https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query`. Running the repository's exact discovery action produced that POST too. The bounded browser observation saw no `GET https://hn.algolia.com/api/v1/search` request. The frozen task allows only `hn.algolia.com` and requires that GET endpoint. Its failure is a current fresh-discovery support limit.

No production defect or useful missing test was demonstrated. The manifest, evaluator, host policy, mutation checks, credential isolation and `--fresh` behavior remain unchanged. This observation does not establish historical causality or show that the GET endpoint itself is unavailable.

## Acquisition path

```mermaid
flowchart LR
    CLI[Fresh CLI compilation] --> Probe[Isolated browser probe]
    Probe --> Page[Landing page and bounded search action]
    Page --> POST[Cross-origin Algolia POST]
    POST --> Policy[Explicit host and read-only policy]
    Policy --> Fallback[No eligible frames, document tools]
```

[CLI compilation](../../../crates/reify-cli/src/commands/mod.rs) passes [probe](../../../crates/reify-probe/src/engine.rs) captures to synthesis. The [discovery policy](../../../crates/reify-probe/src/discovery.rs) admits Algolia search POSTs only for an explicitly allowed API origin and a validated public search body. The frozen same-host rule does not authorize `*.algolia.net`. [Synthesis](../../../crates/reify-synth/src/engine.rs) falls back to document tools without eligible captures.

The visible `API Documentation` link points to `/api`. That link supplies neither an observed GET exchange nor a supported operation schema.

## Identity and reproduction

The baseline is `8bc85b74eccbf3bf0fdca2f2f88ddc45e2816a42`. The reused executable reports `reify 0.2.9` with SHA-256 `f108e9ba333fbbbbe12b390839591fcfee0dbf642ae31725baaf1831cc60b6b7`. This thread independently matched all 306 build-receipt source files, including embedded JavaScript, against this worktree. Binary hashes matched before and after execution. The queued worktree build was canceled before Cargo started.

The source-identified frozen evaluation used this command under `/tmp/reify-release-20261212.lock`:

```sh
python3 scripts/eval_sites.py \
  --binary /home/qvost/Projects/reify/target/reify-evidence/release-0.2.10/baseline/reify \
  --task algolia-search --allow-network --timeout 45 \
  --chromium /home/qvost/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome \
  --output-dir target/reify-evidence/release-0.2.10/algolia/baseline-verified-cli
```

The evaluator selected one task and recorded one failure, omitting the other 20 tasks. Listing exited 0; execution did not run because the required endpoint was absent. A separate `--fresh --allow-api-host hn.algolia.com probe https://hn.algolia.com/ 'search stories'` diagnostic exited 0 with zero frames.

Both processes used a 40-second CLI timeout, a 45-second external deadline, a 2 MiB output cap, enabled sandbox defaults and private HOME/XDG/profile roots. The parent supplied an explicit environment allowlist without proxy or authentication state. Only projected results and output digests were retained. Browser evidence excludes query values, bodies, headers and credentials.

Manifest SHA-256 remains `d9899b67a7771dbf772f702e464425f8018ff5345c3dafb01edb7dbfda41cd68`. Evaluator SHA-256 remains `4256a6fc6e2d0712fa16a60c9ec470ef51e6130c52283ee1b50028ecf4a91e4a`. An earlier diagnostic with an unverified older binary also failed and supplies no source-specific conclusion.

## Focused verification

| Existing check group | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| `reify-probe --lib discovery::tests::` | 13 | 0 | 0 |
| `reify-probe --lib engine::discovery_controls_tests::` | 3 | 0 | 0 |
| `reify-synth --test discovery_controls` | 4 | 0 | 0 |

Existing [discovery](../../../crates/reify-probe/src/discovery.rs), [capture](../../../crates/reify-probe/src/engine/discovery_controls_tests.rs) and [synthesis](../../../crates/reify-synth/tests/discovery_controls.rs) tests cover Algolia allowlisting, public search bodies, credential stripping, mutation blocking and redirects. All 20 passed with two Cargo jobs, a task-specific target directory and the shared lock. No duplicate coverage was added.

## Evidence and limits

Sanitized evidence is under `target/reify-evidence/release-0.2.10/algolia/` in this worktree. [The index](../../../target/reify-evidence/release-0.2.10/algolia/evidence-index.json) records hashes for the [CLI report](../../../target/reify-evidence/release-0.2.10/algolia/baseline-verified-cli/report.json), [probe projection](../../../target/reify-evidence/release-0.2.10/algolia/baseline-verified-probe.json), [browser observation](../../../target/reify-evidence/release-0.2.10/algolia/browser-sanitized.json), source identity and focused check results.

The decisive browser observation used an incognito tab at 1280 by 800 under the shared lock. One accessibility snapshot timed out; DOM and network metadata evaluation succeeded. Opened tabs were closed and private CLI roots removed. Browser evidence is separate from filtered CLI output. Integrated release verification remains with the coordinator.
