# Remote CLI startup experiment, 7 December 2026

Remote `reify call --gateway` now dispatches before constructing the unused local probe, warming embedded profiles and creating a local compiler and server. It still uses `gateway::invoke`. The shutdown watcher, gateway options, token forwarding, projection, bounded decoder, JSON output and failure exits follow the existing remote path.

The candidate completed a useful call through the real mounted loopback gateway sooner in all five alternating pairs. Baseline observations ranged from 4.616 to 6.349 ms, with median 4.935 ms. Candidate observations ranged from 3.013 to 3.149 ms, with median 3.030 ms. The median paired difference was 1.816 ms lower. These are descriptive results for this fixture. No runtime profile established the resource limiter or a general production speedup.

| Workflow | Baseline median, ms | Candidate median, ms | Paired candidate minus baseline, ms |
| --- | ---: | ---: | ---: |
| Local complete call | 7.402 | 7.878 | -1.107 to +0.789 |
| Real mounted remote call | 4.935 | 3.030 | -3.335 to -1.588 |
| Synthetic remote startup control | 4.663 | 2.101 | -2.824 to -1.542 |

The local control varied in both directions and establishes no improvement. The synthetic control uses a minimal MCP responder and must remain separate from useful execution through the real gateway.

## Method and acceptance

Both release binaries started at `d6c55348641e255bdef24ebec7833fc0539c9e2b`. Their only source difference was the early remote branch in `crates/reify-cli/src/commands/mod.rs`. Both builds used the same staging path, Rust and Cargo 1.99.1, locked offline dependencies, two build jobs and identical flags. The final executable profile used optimization level 3, fat LTO, one codegen unit, panic abort and stripped symbols. Each selected Cargo artifact was copied immediately into an immutable snapshot.

Fresh validation accepted both arms before timing. Five blocks used AB, BA, AB, BA, AB order under one full campaign lock. Each block ran one complete CLI observation per workflow and arm. The measured interval starts before process spawn and ends at observed exit, including useful work and stdout draining. Gateway service startup and mount preparation are outside the remote interval. The fixture uses loopback HTTP, no browser, an empty HOME/XDG and two Tokio workers.

All ten timing receipts passed exact public schema, result content, stdout bytes and newline, status and exit checks. Local calls made exactly two upstream requests and two live bridge lookups. Mounted remote calls made one of each. The synthetic control made one stub call and no upstream or lookup request. Every invocation also checked eight complete bridge calls, fresh credential lookup on cache hits, credential rotation and revocation, and tenant denials before upstream work. No pair failed or was excluded.

All 50 child processes exited successfully, reached stdout/stderr EOF and left empty process groups. All ten fixture listeners closed, threads joined and private directories were removed. Input and binary hashes matched before and after timing. Unrelated host activity was not excluded, and CPU residency was not recorded.

Focused source-bound integration checks passed five new remote process tests and four existing local call tests, with one existing test ignored. They cover exact options and output, environment gateway selection, mount/list reuse, tool versus RPC failures, response-body timeout and Unix SIGTERM. The accepted check rebuilt the exact probe, server and CLI packages after discovering stale shared-target artifacts in an earlier attempt. A separate earlier fixture cleanup race was corrected with graceful shutdown. Those failed or ambiguous receipts remain preserved.

## Evidence

[The machine-readable results](cli-remote-2026-12-07.json) retain every paired observation, input identity, raw receipt hash and limitation. Full local build archives, validation, timing and cleanup receipts are under `target/reify-evidence/performance-campaign/cli-remote-ab-001`. Source-bound process checks are under `target/reify-evidence/performance-campaign/cli-remote-functional-003`.

This experiment does not cover WAN latency, TLS, browser discovery, concurrent users or cold gateway startup. It does not measure internal setup phases separately. The change removes source-proven unused local initialization; the timing result applies to the complete remote fixture described here.
