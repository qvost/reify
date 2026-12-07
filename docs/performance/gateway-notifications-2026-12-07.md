# Gateway notification experiment

Do not integrate lazy notification construction in this campaign. The candidate avoids constructing suppressed notification JSON, but complete-body timings do not show a consistent gain. The enabled 1 KiB control was slower in all five pairs.

Matched release examples differed only in the handler notification hunk. Both arms passed 12 combined socket checks across enabled and suppressed notifications at three chunk sizes. A separate diagnostic passed all 12 mechanism cases. The clean timing phase completed 60 processes and 1,200 calls, with exact outputs, upstream counts, terminal events, complete bodies and joined cleanup. All slots passed. No failed or excluded sample was replaced.

Each process warmed one call, then measured 20 calls. Five pairs alternated AB and BA. The table shows the median and range of five paired candidate-minus-baseline differences. Negative values mean a faster candidate.

| Case | Fixture chunk | Median difference, milliseconds | Pair range, milliseconds |
| --- | ---: | ---: | ---: |
| Suppressed | 1 KiB | -0.124 | -0.856 to +0.149 |
| Suppressed | 16 KiB | -0.162 | -0.332 to +0.127 |
| Suppressed | 64 KiB | +0.071 | -3.716 to +0.465 |
| Enabled | 1 KiB | +0.260 | +0.033 to +0.535 |
| Enabled | 16 KiB | +0.130 | -0.117 to +0.407 |
| Enabled | 64 KiB | +0.649 | -0.236 to +3.057 |

The enabled 1 KiB median paired increase was about 0.55 percent. Its cause is unknown. A single large suppressed 64 KiB difference does not establish a general improvement.

The separate mechanism mirror removed 1,024, 64 or 16 suppressed JSON constructions per 1 MiB body. Allocation requests fell from 4,107/263/69 to 11/7/5. Enabled controls matched. This diagnostic mirrors the handler expressions in one executable. It does not instrument production allocations or measure live memory, RSS or whole-call allocation savings.

The fixture, server and client share a current-thread executor. Each producer chunk explicitly yields. Socket coalescing changes the number of handler-visible chunks. No profile or socket-state trace attributes the observed delays. Timing starts after request JSON serialization and includes request construction, send, headers and header checks through complete response-body consumption. Parsing and output checks run afterward.

[All paired values, binary identities and evidence hashes](gateway-notifications-2026-12-07.json) preserve the decision. Root verified all 207 timing evidence files. This sequential synthetic loopback HTTP/1 workload does not measure WAN, TLS, tenant contention, subscriptions or cold startup.
