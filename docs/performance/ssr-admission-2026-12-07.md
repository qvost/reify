# SSR admission experiment

Do not integrate the early-rejection candidate. It avoids parsing after browser fallback becomes definitive, but the accepted-page component control regressed in all five pairs. Complete fallback calls did not establish a useful latency improvement.

The experiment used five alternating AB/BA pairs for component scanning and complete public API operations. All 100 case evaluations passed exact output and identity checks. All 50 complete operations passed physical browser cleanup and fixture shutdown, with 30 fresh browser launches and 20 no-browser controls. No failed or excluded sample was replaced.

| Case | Baseline component median, microseconds | Candidate component median, microseconds | Baseline complete median, milliseconds | Candidate complete median, milliseconds |
| --- | ---: | ---: | ---: | ---: |
| Early rejection, 32 KiB | 10.659 | 0.690 | 267.908 | 267.779 |
| Early rejection, 512 KiB | 73.717 | 0.156 | 273.302 | 272.358 |
| Accepted, 512 KiB | 73.778 | 130.560 | 4.510 | 3.630 |
| Late hydration, 512 KiB | 457.505 | 480.089 | 4.184 | 2.913 |
| Late rejection, 512 KiB | 73.292 | 72.924 | 273.462 | 270.991 |

The accepted component median increased 76.964 percent, with nonoverlapping observed ranges and a higher candidate value in every pair. Its cause is unverified. Source inspection found early-return checks but no added JSON parse or clone on that path. No native branch, inlining or allocation attribution follows from this result.

The early-rejection component savings account for less than 0.03 percent of corresponding complete fallback medians. Complete fallback ranges overlap. Accepted and hydration complete controls were lower in every pair despite their component results, so those changes cannot substantiate the avoided-scan mechanism.

These are optimized release test executables with test counters and unwind behavior. Component intervals include returned-state destruction. Production retains accepted state in capture frames. Each process runs cases in fixed order, so avoiding earlier scans changes subsequent allocator and cache history. The complete scope includes fixture generation, HTTP, discovery, any required fresh browser, synthesis and a useful generation-1 Markdown call. It excludes MCP/server routing. There is no scheduler or stage profile, production CLI measurement, WAN or concurrent-user result.

[Raw pairs, build identities and limits](ssr-admission-2026-12-07.json) preserve the rejected result. The frozen measurement manifest SHA-256 is `009d4afe838e3db04dfa6cb4dddd433afc07d7cedf16d71bc7567194824c90a1`; its original raw summary SHA-256 is `7c407c7df9479cfa7f2f944e7a5357737cde10c04e9429dbf217d37e80bdbc25`. Root checked both digests, all 100 sample entries and both executable hashes before publishing this decision. Historical evidence remains unchanged.
