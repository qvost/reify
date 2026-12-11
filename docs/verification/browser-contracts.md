# Opt-in Chromium correctness checks

Normal workspace tests leave browser-dependent scenarios ignored. Linux CI
already prepares a native Chromium sandbox. Set the `browser_contracts` boolean
when dispatching CI, or pass it to the reusable workflow, to run nine local
correctness scenarios after workspace tests. The default is `false` for existing
callers, pushes and pull requests. Evidence is uploaded even when a scenario fails.

Run the same selection locally with installed Chromium and cached Cargo dependencies:

```sh
REIFY_CHROMIUM_PATH=/absolute/path/to/chrome CARGO_BUILD_JOBS=2 \
  bash scripts/verify-browser-contracts.sh /tmp/reify-browser-contracts-new
```

The output directory must be new. The runner resolves executable symlinks, checks
`--version`, records browser/source/toolchain hashes, and builds with
`--offline --locked`. Set `CARGO_TARGET_DIR` to reuse an existing Cargo target.
Cargo's current artifact messages identify test executables and the CLI binary;
the runner checks their source paths against this checkout and hashes the
executables before use. Final source, browser and executable hashes are checked
again after the scenarios. The runner requests the native sandbox; individual
configuration cases override it to check precedence.

Each scenario runs separately with `--ignored --exact --test-threads=1`, under a
180-second process timeout. A successful Cargo exit with zero selected tests
fails the runner. `results.tsv` records selected, passed, failed and ignored counts,
plus the exit status. Commands, build messages and full test output remain beside
it. All nine scenarios are attempted even after a test failure. Build or prerequisite failures
are failures, not skipped tests.

## Selected scenarios

| Target | Exact test | Checked behavior |
| --- | --- | --- |
| `reify-server --lib` | `server::search_renderer::tests::real_mcp_queries_reuse_process_isolate_storage_and_cancel_retires` | Actual MCP output, fresh storage, process reuse, cancellation retirement, tenant changes and final browser cleanup |
| `reify-server --test document_execution` | `chromium_search_renderer_hydrates_and_blocks_cross_origin_credentials_and_mutations` | Hydration completes without credential leaks, cross-origin requests or mutations |
| same | `chromium_search_renderer_waits_for_delayed_index_and_sphinx_completion` | Delayed index and completion markers precede useful results |
| same | `chromium_search_renderer_accepts_completed_compact_results_and_zero_matches` | Short complete results and zero matches succeed |
| same | `chromium_search_renderer_waits_for_pending_incremental_results_to_finish` | Early partial results cannot pass as complete |
| same | `chromium_search_resource_limit_returns_an_incomplete_tool_error` | Resource limits produce an incomplete tool error |
| same | `renderer_configuration::browser_builder_preserves_explicit_renderer_configuration` | Explicit browser configuration wins, invalid configuration fails, disabled rendering stays disabled |
| `reify-cli --test call` | `search_renderer_configuration::explicit_chromium_completes_search_with_an_isolated_environment` | Real CLI search, browser/sandbox precedence, exact fetches and temporary-profile cleanup |
| `reify-probe --test discovery_controls` | `chromium_api_discovery_handles_preflight_and_keeps_page_credentials_private` | Public API-host discovery permits queries and strips page credentials while blocking mutations |

This lane requires Linux, non-root Chromium sandbox support, loopback sockets,
and `localhost.localdomain` resolving to loopback for the API-host fixture.
It uses local upstream fixtures and does not request public websites. These
tests are correctness checks, not production performance measurements. Native
sandbox startup is exercised, but the lane does not attest every operating-system
protection. The CLI scenario also deliberately checks an explicit disabled policy.

Cleanup evidence comes from existing assertions. The renderer lifecycle test
waits for managed browser reapers; configuration tests inspect temporary profiles
and stop their fixtures. Other cases rely on their existing owner drops. A timed
out or crashed process has unverified cleanup and must not be reported as clean.
The runner retains logs and does not kill unrelated browser processes.

## Other ignored tests

The v0.2.9 release inventory records 34 ignored tests. Twenty are manual timing
benchmarks, nine are the correctness scenarios selected above, two are isolated
child fixtures, one checks builder hydration separately, one checks mounted API
credential isolation with a loopback hostname, and one is a public-network watch
smoke test. The source's ignored attributes remain intact.

The builder configuration parent invokes its child with an isolated environment.
The normal `resource_tenant_bridge` parent similarly invokes `resource_bridge_child`.
Do not execute all ignored tests indiscriminately. Use `scripts/verify-roadmap.sh`
for its separately documented manual timing scope, and explicitly select public
smoke tests only when public-network checks are intended.
