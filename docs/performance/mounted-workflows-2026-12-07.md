# Mounted workflow source comparison, December 7, 2026

Reject the borrowed source-comparison candidate. Complete mounted calls showed no consistent improvement. The non-observed two-step, 256-field case was slower in all five pairs. Keep the candidate isolated.

Both immutable release test binaries passed eight exact functional scenarios and the cross-tenant workflow control. Measurement completed ten processes in AB, BA, AB, BA, AB order. All 800 scored calls passed output, schema, nonce, effect and upstream-count assertions. Every process exited successfully, with no timeout or remaining process group. Root rehashed all 3,567 recorded identity files without a mismatch.

| Steps | Schema fields | Observed control | Five paired candidate minus baseline medians, ms | Median delta, ms |
| --- | --- | --- | --- | --- |
| 2 | 8 | false | -0.087663, -0.188570, +0.330593, +0.122904, +0.139441 | +0.122904 |
| 2 | 8 | true | -0.076371, -0.079980, -0.176706, +0.387608, +0.034138 | -0.076371 |
| 2 | 256 | false | +0.152122, +0.473967, +0.327517, +0.424547, +0.628390 | +0.424547 |
| 2 | 256 | true | +0.748826, +0.173411, -0.013828, -0.031242, -0.097610 | -0.013828 |
| 8 | 8 | false | +0.237760, -0.038179, -0.036319, -0.255502, +0.177724 | -0.036319 |
| 8 | 8 | true | +0.033028, -0.199186, +0.197525, -0.054716, -0.019681 | -0.019681 |
| 8 | 256 | false | -0.216970, +0.121499, +0.029671, +0.425466, +0.144903 | +0.121499 |
| 8 | 256 | true | +0.096448, -0.242445, +0.176964, -0.333690, -0.058820 | -0.058820 |

Negative deltas mean the candidate was faster. No pair was excluded. Full samples, orders, per-process medians and source receipts are in [the raw ledger](mounted-workflows-2026-12-07.json).

The measured boundary covers real loopback HTTP MCP mounted calls through full response decode. Exact output and effect assertions run after the timed call. The fixture uses concurrency one, one warmup and ten samples per scenario. Eight scenarios run in a fixed order within each process. Two-step samples cluster near 200 ms and eight-step samples near 800 ms. No profile establishes the cause or the relative source-comparison cost. These optimized test executables use test instrumentation and panic unwind. They do not establish production CLI, WAN, concurrent-user or subscription performance.

The first measurement runner failed identity preflight with an undefined Python name before any executable started. That attempt remains unchanged. The corrected attempt used the same accepted binaries and fixtures. No production code from this candidate was integrated.
