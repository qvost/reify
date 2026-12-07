# Rendered search browser reuse

Dedicated browser reuse reduced warm search latency by 25.4% on the local actual-MCP fixture. Five alternating blocks each contained ten complete warm calls per arm. Every block favored the candidate. All eight fresh acceptance sessions and all forty measurement sessions passed, including pending-search refusal and cleanup.

Values below are medians of five block medians in milliseconds. Ranges describe block medians, not individual request percentiles.

| Workload | Baseline | Candidate | Baseline range | Candidate range |
| --- | ---: | ---: | ---: | ---: |
| Rendered search | 608.890 | 454.324 | 604.573 to 614.741 | 453.343 to 503.203 |
| Document | 1.742 | 1.772 | 1.661 to 1.897 | 1.704 to 1.804 |
| Records | 2.383 | 2.468 | 2.267 to 2.737 | 2.122 to 2.693 |

Document and record controls passed the predefined regression gate, which rejects a median increase exceeding both 20% and 5 ms. Cold search ranges overlapped. This experiment demonstrates no cold-latency benefit.

The baseline is `b74b9df`. Both immutable release binaries used Rust/Cargo 1.99.1, optimization level 3, fat LTO, one codegen unit, panic abort and stripped symbols. The browser was pinned to Chrome 156.0.8078.4. Build receipts bind source inventories, compiler executables and binary hashes. The accepted manifest froze both arms before timing. Builds, browser checks, profiling and timings used the shared exclusive lock.

The renderer belongs to its builder and keeps browser pools separate from discovery. Reuse stays within one tenant and fixed launch policy. Each request creates a fresh browser context and requires acknowledged disposal before reuse. Cancellation or ambiguous cleanup retires the process. Existing network restrictions, readiness checks and deadlines remain in effect.

There are two global retained pool reservations. Idle browsers retire after thirty seconds, and pools recycle after one hundred uses. Reservations last until eviction or builder destruction. Physical cleanup can overlap replacement, so two reservations do not mean a strict two-process limit. Other builders can use the fresh-browser fallback when retention is unavailable.

A separate eight-session diagnostic observed 4.03 seconds of browser CPU for baseline search and 2.88 seconds for the candidate. These whole-session counters include startup and cleanup. They do not attribute individual stages. Sampled memory did not establish a reduction, and incomplete process sampling limits resource conclusions.

The historical 21% search gap against Playwright did not reproduce as a stable estimate. A fresh five-block baseline comparison showed gaps of approximately 12% to 22%. That separate experiment must not be combined with this A/B run to claim a candidate-versus-Playwright speedup.

[Machine-readable results](rendered-search-2026-12-07.json) retain block values, identities, report hashes and the local evidence location. The campaign covers anonymous loopback calls at concurrency one. Live sites, concurrent contention, retained-browser fairness and long-running memory behavior require separate evidence.
