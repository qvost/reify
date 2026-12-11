# Performance evidence archive

This folder contains the compact evidence published with the December 2026
continuation. The [manifest](manifest.json) records SHA-256 hashes for both the
original receipts and the published views. Local workspace and home paths use
`$WORKSPACE` and `$HOME` placeholders. Original local evidence remains unchanged.

| Folder | Contents |
| --- | --- |
| [Continuation](continuation-2026-12-11/) | Source fingerprints, focused integration receipts, workspace checks and independent reviews for streaming and admission telemetry |
| [Measured runtime](measured-runtime-2026-12-11/) | Frozen build identities, diagnosis, all paired results, guard investigation, verification and cleanup |
| [Prior matrix](prior-matrix-2026-12-10/) | Saved-data audit and audit script for the historical release comparisons |

The [latency CSV](measured-runtime-2026-12-11/latency-samples.csv) retains every
scored or paced latency observation. It contains 12,000 mixed calls, 20,000 cached
document calls and 2,000 paced control calls. Each row identifies its scenario,
pair, arm, stratum and transport. The [paired analysis](measured-runtime-2026-12-11/result-analysis.json)
and [original aggregate](measured-runtime-2026-12-11/measure-pairs-01/aggregate.json)
retain the original decision and guard signals.

Published summaries omit per-process host censuses and repeated resource sample
streams. Complete reply bodies, origin ledgers, source snapshots, build logs and
executables remain in the local evidence directories named in the receipts. The
CSV preserves latency observations, not an independently replayable content oracle.
Receipts describe the checks performed at measurement time. They do not establish
production performance or verification on another operating system.

The retained build and analysis scripts describe the original local campaign.
They require its source snapshots and raw files. The normalized paths in these
archive copies are placeholders, so the archive is not a standalone benchmark
bundle. Use the maintained runners in [`scripts/`](../../../scripts/) and the
[measurement report](../measured-runtime-2026-12-11.md) for the workload contract.

Historical reports retain their original local evidence locations and failure
records. Publishing compact evidence does not rescore an earlier experiment.
