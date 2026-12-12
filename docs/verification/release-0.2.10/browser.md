# Browser correctness for v0.2.10

Executed on 2026-12-12 against baseline
`8bc85b74eccbf3bf0fdca2f2f88ddc45e2816a42` with the browser runner correction.
No Rust sources, ignored attributes or acceptance assertions changed. This
worktree still uses the baseline package version, 0.2.9. The coordinator must
rerun the lane after integrating the release changes.

The final lane selected exactly nine tests. All nine passed, with zero failed
and zero ignored. Each exact selection in [browser-contracts.md](../browser-contracts.md)
ran once. Nested configuration fixtures count as their selected parent test.
Five separate policy, hydration and credential selections also passed.

## Environment and invocation

Linux x86_64, non-root user, Rust 1.99.1 and the existing Google Chrome for Testing
156.0.8078.4 executable were used. Startup succeeded with Chromium's native
sandbox requested. The existing CLI fixture also exercises an explicit disabled
policy. These checks do not attest every operating-system protection.

Verified input SHA-256 values:

| Input | SHA-256 |
| --- | --- |
| Chromium executable | `377a9fc07b495c3b8d0ab8ec1fdfd153641759f9756fea34d8dfce4de82f5025` |
| Corrected runner | `9e4154de4c99b5129edb294d3e8cc73cb9aff7ca1af1e8ba9975a922cc262ffb` |

Every Cargo and Chromium phase held `/tmp/reify-release-20261212.lock` and used
at most two Cargo jobs. Builds used `--offline --locked`, disabled debug info and
incremental compilation, and a browser-specific Cargo target directory. No
browser was installed. No timing benchmarks or public sites were selected.

The final invocation deliberately inherited the same long `TMPDIR` that broke
the original run. The corrected runner supplied safe temporary locations:

```sh
flock -w 55 /tmp/reify-release-20261212.lock \
  env CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0 \
  CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  CARGO_TARGET_DIR="$PWD/target/reify-browser-cargo" \
  TMPDIR="$PWD/target/reify-evidence/release-0.2.10/browser/baseline-tmp" \
  REIFY_CHROMIUM_PATH=/absolute/path/to/chrome \
  bash scripts/verify-browser-contracts.sh \
  target/reify-evidence/release-0.2.10/browser/final-9
```

Release quality must call the reusable CI workflow with `browser_contracts: true`.
Its Linux step runs `bash scripts/verify-browser-contracts.sh
"$RUNNER_TEMP/reify-browser-contracts"` and retains evidence on failure.

## Reproduction and correction

| Attempt | Selected | Passed | Failed | Ignored | Exit |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original runner with deeply nested temporary root | 9 | 0 | 9 | 0 | 1 |
| Shallow private root for every case | 9 | 7 | 2 | 0 | 1 |
| Configuration parents with `/tmp` as their base | 2 | 2 | 0 | 0 | 0 |
| Final corrected nine-case lane | 9 | 9 | 0 | 0 | 0 |
| Separate scoped selections | 5 | 5 | 0 | 0 | 0 |

A direct comparison used the same browser and native sandbox flags. A
112-character `TMPDIR` produced Chromium's `Socket path too long` fatal error
before DevTools startup. A 17-character `/tmp/rbc.*` root produced a DevTools
endpoint. This established the temporary-path cause of the original failures.

The runner now owns a shallow private temporary root. The builder and CLI
configuration parents instead receive `/tmp` as their base because they create
their own private directories. Their resulting Chromium socket paths are already
103 and 107 bytes long. Both parents failed under the extra nesting and passed
with this base. Their environment isolation and sandbox precedence checks remain
intact.

Final source, browser and executable hash checks now run from the exit handler,
together with temporary-root cleanup. The retained seven-pass, two-failure run
exercised this handler on scenario failure. Its 273 source/input hash checks and
executable checks passed, and its temporary root was removed. The final run and
the checks after the supplemental cases also passed all 273 source/input checks.

## Separate selections

Each row selected one test, passed once, failed zero tests and ignored zero tests.
The two ignored cases were explicitly selected. The tenant bridge child ran
through its normal parent, with its existing isolated companion environment.

| Target | Exact selection |
| --- | --- |
| `reify-server --test discovery_controls` | `render_search_builder_policy_enables_real_hydration` |
| same | `mounted_api_tools_execute_without_page_credentials` |
| same | `render_search_is_disabled_by_default_and_rejects_unsafe_inputs` |
| same | `mounts_preserve_and_partition_api_host_policy` |
| `reify-server --test resource_tenant_bridge` | `resource_first_invocation_keeps_the_named_tenant_companion_identity` |

## Cleanup and retained evidence

The renderer lifecycle case asserted that all managed Chromium owners were
reaped and profiles removed. The configuration parents passed their existing
profile-removal and fixture-shutdown assertions. The runner found no live browser
process referencing its private root and removed six residual profile directories
after the final lane. The supplemental hydration case left one profile directory,
which was removed separately after a process check. These directory removals do
not establish that those individual fixtures completed their own profile cleanup.

The failed original startup run has unverified fixture cleanup. Its seven
residual profiles were removed separately after confirming no browser process
referenced the task's temporary root. Original failure logs and counts remain.
No unrelated browser process was killed.

Local evidence is under `target/reify-evidence/release-0.2.10/browser/`:

- `baseline-9/` retains the unchanged runner's failed attempt and input hashes.
- `startup-comparison.json` and `startup-{long,short}.stderr.txt` retain the path comparison.
- `runner-shallow-9/` retains the scenario-failure finalization check.
- `configuration-shallow-parents/` retains the two isolated parent comparisons.
- `final-9/` retains exact counts, commands, build messages, test logs, hashes and `cleanup.json`.
- `supplemental/` retains the five scoped selections, executable receipts and cleanup check.
- `baseline-manual-cleanup.json` and `final-summary.json` record cleanup and final outcomes.

Raw evidence stays outside the committed report. This is local correctness
evidence for the named baseline and runner patch. Integrated release CI and final
publication checks belong to the coordinator.
