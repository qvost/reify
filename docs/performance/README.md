# Performance campaign, December 2026

This campaign compares exact useful outputs before accepting speed changes. Published measurements describe their fixtures and host. They do not establish a universal performance optimum. Historical benchmarks and failed attempts remain unchanged.

Use the [documentation index](../README.md) for the other project guides.

## Integrated changes

| Area | Result | Evidence |
| --- | --- | --- |
| Rendered search | Warm block median 608.890 to 454.324 ms, 25.4% lower. All five candidate blocks lower. No demonstrated cold or memory improvement. | [Rendered search](rendered-search-2026-12-07.md) |
| Record compaction | Large unprojected JSON POST with 4,000 rows, reused connection, 14.566 to 10.526 ms. Exact structured output and partial visible notice preserved. | [Records](records-2026-12-07.md) |
| Buffered upstream body | Removed one body-sized allocation on the ordinary buffered branch. Full-call latency improvement inconclusive. | [Buffered body](buffered-body-2026-12-07.md) |
| Remote CLI calls | Complete mounted remote call median 4.935 to 3.030 ms on the loopback fixture, candidate lower in all five pairs. Local one-shot benefit not established. | [CLI and bridge](cli-remote-2026-12-07.md) |
| Workflow leaf reuse | Large local first-use median 495.292 to 146.435 ms. Larger fixtures improved in all pairs, with increased temporary leaf retention during synthesis. | [Synthesis](synthesis-2026-12-07.md) |
| Synthesis ordering | Distinct-URL first-use median 2.278 to 1.502 ms; paired median fell 0.780 ms in five alternating pairs. Exact old ordering and duplicate identity were preserved. | [Round two](round-two-2026-12-08.md#synthesis-ordering) |
| Expired cache validation | At eight concurrent expired reads, conditional requests fell from eight to one. Batch completion was lower in all five pairs for JSON and SSE, by paired medians of 0.347 and 0.351 ms. | [Round two](round-two-2026-12-08.md#expired-cache-validation) |

Each result uses its own useful-work boundary. Percentages across rows must not be combined. Allocation diagnostics count requested sizes rather than RSS. Synthesis first use is a synchronous local composition, not an MCP or network call.

## Rejected candidates

| Candidate | Decision |
| --- | --- |
| [SSR early admission](ssr-admission-2026-12-07.md) | Accepted-page component regressed in all five pairs. Complete browser-fallback benefit not established. |
| [Prepared binding ownership](bindings-2026-12-07.md) | Allocation requests decreased, but complete-call regression signals remained across two experiments. Preserve isolated candidate. |
| [Mounted workflow source comparison](mounted-workflows-2026-12-07.md) | No consistent complete-call gain. Non-observed two-step large-schema case slower in all five pairs. |
| [Initial expired-cache gate](cache-expired-2026-12-07.md) | The first gate candidate reduced duplicate validation but did not meet its control criteria. A revised candidate was measured separately in round two. |
| [Lazy gateway notification JSON](gateway-notifications-2026-12-07.md) | Allocation mirror improved. Complete socket timing mixed; enabled notification control slower in all five 1 KiB pairs. Preserve isolated candidate. |
| Document extraction reuse | Median per-case reduction was -0.005% across 64 socket workloads; only two cases improved in every pair. |
| Renderer setup batching | Pair signs were mixed for document, records and search. The search median changed by about 0.15%, within overlapping block ranges. |
| Typed binding headers | Allocation counts fell, but complete-call results were mixed and several Node controls regressed. |

A failed latency candidate is not rescued by quoting its component allocation count. The reports retain every pair, controls and unsuccessful setup attempts.

## Coverage and remaining limits

| Public capability | Campaign evidence and remaining gap |
| --- | --- |
| Static/SSR discovery and hydration | Exact fixture output, browser fallback and successful cleanup checked. SSR optimization rejected. Broad public-site performance and production-profile parser attribution remain unmeasured. |
| Browser discovery and rendered search | Dedicated execution renderer reuse measured through actual MCP. Concurrent discovery queues, fairness, throughput tails and cancellation-to-physical-reap latency remain unmeasured. |
| Crawl, search controls and API-host policy | Existing correctness gates preserved. Page-local repeated script validation is source-supported, but material request cost is unmeasured. Shared URL verdict reuse rejected because freshness and tenant lifetime are not proven. Compact crawl metadata deferred. |
| REST/OpenAPI/GraphQL/schema inference | Workflow dependency synthesis measured locally. Broad capture/schema/ranking scales and complete discovery-to-first-call costs remain unmeasured. |
| Documents, links, contacts and page inspection | Document controls passed in rendered-search and records campaigns. Broad document shapes, combined versus granular inspection and WAN latency remain unmeasured. |
| Records, projection and pagination | Rows 20/400/4,000, nested notices, full structured schema output, zero/null/false, JSON/SSE and cache controls checked. Arbitrary full pagination traversal remains outside the measured matrix. |
| JSON/form mutations and unary gRPC-Web | Compaction/body checks preserve gRPC binary/text protocol controls; cache mutation epoch fixtures passed. Broad mutation throughput and delayed TLS origins remain unmeasured. |
| Mounted workflows | [Source-comparison candidate rejected](mounted-workflows-2026-12-07.md) after 800 exact useful calls with no consistent benefit. No subscription implementation changed. |
| SSE, GraphQL SSE and WebSocket subscriptions | Complete unary SSE body/terminal controls checked. Long-lived subscription throughput, backpressure, time to first useful event and cancellation tails remain unmeasured. |
| Transport, DNS, TLS, H2/H3 and retries | Ordinary buffered body copy removed. Historical protocol microbenchmarks were not rerun as campaign claims. Complete delayed/TLS/multi-origin concurrency remains unmeasured. |
| Response cache | [Forty-one baseline socket cases](cache-baseline-2026-12-07.md) passed MISS/HIT/304/no-store/SWR/policy/mismatch/mutation/cancel oracles. The first bounded gate was rejected. A revised gate passed 39 focused checks, 24 socket acceptance cases and 120 measured batches. It reduced duplicate expired validation at concurrency eight, with an unexplained submillisecond slowdown in no-store controls and unmeasured allocation cost. See [round two](round-two-2026-12-08.md#expired-cache-validation). |
| MCP protocol, exports and routing | Real initialization/list/bootstrap/direct/dispatcher and complete JSON/SSE calls exercised in selected campaigns. Large catalogs, every protocol revision, resources/prompts and export throughput remain unmeasured. |
| Multi-tenancy, mounting, drift and admission | Focused tenant/auth/generation/refusal correctness checked. Sustained mixed-tenant churn, healer races under load, useful throughput and p95/p99 remain unmeasured. |
| Bridge and extension | Exact fresh lookups, cache HIT credential checks, rotation/revocation, tenant denials and subprocess cleanup passed in CLI fixtures. Real extension concurrent updates and browser-session performance remain unmeasured. |
| Python/Node APIs and sessions | Installed artifacts, exact output/lifecycle gates, allocation diagnostic and two complete-call comparisons completed. Ownership candidate rejected. Broader APIs and real host application workloads remain unmeasured. |
| Embedded/signed/disk profiles | Existing correctness and CI gates preserved, including a writer-release fixture race fix. Cold verified download/install, catalog diversity and warm/cold disk startup performance remain unmeasured. |
| CLI watch, doctor, install and profiles | Remote call branch measured. Configuration correctness remains more relevant than speculative micro-optimization; watch/canary and large-output performance remain unmeasured. |
| Telemetry, deployment and installation | Platform workspace and distribution CI tracked separately. Telemetry enabled/disabled useful workloads and exporter slowdown are unmeasured. Packaging integrity is a correctness gate. |

The remaining items identify limits of the current evidence, not permission to weaken deadlines, sandboxing, credentials, output schemas, mutation retries or cleanup. Further changes require a representative workload and a measurable opportunity. Source hypotheses alone do not justify a cache, runtime redesign or another round of tuning.
