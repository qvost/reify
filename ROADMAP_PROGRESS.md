# Reify evolution progress

Updated 2026-12-12 for v0.2.10.

The six roadmap capabilities and subsequent fixes are implemented. Workspace,
Node and Python package metadata now target 0.2.10. Release CI now requests the
nine Chromium correctness scenarios and selects a native Intel runner for Intel
macOS bindings. The [release verification report](docs/verification/release-0.2.10/README.md)
records all five investigations and the completed integrated checks, including
1,331 workspace tests, the installed client matrix, Chromium correctness,
signed profiles and native Python/Node packages. It also records Algolia's
remaining discovery limitation and the separate hosted publication checks.

The implementation record below began on 2026-11-27. Its test counts and timings
describe individual commits, not the current release suite.

## Verified implementation sequence

- Baseline checkpoint `1edf521`: preserved pre-existing document compilation,
  extraction, and CLI changes after workspace tests and Clippy passed (154 tests).
- Feature 1, `90c06af`: bounded concurrent HTTP-aware SWR response cache,
  ETag/304 validation, credential/variant isolation, streaming cache admission,
  mutation invalidation, and MCP/HTTP cache indicators. 169 workspace tests passed.
  Fat LTO warmed lookup fixture: approximately 223 ns per lookup; this excludes
  rendering, serialization, and transport, and is not whole-invocation latency.
- Feature 2, `0911b43`: mutation flags, strict JSON/form schemas, encoding-aware
  endpoint clustering and execution, conservative MCP annotations, and speculative
  same-origin POST-form inspection without submitting or exposing live values.
  181 workspace tests passed. Form serialization fixture: 410 ns mean.
- Feature 3, `13b1b2d`: bounded same-origin document crawl (four Tokio workers, depth two,
  eight additional pages, 1.5-second ceiling), dedicated document readers, and
  server/CLI/watch integration. 186 workspace tests pass; Clippy passes.
- Feature 4, `b2bc02e`: mount-scoped MCP 2026-07-28 resources and prompts, typed portable
  models, content/link views backed by known document plans and the response
  cache, inert tool-specific task templates, mutation warnings, JSON/SSE routing,
  and strict URI/header/argument validation. 199 workspace tests pass; Clippy passes.
- Feature 5, `ab3ce4f`: shared admission/retry/circuit policy for buffered calls, streaming
  calls, resources, and SWR refreshes. Adaptive buckets, bounded origin/queue state,
  jittered safe-request retries, Retry-After, body-completion outcomes, cancellation
  recovery, mutation cache fencing, and a shared execution deadline. 218 workspace
  tests pass; Clippy passes.
- Feature 6, `ebf32ba`: shared bounded HTTP transport for tool calls, SSR pages, and
  presentation scripts. Certificate-validated HTTP/2 multiplexing and same-port
  Alt-Svc HTTP/3 reuse, native Quinn early requests, single-use origin/settings
  scoped tickets, streamed cancellation, and original deadlines. A held-packet
  fixture proves server application delivery before handshake completion; rejected
  early data and HTTP 425 recover once. Credentials, mutations, queries, and
  body-bearing requests cannot enter early data. All 243 workspace tests and
  warning-denied Clippy pass; the 25 new tests also pass under Fat LTO. Five
  repeated transport benchmark runs complete without errors, each accepting all
  20 eligible early redials. Protocol scope and limits are in `TRANSPORT_DESIGN.md`.

Every completed feature has run `cargo test --workspace` and
`cargo clippy --workspace --all-targets -- -D warnings`. No existing tests have
been removed. Explicit release benchmarks are ignored in normal debug test runs.
Run `scripts/verify-roadmap.sh` for the reproducible combined gate. Benchmark
scope/results are documented in `PERFORMANCE.md`; tests are recorded in
`VALIDATION.md`. The original local-only status applied to that checkpoint;
it does not describe the current branch or published releases.

## Continuing improvements

The six roadmap features are implemented. The first additional correctness
increment, `3699f17`, introduces typed local transport capacity errors. A real
pending-body saturation fixture reproduced five false upstream failures before
the change; local rejection now preserves normal circuit state and prior failure history,
and freeing one stream allows immediate recovery. The existing abandoned
half-open probe policy remains conservative. All 244 workspace tests and
warning-denied Clippy pass. The new regression also passes under Fat LTO; both
resilience release benchmarks complete with zero errors. The real HTTP fixture
still observes 100 upstream calls in 9,003 ms at 10/s with burst 10.

The second additional increment prepares immutable resource and prompt arrays
once per application generation and serializes borrowed listing envelopes directly for
JSON/SSE. All 248 workspace tests and warning-denied Clippy pass, including
generation replacement, wire-model equivalence and metadata/TTL preservation.
Five alternating full-route release runs lower median run-mean resource-list time
from 18.425 to 14.740 µs and prompt-list time from 26.182 to 18.175 µs. All 200,000
timed responses return the expected catalog counts with no errors.
The production Fat LTO/panic-abort build and CLI help check also pass.

The third additional increment removes both lifetime token maps. A server-scoped
authenticated token derives stable identity from the actual compilation key and
one 32-byte secret, preserving tokens across expiry, invalidation, remount and
healing. All 260 workspace tests and warning-denied Clippy pass; all 12 new cases
also pass under Fat LTO, as do the production build and CLI help check. Five
alternating release runs complete two million real warm HTTP lists and one
million mount/prepared-read/invalidate cycles without errors. The measured warm
route cost is +187 ns (2.8%); churn RSS growth is 18,812 → 8–12 KiB for 100,000
cycles. RSS is a diagnostic, not a whole-process memory bound. `STATE_DESIGN.md`
records the architecture and staged limits still to implement.

The fourth additional increment bounds admitted cold/fresh compilation at 32
before retaining a gate or waiter, keeps ordinary warm hits independent, and
retains built-in server/CLI build permits through actual blocking synthesis
completion after awaiter cancellation. Weak gate retention stays bounded without
evicting a live gate. All 270 workspace tests and warning-denied Clippy pass;
44 release tests, the production Fat LTO/panic-abort build and CLI help pass.
Five matched release comparisons finish two million listings and one million
mount cycles with zero errors; overlapping ranges establish no clear speed
change. A separate full-quota fixture completes 50,000 fully parsed warm
bootstraps, median run mean 22.046 µs, while 32 suspended builds are held. This
does not claim active browser contention or a physical child-process bound.

The fifth additional increment bounds each store to 1,024 installed generations
and four preparation candidates by default, with explicit positive configuration.
All trusted preload and recovery writes share fallible admission. Queued/running
blocking preparation and completed candidates retain their permits through
publication; live rows are not evicted to admit new keys. Fresh domain installs
retire document rows atomically, and internal mount receipts retain the exact
selected generation. Public mount/snapshot signatures stay the same; embedding
callers must handle the new `Result` returns from `insert` and
`replace_if_current`. All 289 workspace tests, warning-denied Clippy, 93 targeted
release tests, the production Fat LTO/panic-abort build and CLI help pass.
Five comparisons finish two million listings, one million mount cycles and
100,000 fully parsed warm bootstraps without errors; overlapping timing ranges
establish no speed change. Five current-only full-store runs complete 50,000
checked replacements/prepared reads at 1,024 rows, median run mean 56.998 µs.
These are owner counts and fixture costs, not whole-process byte bounds.

The sixth additional increment reserves bounded authority state before recovery
jobs start: at most 256 active/cooling authorities, without eviction of active
or unexpired owners. Completion reuses its reserved row, including failure and
panic handling under unwinding. Recovery's cooperative 45-second deadline now
includes validation, preparation and publication. A real held blocking-pool test
proves timed-out jobs free logical capacity while actual preparation remains
charged and cannot publish later. All 303 workspace tests, warning-denied Clippy,
83 targeted release tests, the production Fat LTO/panic-abort build and CLI help
pass. Five model-clock bookkeeping runs complete 500,000 checked cycles at
256-row occupancy, median run mean 1.647 µs; this is not recovery throughput or
browser latency.

The seventh additional increment fences internal queued recovery observations to
the exact failed generation using weak evidence. Replacement and invalidate/remount
races discard stale observations before authority admission, while public manual
submission retains current-at-dequeue behavior. The 64-item queue stores fixed
routing/evidence records and drops unused diagnostic Strings. Eight new tests
bring the workspace total to 311, including actual buffered/SSE HTTP failures,
weak ownership, stale recovery and both queue/publication races.

The eighth additional increment validates compiler-result freshness before
preparation and again under the store writer before publication. Expired cold
results cannot leave rows installed; expired fresh results cannot replace usable
incumbents or retire their documents. A private publication policy preserves
trusted stale preloads and obsolete-CAS precedence. Nine new tests bring the
workspace total to 320, including held-writer checks, all expiry forms, actual
MCP error handling and successful later recovery.

The ninth additional increment bounds physical Chromium ownership at 64 queued
startups, live owners and unfinished reapers together. One non-Clone reservation
follows actual blocking startup through child wait, stderr join and profile
cleanup. Completion notifications replace cleanup polling; native thread creation
failures retain synchronous cleanup, and uncertain cleanup quarantines capacity.
Twenty-three new tests bring the workspace total to **343**, with all preceding
cases retained, warning-denied Clippy, 75 targeted Fat LTO release cases, the
production panic-abort build and CLI help passing. The public queued-startup
regression fails on the previous implementation. Five current-only release runs
complete 500,000 reservation cycles at 63 retained owners, median mean 64 ns.
Five real Chromium lifecycles complete with five profiles removed, median
532.356 ms including the preserved 500ms cleanup grace. Both scopes report zero
errors; no speedup or complete website compilation latency is claimed.

The tenth additional increment fixes overflow in transport deadline composition.
Maximum positive durations no longer panic before applying a finite caller
deadline, including expired requests. Six new tests bring the workspace total to
**349**, covering actual loopback success, all three body deadline caps, zero
timeouts and admission release. Finite and zero timeout semantics are preserved.
The existing transport benchmark now checks exact successful server-call counts
alongside protocol, response bodies and early-data outcomes.
All 349 workspace cases, warning-denied Clippy, 31 transport Fat LTO cases, the
production panic-abort build and CLI help pass. Five final-artifact runs complete
1,200 timed successful calls plus 15 controls with exactly 1,215 server calls and
100 accepted anonymous early redials, without errors. Current-only warm H2/H3
median run p50 values are 25/34 µs; scope and limits are in `PERFORMANCE.md`, with
no before/after performance claim.

The eleventh additional increment replaces first-address QUIC starvation with
bounded family-interleaved raw transport selection. Two owned attempts use
100ms actual-start spacing under one dial deadline; one selected connection
initializes H3 before application dispatch. Actual pending/live/draining entries
share a 320-count gate per client, and local pressure permits neutral TCP
fallback. Each attempt stages two tickets; only a confirmed compatible winner
with known SETTINGS can publish, preserving real resumption after races.

Thirty-one new normal cases bring the workspace total to **380**, with all prior
cases retained. Warning-denied Clippy, 62 transport Fat LTO cases, the production
panic-abort build and CLI help pass. Real regressions reproduce both the original
IPv6-first blackhole defect and an initially discovered loser-ticket eviction.
Cancellation through the post-confirmation SETTINGS wait is proven by a remote
Session close code. Five alternating matched comparisons finish 800 checked
calls, and five warm runs finish another 1,215, all without errors. Blackhole
median run p50 is 251.351ms before (H2 fallback) and 103.422ms after (live IPv4 H3);
healthy ranges overlap. All 100 eligible warm early redials are accepted. These
are local fixture results, with exact bounds and limits in the design and
performance records.

The twelfth additional increment gives native QUIC and every TCP builder one
physical system-DNS authority across clients/runtimes. Its initial 64 slots follow
queued/running inputs and successful address iterators through actual destruction,
including cancellation and runtime shutdown. OS/NSS resolution stays in use;
there is no answer cache or new provider. Native local rejection can use warm H2
without adding upstream suppression; actual cold rejection remains typed through
Reqwest so resilience preserves remote health history.

Nineteen new normal cases bring the workspace total to **399**. Warning-denied
Clippy, 81 transport Fat LTO cases, the production panic-abort build and CLI help
pass. Manual primitive observation reproduces 128 canceled retained hostname
captures before physical drainage; controlled ownership tests cover both real
client paths and unconsumed outputs. Release artifact inventory checks caught
and corrected baseline reuse from a shared Cargo target before any timing.
Five matched public-path comparisons plus five warm runs complete **2,415**
checked server calls with zero errors; all 100 eligible early redials succeed.
Five component runs also complete 2,500 system lookups, drain 40 held canceled
jobs, and check 500,000 capacity rejections. Median rejection batch mean is 61ns;
matched cold-hostname median run p50 increases 0.428ms (about 1.0%) in this fixture.
Costs, overlapping ranges, common cold-control latency and measurement limits
are recorded rather than claiming zero overhead.

The thirteenth additional increment fixes native IPv6 URL identity. A borrowed
host removes serialization brackets only for typed IPv6; DNS and Quinn TLS share
that bare identity while HTTP authority/origin/ticket keys retain their original
form. The trusted baseline first reproduces H2 fallback where H3 is required.
The corrected public IPv6 path works with zero DNS capacity, preserves authority
and reuse, rejects wrong IP SANs without TCP replay, and resumes accepted early
data. A portable host test and platform-aware fixture classifier complete five
new normal cases, bringing the workspace total to **404**.

Warning-denied Clippy, 86 transport Fat LTO cases, production panic-abort and CLI
help pass. Static review's Windows fixture omission was corrected before the
final freeze. Five current-only IPv6 runs plus five existing warm controls
complete **1,415** checked calls with zero errors and all 150 eligible early
redials accepted. IPv6 median run p50 is 1720.466µs cold, 140.063µs immediate
reuse, 710.969µs early redial; no before/after speedup is claimed. Exact scope,
platform limits and fixture differences are recorded in the design/performance
records. Source/executable inventories and hashes match after measurement.

The fourteenth additional increment bounds physically owned pending TCP
establishment. A rooted H1 probe first proves TLS can complete after all public
bodies and Client drop, while cold cancellation closes normally. Two structural
alternatives are compared; a private Reqwest connector-future layer preserves
the mature transport with one process-wide 256-operation quota. The permit
follows Hyper's background owner through origin eviction/Client drop and is
released after inner destruction, including retained completed futures. Warm
H1/H2 reuse remains usable; raw sends and execute share typed local pressure.
This is a pending-operation bound, not a live/raw/kernel socket or byte bound.

Fourteen added normal cases bring the workspace to **418** passed. All-target
warning-denied Clippy, **100** normal transport Fat LTO tests, production
Fat LTO/panic-abort and CLI help pass. Exact executable inventories preserve all
preceding cases. A reproducible public H1/H2 example and isolated frozen baseline
build complete **2,200** paired checked calls with zero errors and exactly 200
connections. Timing ranges overlap; the unprofiled short-fixture comparison is
inconclusive, with no speedup or zero-overhead claim. Source/executable hashes
match after measurement; design, validation and performance records state the
boundary, policies and limits.

The interrupted TCP increment is complete and separately committed. Native
duplex H3 uploads remain a later candidate under the original continuous
objective; that open-ended directive is not declared complete by this recovery.
Keep further increments separately grounded, verified, measured and committed.
