# Performance audit

The [December 2026 campaign](docs/performance/README.md) contains the latest
performance results. Its [December 11 runtime measurement](docs/performance/measured-runtime-2026-12-11.md)
compares a frozen current baseline with a document-formatting optimization,
both identifying as v0.2.9. Five alternating pairs completed 32,000 useful calls
with zero errors: 12,000 mixed calls and 20,000 cached large-document calls,
covering JSON and SSE.

On cached large documents, median gateway CPU fell from 0.345 to 0.285 ms per
call, 17.4% lower. Pooled complete-call p50 fell from 0.625 to 0.550 ms, 12.0%
lower. No general mixed-throughput or production speedup was demonstrated. Two
original mixed-stratum guard signals and the separate 2,000-call paced
investigation remain in the report. Control calls are excluded from the scored
total. See the [paired analysis](docs/performance/evidence/measured-runtime-2026-12-11/result-analysis.json)
for exact values.

The dated audits below retain their original measurements and limitations.
Their component timings and percentages describe separate workloads and must
not be combined with the current result.

## Pending TCP establishment ownership (2026-11-27)

The performance verdict is **inconclusive**: all four scopes' run-p50 ranges
overlap, the process executions are short, and no hot-stage profile is available
to attribute a limiting stage. This ownership/count correction makes no speedup
or zero-overhead claim. Reqwest's layered connector adds type-erasure allocations;
the generic admission wrapper adds no further future allocation. The quota's
initial 256-operation policy is not a measured optimum or memory bound.

Five paired runs compare archived `b41bddc` with the corrected code. Both use the
identical public-client example in `crates/reify-transport/examples/tcp_establishment.rs`:
ten fresh rooted fixtures per H1/H2 protocol, one timed cold call and ten timed
reuse calls per fixture. Cold timing includes per-origin client creation and
TCP/TLS establishment. Every timed response checks status, protocol and full
`ok` body. Each server must observe eleven calls and exactly one connection.
Certificate/listener/client setup, output and shutdown are outside timing.
IPv4 literals exclude DNS. Each side uses the same no-delay server socket,
two-worker runtime, lock-pinned dependencies and release Fat LTO, one codegen
unit, panic-abort profile, with identical dev/test-util features. Baseline and
current build targets are separate; all compilation finishes before timings.
Copied binaries and source inventories are SHA-256 checked before and after.

Values below are median run p50 in microseconds, with minimum–maximum run p50
in parentheses. Each run supplies ten cold and 100 reuse samples per protocol;
each side has five runs. Pair order alternates to reduce drift.

| Scope | Baseline µs (range) | Current µs (range) |
| --- | ---: | ---: |
| H1 cold | 688.232 (646.661–779.311) | 692.259 (653.811–738.766) |
| H1 reuse | 38.224 (37.354–60.712) | 40.762 (37.325–51.639) |
| H2 cold | 703.721 (680.992–770.748) | 722.660 (702.181–755.819) |
| H2 reuse | 43.660 (42.382–72.713) | 48.806 (46.104–51.579) |

The ten paired children complete **2,200 checked/timed calls**, **4,400 body
bytes**, **200 accepted connections**, and **zero errors**. Separate 220-call
debug preflight and 220-call resource-counter control are excluded from that
measured aggregate. Warm calls prove reuse through exact accepted-connection
counts; fast rejection cannot masquerade as successful throughput. Saturation
and background ownership are verified by normal rooted tests, not by these
unsaturated timing distributions.

The host has sixteen logical CPUs, Linux x86-64, Rust/Cargo 1.99.1 and the
powersave governor, with no build-profile environment overrides. Load average
was 3.78 before/after this short batch; compilation was absent. An unreported
resource control used 24.899ms user plus 8.955ms system CPU over 29.720ms wall
and observed 1,761 voluntary and three involuntary context switches. These
counters are compatible with the two-worker fixture; they do not isolate the
cost of TLS, loopback scheduling, client middleware or the load generator.
`perf`, `strace` and `pidstat` were unavailable. Consequently no causal latency
comparison or throughput/production-concurrency claim is made. The count bound
is proved separately; a pending connector may own multiple address attempts,
and completed/live sockets are outside it.

Reproduce one current process with
`cargo run --release -p reify-transport --example tcp_establishment`.
The frozen baseline archive, synthesis, plan, full raw samples, environment,
resource counters, exact work summaries and executable hashes are retained for
this session in `/tmp/reify-tcp-ownership`. `results.json` holds all five pairs;
`benchmark-plan.md` records the decision threshold and measurement limits.

## Native IPv6 identity (2026-11-27)

This correctness increment has current-only measurements, not a before/after
speedup claim. The saved trusted baseline `97e0dff` regression returns H2 instead
of H3 after advertisement at zero DNS capacity. The corrected borrowed host
identity enables actual IPv6 H3, preserves bracketed authority, and verifies the
IP certificate. Final workspace/Clippy, 86 normal transport release cases, and
the separate production Fat LTO/panic-abort build pass before measurement.

Five release children each create ten trusted IPv6 peers and client pools with
isolated DNS capacity zero. Each performs one untimed H2 bootstrap, timed cold
H3, timed immediate H3 reuse, and timed accepted anonymous early redial. Ticket
readiness and close are outside call timing. Bodies/status/protocols, bracketed
authority, connection identity/reuse and early outcome are checked on every
response. The client-facing TCP/UDP path uses IPv6; the existing relay's internal
server leg is IPv4. The opt-in benchmark fails if IPv6 is unavailable.

Run p50 values, in microseconds through full body consumption:

| Run | Cold IPv6 H3 | Immediate reuse | Accepted early redial |
| --- | ---: | ---: | ---: |
| 1 | 1603.216 | 135.808 | 707.406 |
| 2 | 1720.466 | 138.374 | 710.969 |
| 3 | 1786.600 | 143.001 | 725.301 |
| 4 | 1618.606 | 140.063 | 710.908 |
| 5 | 1885.756 | 142.984 | 727.995 |
| Median | 1720.466 | 140.063 | 710.969 |
| Range | 1603.216–1885.756 | 135.808–143.001 | 707.406–727.995 |

Each phase has ten individual samples; p50/p95 use indexes 5/9, so the printed
p95 is the maximum, not a robust tail estimate. Median run maxima are 2495.239,
151.010 and 783.459µs respectively. Timing includes request construction and
response checks/body consumption, excludes peer/client/certificate construction,
H2 bootstrap, ticket-readiness/close and teardown. It is not WAN, external DNS,
whole-MCP, browser or compilation latency. No allocation count is measured.

Each child proves **40 server calls: 30 timed + 10 controls = 10 H2 + 30 H3**,
including ten accepted early redials. Across five children: 200 checked calls,
150 timed + 50 controls, 50 accepted early redials, zero errors, DNS capacity zero.
Five interleaved existing warm/resumption children add exactly 1,215 checked
IPv4 calls, accepting all 100 eligible early redials and zero under Disabled.
Their median run p50 values are 25µs warm H2 (25–26), 34µs warm H3 (34–35),
763µs confirmed redial (761–784), 668µs early redial (655–679). These are current
control observations, not matched gains. The IPv6 fixture echoes an extra
response header and measures one immediate reuse per fresh peer; the older
control measures 100 steady requests. Redial request-construction boundaries
also differ. Do not infer an IP-family overhead from these different scopes.

Suite total: **1,415 checked server calls, 1,350 timed + 65 controls, 150 accepted
anonymous early redials, zero errors**. Source and executable hashes match before
and after all samples; exact executable inventory contains 86 normal + 5 ignored
tests, including every new case. No worktree switch/shared-cache comparison or
linking occurs during timing. The earlier debug preflight is excluded.

Linux x86-64, Rust/Cargo 1.99.1, 16 CPUs, powersave governor; normal desktop
activity, load 1.31/1.73/1.44 at both endpoints. Measurement ran November 26,
2026 22:13:13–22:13:16UTC (November 27 local time). Fat LTO/one codegen unit,
test unwinding and test-util/private seams; production panic-abort separately
verified. No profile overrides or CPU/allocation profiler. Full raw output,
work counts, environment, source manifest and artifact hashes are retained for
this session in `/tmp/reify-ipv6-identity`; `/tmp` is not permanent storage.
The measured test executable SHA-256 begins `0c748e160062`.

```sh
cargo test -p reify-transport --lib --release dns::tests::ipv6::benchmark_ipv6_identity_paths -- --ignored --exact --nocapture
```

## Shared physical DNS admission (2026-11-27)

The production baseline is `9400bed`. Five alternating comparisons use identical
public-client fixtures on baseline/current release executables. Each child creates
20 fresh trusted peers/client pools for each of hostname H2, literal-IP H2 and
hostname QUIC. H2 advertisement is disabled for the first two modes; each has a
cold request followed by a warm request. QUIC has an untimed H2 advertisement
followed by one cold H3 request with EarlyData Disabled. All bodies/statuses,
protocols and exact server counters are checked. Client/certificate construction,
controls and teardown are excluded from per-call timing.

These are run p50 values in milliseconds, through complete body consumption:

| Run | Hostname H2 before | After | Literal H2 before | After | Hostname H3 before | After |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 41.651 | 42.379 | 41.497 | 41.492 | 102.762 | 103.695 |
| 2 | 42.306 | 42.494 | 41.508 | 41.530 | 103.559 | 103.313 |
| 3 | 42.404 | 42.499 | 41.501 | 41.467 | 103.620 | 103.455 |
| 4 | 42.034 | 42.476 | 41.820 | 41.498 | 103.243 | 103.569 |
| 5 | 42.048 | 42.119 | 41.030 | 41.819 | 103.759 | 102.985 |
| Median | 42.048 | 42.476 | 41.501 | 41.498 | 103.559 | 103.455 |

Cold-hostname median run p50 increases **0.428ms, about 1.0%** in this fixture;
each paired run increases, by 0.071–0.728ms. Baseline/current run-p50 ranges are
41.651–42.404 / 42.119–42.499ms. Their overlap does not establish zero overhead.
Both literal-IP cold controls spend about 41.5ms with no hostname resolution;
the common cold-path cost was not profiled and must not be labeled DNS time.
Hostname H3 includes this host's IPv6-first localhost selection against the
IPv4-only live fixture and the existing 100ms address stagger. Its baseline/
current ranges overlap at 102.762–103.759 / 102.985–103.695ms. This is not an
isolated admission-cost, DNS-server, WAN or general H3 speed measurement.

Warm H2 median run p50 is 84.352→82.165 µs for hostname URLs and
83.363→82.286 µs for literal URLs, with overlapping ranges. Per-child totals are
**120 server calls: 100 timed + 20 controls, exactly 100 H2 + 20 H3**. Across ten
children: 1,200 completed calls, zero errors. Per-call p50/p95 use indexes 10/18
of 20 observations; they are not interpolated quantiles. The small sample size
and desktop-host variation limit tail comparisons.

Five current-only admission children each hold eight private backend jobs, drop
their eight callers, and check 100,000 explicit local rejections while every slot
remains occupied. All eight backend calls then physically complete and all eight
slots become reusable. Run median batch means are 45, 61, 61, 45, 61 ns per rejection
(25 batches of 4,000); their median is **61 ns**, with maximum-batch means 56–68 ns.
These are batch means, not individual-request percentiles or an end-to-end HTTP
claim. The fixture uses isolated capacity 8 to observe ownership; it does not tune
or benchmark the production 64-job policy under external DNS load.

Each admission child also performs 500 actual system/NSS localhost lookups and
consumes 1,000 zero-port loopback addresses. Run p50 values are 116.118, 157.343,
132.887, 152.382, 122.926 µs; median **132.887 µs**, range 116.118–157.343 µs.
Run p95 median is 353.759 µs (328.680–369.022); the largest observed call is
1.173 ms. This current-only scope includes submission, system resolution,
scheduling and iterator consumption. It is not a matched resolver-overhead claim.
Total component work: 2,500 actual system lookups / 5,000 consumed addresses,
40 held backend calls canceled by their awaiters and physically drained, and
500,000 expected capacity rejections; zero unexpected errors.

Five current-only existing warm/resumption children each complete 243 checked
calls: 240 timed + 3 controls = 102 H2 + 141 H3. All 100 anonymous early redials are accepted;
Disabled accepts zero. Median run p50 is 26 µs warm H2 (25–73), 35 µs warm H3 (35–36),
772 µs confirmed redial (753–794), 664 µs early redial (655–677). These add 1,215
server calls. Across the entire suite: **2,415 server calls, 2,200 timed + 215 controls,
zero errors**. No matched warm/resumption speedup is claimed.

Measurements ran 2026-11-26 21:55:00–21:55:48 UTC (November 27 local time), Linux
x86-64, Rust/Cargo 1.99.1, 16 CPUs, powersave governor; load moved 2.00/1.74/1.36→
1.37/1.61/1.34 with normal desktop activity. Fat LTO/one codegen unit uses test
unwinding and test-util/private test seams; the production panic-abort workspace
build and CLI are separately checked. No profile overrides, CPU sampler or
allocation profiler were used. No linking occurs during measurement.

The initial shared-target build reused the baseline test executable for current;
its 62-test count was caught before timing. After cleaning transport outputs,
current 81+4 and baseline 62+3 executable inventories were checked explicitly.
Final source/executable hashes match before and after all samples. Baseline
SHA-256 begins `678bb012718c`; current begins `9b61defe287a`. Full hashes, raw
outputs, counts, environment, source manifest and the rejected build log are
retained for this session in `/tmp/reify-dns-ownership`; `/tmp` is not permanent
project storage. Use separate target directories or clean and check executable
inventories when reproducing a comparison between worktrees.

Reproduce current scopes:

```sh
cargo test -p reify-transport --lib --release tests::dns_benchmark::benchmark_hostname_resolution_paths -- --ignored --exact --nocapture
cargo test -p reify-transport --lib --release dns::tests::benchmark_physical_dns_admission -- --ignored --exact --nocapture
cargo test -p reify-transport --lib --release tests::benchmark_transport_pool_and_resumption -- --ignored --exact --nocapture
```

## Bounded QUIC address selection (2026-11-27)

Five alternating matched release comparisons use production baseline `3cf5040`
and the final source-frozen implementation. Each child uses ten healthy fresh
clients and thirty clients whose first IPv6 localhost UDP route is a bound silent
socket while IPv4 QUIC is live. Both artifacts use the same public-API harness
and test-only TCP/UDP port-reservation correction. The fixture explicitly asserts
IPv6-first localhost and IPv6 loopback availability. These are the printed
per-call p50 values, in microseconds, through complete two-byte body consumption:

| Run | Healthy before, µs | Healthy after, µs | Blackhole before, µs | Blackhole after, µs |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1,557 | 1,594 | 251,075 | 103,374 |
| 2 | 1,568 | 1,560 | 251,659 | 103,453 |
| 3 | 2,291 | 1,592 | 251,024 | 103,422 |
| 4 | 1,543 | 1,618 | 251,819 | 103,622 |
| 5 | 1,629 | 1,675 | 251,351 | 103,365 |
| Median | 1,568 | 1,594 | 251,351 | 103,422 |
| Range | 1,543–2,291 | 1,560–1,675 | 251,024–251,819 | 103,365–103,622 |

The blackholed-primary fixture improves from **251.351ms H2 fallback** to
**103.422ms live IPv4 H3**, comparing medians of the five run p50 values. This is
address recovery under the chosen 100ms stagger versus the previous 250ms
opportunity timeout; it is not a raw H3-versus-H2 speed comparison or general
internet result. Healthy p50 ranges overlap; no healthy-route speed improvement
is established. Blackhole run p95 medians are 252,031µs before (251,342–252,274)
and 104,749µs after (104,383–104,996). Healthy p95 medians are 3,228µs before
(3,061–3,925) and 3,210µs after (3,089–3,325). With ten healthy samples the printed
index-9 "p95" is the maximum; blackhole uses index 28 of thirty. P50 indexes are
5 and 15 respectively, not interpolated quantiles.

Every child checks **80 actual server calls**: 40 timed successes plus 40 untimed
H2 advertisement controls. Healthy calls return H3 on both artifacts; blackhole
calls return H2 before and H3 after. Anonymous/no-ticket and Disabled policies
alternate, with 15 of each per blackhole child. Every response is 200 with body
`ok` and no early application attempt. The silent first UDP route must receive
real traffic. Per-child counters are 70 H2 + 10 H3 before and 40 H2 + 40 H3 after.
Across ten children: **400 timed successes, 400 controls, 800 server calls, zero
errors**. This establishes completed protocol/application work, beyond loop
iterations. Setup, root/certificate/client creation, H2 control and teardown are
outside per-call timing, but included in external child CPU/wall.

Five interleaved current-only warm/resumption children preserve the existing
scope of 243 calls each (240 timed plus three controls), exactly 102 H2 + 141 H3,
with all response bodies checked. All **100** anonymous early redials are accepted;
Disabled accepts zero. Current warm/redial run p50 values are:

| Run | Warm H2, µs | Warm H3, µs | Confirmed redial, µs | Early redial, µs |
| --- | ---: | ---: | ---: | ---: |
| 1 | 25 | 34 | 757 | 658 |
| 2 | 25 | 35 | 763 | 666 |
| 3 | 26 | 35 | 782 | 668 |
| 4 | 25 | 34 | 762 | 641 |
| 5 | 26 | 35 | 759 | 658 |
| Median | 25 | 35 | 762 | 658 |
| Range | 25–26 | 34–35 | 757–782 | 641–668 |

Warm phase elapsed medians are 3,381µs H2 (2,674–3,800), 3,989µs H3
(3,905–4,100), 15,674µs confirmed redial (15,205–15,757), and 14,559µs early
redial (14,319–14,785). Their printed p95 medians are respectively 90, 49, 846
and 734µs; redial's index 19 of twenty is the maximum. Phase timing includes
loop overhead and redial ticket-readiness/close waits; individual call timing
excludes those waits. These are current-only observations, not matched warm
speedup claims. Warm children add **1,215** successful server calls, for **2,015**
total across the complete comparison, with zero errors.

All calls are serial within trusted local TLS/TCP/UDP fixtures; no WAN delay,
external DNS server, MCP/JSON, browser, synthesis or website compilation is
measured. Native start/ticket test instrumentation is included. Physical pending
and draining entry bounds are checked separately by actual-socket invariant
tests, not inferred from timing or presented as RSS/byte measurements. No
sampling/allocation profiler is available, so no allocation or hot-function
attribution is made. The CPU/wall ratios below include setup and teardown and
do not isolate transport costs: before 0.0146–0.0159, after 0.0340–0.0346,
warm 0.4963–0.5127. Fixed fixture timers dominate the blackhole scopes.

Linux x86-64, Rust/Cargo 1.99.1, 16 CPUs, `powersave`; load 0.87/1.50/1.33
before and 0.48/1.25/1.26 after, with desktop activity present. No linking runs
during measurement. Final sources/harness were frozen before successful workspace,
Clippy, 62-case Fat LTO transport and separate production panic-abort gates;
there are no profile overrides. Test artifacts use unwinding/Tokio test-util.
Baseline artifact SHA256:
`6adb4bdd71f42228620ba5622c6a71109b4b6039c891c94803bcc09eff561b30`.
Current artifact SHA256:
`5ff21473af4a135ea8e79018b976358c63e7c9344eeaf2a6d448b990ee556428`.
Both source and artifact hashes match afterward. Claims declared before builds,
raw outputs, environment, profile/source hashes and results are retained for this
session in `/tmp/reify-quic-address`; `/tmp` is not permanent project storage.

Reproduce the current side (requires the stated dualstack environment):

```sh
REIFY_BENCH_EXPECT_PROTOCOL=h3 cargo test --release -p reify-transport --lib tests::address_benchmark::benchmark_cold_address_selection -- --ignored --exact --nocapture
cargo test --release -p reify-transport --lib tests::benchmark_transport_pool_and_resumption -- --ignored --exact --nocapture
```

## Overflow-safe transport deadline composition (2026-11-27)

This is a correctness fix, with **no before/after performance claim**. Three
public API scenarios previously panic before applying the caller deadline.
Checked addition preserves finite caller/config/request caps, including pending
bodies, while accepting maximum positive timeout configuration.

Five current-only final-artifact release runs exercise the existing full
loopback TLS transport fixture. The following are each run's printed per-call
p50 values, in microseconds, timing execution through complete body consumption:

| Run | Warm H2, µs | Warm H3, µs | Confirmed H3 redial, µs | Anonymous early redial, µs |
| --- | ---: | ---: | ---: | ---: |
| 1 | 25 | 34 | 762 | 643 |
| 2 | 25 | 34 | 736 | 644 |
| 3 | 25 | 34 | 760 | 643 |
| 4 | 25 | 35 | 744 | 659 |
| 5 | 25 | 34 | 755 | 646 |
| Median | 25 | 34 | 755 | 644 |
| Range | 25–25 | 34–35 | 736–762 | 643–659 |

| Scope | Calls/run | Phase elapsed median (range), µs | Printed p95 median (range), µs |
| --- | ---: | ---: | ---: |
| Warm H2 | 100 | 3,478 (2,650–4,734) | 86 (31–94) |
| Warm H3 | 100 | 3,952 (3,925–4,021) | 47 (46–52) |
| Confirmed H3 redial | 20 | 15,209 (14,908–15,411) | 824 (787–844) |
| Anonymous early redial | 20 | 14,194 (14,080–14,379) | 702 (686–775) |

Each child completes **240 timed successes** plus **three untimed controls**.
Actual peer counters must equal 102 H2 and 141 H3 calls, with every response body
equal to `ok`. Across five children: **1,200 timed successes, 15 controls, 1,215
server calls and zero errors**. All **100** anonymous early redials are accepted;
disabled policy accepts zero early requests. Warm phases use one TCP connection
and then one QUIC connection per child. These checks establish that real protocol
and request work happened, beyond only incrementing a loop counter.

The body is two bytes, calls are serial, and client/server share local TLS/TCP/UDP
sockets with trusted fixture roots, default transport configuration and no
injected loss or WAN delay. Per-call timers include execution/body consumption;
phase timers also include loop/collection overhead, and redial phases include
connection close and ticket-readiness waiting outside the per-call timer.
The existing harness reports sorted indexes 50/95 for 100 calls and 10/19 for
20 calls; its redial "p95" is therefore the maximum of those 20 samples.
Certificate generation, initial seeding and fixture teardown are outside internal
phase timers but inside external child CPU/wall. MCP/JSON, probing, synthesis,
browser work and full website compilation are excluded. Ordinary configuration
is measured here; no huge-timeout speed comparison is implied.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave`; load 1.33/1.45/1.45
before and after, with desktop processes present and all linking finished before
timing. External child CPU/wall ratios are 0.495–0.512 and include setup/teardown;
they do not isolate protocol, scheduling or cleanup costs. No sampling/allocation
profiler is installed, so no hot-function, allocation or production-throughput
claim is made. The test artifact uses Fat LTO/one codegen unit, unwinding and
Tokio test clock support; the separate production panic-abort build and CLI pass.

Final test artifact SHA256:
`8ff7bf1e2da044b8cbc1075d2747a3a9917d14a8d3133293bf700f4c4f7c6aaf`.
Source hashes match before/after measurement. Raw outputs, environment, hashes
and pre-measurement claim are retained for this session in
`/tmp/reify-deadline-runs`. Reproduce:

```sh
cargo test --release -p reify-transport --lib tests::benchmark_transport_pool_and_resumption -- --ignored --exact --nocapture
```

## Physical Chromium ownership and cleanup (2026-11-27)

This increment establishes an ownership bound, with **no speedup claim**. One
shared registry admits at most 64 queued startups, live owners and unfinished
reapers combined; uncertain cleanup quarantines its slot. Five interleaved
current-only Fat LTO release runs measure the following separate scopes:

| Run | Reservation cycle mean, ns | Real Chromium lifecycle, µs | Startup, µs | Cleanup, µs |
| --- | ---: | ---: | ---: | ---: |
| 1 | 67 | 533,511 | 32,695 | 500,815 |
| 2 | 66 | 530,800 | 29,953 | 500,846 |
| 3 | 64 | 531,570 | 30,739 | 500,830 |
| 4 | 64 | 533,145 | 31,949 | 501,194 |
| 5 | 61 | 532,356 | 31,541 | 500,814 |
| Median | 64 | 532,356 | 31,541 | 500,830 |
| Range | 61–67 | 530,800–533,511 | 29,953–32,695 | 500,814–501,194 |

Each registry child performs 100,000 successful reserve/drop cycles with capacity
64 and 63 retained owners. All **500,000 cycles** succeed, with **five expected
full-capacity setup rejections** reported separately and zero errors. Timing
includes lock/count bookkeeping, Arc ownership, black-box use and Drop. It
excludes setup/final drain, the last-owner completion notification, browser or
thread creation, sockets and I/O. No allocation count is inferred.

Each real-browser child starts one installed Chromium, awaits its DevTools
announcement, drops the owner, and waits for child exit, stderr join and profile
removal. All **five browsers** start and finish cleanup, all **five profiles** are
removed, admission is reusable, and there are zero errors. The full lifecycle
timer includes native startup, isolated profile creation, threads, readiness,
the preserved 500ms SIGTERM grace, final kill/wait, reader join, filesystem cleanup
and completion waiting. It excludes executable discovery, page navigation and
capture, synthesis, HTTP/MCP calls and external network access. This is complete
browser startup/cleanup cost, not complete website compilation latency.

Cleanup occupies approximately 94% of this lifecycle fixture and is dominated
by the intentional 500ms grace. Child CPU/wall ratios are 0.125–0.172 for actual
browsers and 0.951–0.964 for the short registry children, including child startup
in those external ratios. No sampling/allocation profiler is installed, so no
per-function attribution is claimed. The 63-retained microfixture excludes the
idle lifecycle's final notification; these different operations cannot establish
its removable share of whole-probe latency or a before/after improvement.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor; load
1.23/1.68/1.64 before and after measurement. Other desktop processes remained
present. All compilation and checks finished before timing. Tests use Fat LTO,
one codegen unit and unwinding; the separate production panic-abort build and CLI
help pass. Chromium is Playwright headless shell **156.0.8078.4**, selected through
the measured children's `REIFY_CHROMIUM_PATH`. The final test artifact SHA256 is
`ac089c388420bd4575172f68a03a0c475fcaa8007eed1310e565c467111465a6`.
Source hashes were checked before and after timing. Raw runs, binary/browser
hashes, environment and the pre-measurement protocol are retained for this session
in `/tmp/reify-process-runs`; the table above preserves the measurements.

Reproduce with an installed Chromium executable:

```sh
cargo test --release -p reify-probe --lib process::admission::tests::benchmark_process_reservations -- --ignored --exact --nocapture
REIFY_CHROMIUM_PATH=/path/to/chromium cargo test --release -p reify-probe --lib process::tests::unix::benchmark_real_chromium_cleanup -- --ignored --exact --nocapture
```

## Expired compilation rejection with a live incumbent (2026-11-27)

Compiler output is checked before preparation and again under the publication
writer. Trusted stale preloads retain their separate behavior. Five current-only
Fat LTO release runs of `publication_freshness::benchmark_expired_mount_rejection`
measure complete library `mount_fresh` rejections with a fixture builder:

| Run | Expected expiry rejection mean, ns |
| --- | ---: |
| 1 | 8,723 |
| 2 | 8,712 |
| 3 | 8,691 |
| 4 | 8,685 |
| 5 | 9,111 |
| Median | 8,712 |
| Range | 8,685–9,111 |

Each child successfully mounts one live profile, then makes 10,000 timed fresh
requests whose builder returns TTL=0. Every attempt must return the exact expiry
error and preserve the incumbent Arc. After timing, a valid fresh request must
replace it with a new Arc and the same token. Residency/preparation limits are
both one. Across five runs there are **50,000 expected expiry rejections**, zero
unexpected outcomes, and **ten successful setup/postcheck control mounts**.
There are no successful timed mounts in this fixture.
These runs use the final release binary rebuilt after tightening the assertion
to check the exact expiry message. Earlier runs from the preceding artifact are
superseded and retained separately in the session's raw audit directory.

Timing includes target cloning/normalization, key derivation, gate/admission and
timeout ownership, profile plan construction, compiler-result validation,
expiry rejection, current-generation lookup and assertions. It excludes actual
probing, synthesis, preparation, browsers, network, MCP HTTP/JSON and the valid
control mounts. This measures a rejection path, not successful-request latency,
cache lookup, real website compilation or a before/after speedup. The earlier
behavior was semantically wrong, so it is not used as a performance baseline.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor, load
0.84/1.51/1.64 before and after. Compilation and all other checks finished before
timing. Child CPU/wall ratios are 0.9916–0.9939, including startup in that external
ratio; the reported means time only the rejection loop. No profiler was used,
and no allocation count is inferred. Tests use Fat LTO/one codegen unit with
unwinding; the separate production panic-abort build passes.

Raw runs, hashes, environment and pre-measurement claim are retained for this
session in `/tmp/reify-fresh-publication-runs`. Reproduce:

```sh
cargo test --release -p reify-server --test publication_freshness benchmark_expired_mount_rejection -- --ignored --exact --nocapture
```

## Generation-fenced observation queue (2026-11-27)

Internal failure observations now retain a key and weak generation evidence,
discarding unused diagnostic Strings before queueing. A queued record occupies
40 bytes on this x86-64 build; this is a host layout measurement, not an ABI,
channel-allocation size or whole-process byte guarantee. Weak references retain
control blocks but do not keep obsolete app/auth graphs alive.

Five current-only Fat LTO release runs of
`healing::tests::observations::benchmark_observation_queue_rotation` measure:

| Run | Full-queue rotation mean, ns |
| --- | ---: |
| 1 | 131 |
| 2 | 132 |
| 3 | 153 |
| 4 | 136 |
| 5 | 132 |
| Median | 132 |
| Range | 131–153 |

Each child rotates 100,000 records through an actual Tokio mpsc queue at 64-item
occupancy. The timed loop pops and checks the key/weak identity, constructs and
black-boxes a public schema-drift event, projects it, enqueues its replacement,
and checks the queue remains full. All **500,000** rotations succeed with zero
errors. **Five expected full-queue setup rejections** are separate. Event internals
can still be optimized; no allocation count is inferred from the source or timing.

This is component bookkeeping, excluding coordinator startup/locks, store lookup,
authority admission, worker scheduling, probing, synthesis, browser and network
I/O. It establishes neither full submission latency nor a before/after speedup.
The correctness suite separately exercises both real buffered/SSE HTTP failure
reporters, replacement/invalidation races and publication CAS.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor, load
1.24/1.53/1.44 before and after. Linking finished before timing. Child CPU/wall
ratios are 0.974–0.985; these short runs include child startup in the external
ratio, while the reported means time only the loop. No profiler was used.
Release tests use Fat LTO/one codegen unit with unwinding; the separate production
panic-abort build passes. Raw runs, hashes, environment and pre-measurement claim
are retained for this session in `/tmp/reify-observation-runs`. Reproduce:

```sh
cargo test --release -p reify-server --lib healing::tests::observations::benchmark_observation_queue_rotation -- --ignored --exact --nocapture
```

## Bounded recovery authority bookkeeping (2026-11-27)

Recovery now retains at most **256 active/cooling authorities**, in addition to
its existing 64 queued events and two jobs. Admission reserves a row before job
creation; completion changes that row to cooldown. Saturation does not evict an
active or unexpired cooling authority. Tests establish these ownership bounds;
they are not inferred from throughput or process RSS.

Five current-only Fat LTO release runs of
`healing::authority::tests::benchmark_authority_churn_at_capacity` measure:

| Run | Reserve/complete cycle mean, ns |
| --- | ---: |
| 1 | 1,626 |
| 2 | 1,647 |
| 3 | 1,679 |
| 4 | 1,633 |
| 5 | 1,692 |
| Median | 1,647 |
| Range | 1,626–1,692 |

Each child prefills 256 cooling authorities, checks one additional admission is
rejected, then completes 100,000 successful distinct-authority reserve/complete
cycles while checking occupancy stays exactly 256. All **500,000** timed cycles
succeed with zero errors; **five expected setup rejections** are separate. Timing
includes name formatting/allocation, hash lookup, expiry reclamation, insertion,
completion and assertions. It exercises new-authority reclamation at capacity,
rather than only the scan-free known-authority path.

The deterministic **model clock** advances 1 ns per iteration with a 256 ns
cooldown, expiring one entry per admission. This models the retained window and
avoids sleeping; it does **not** measure real recovery throughput, the production
30-second cooldown rate, or browser/tool response latency. Actual `now()` sampling,
Tokio scheduling, queued jobs, probing, synthesis, preparation, sockets, browsers
and network I/O are excluded. Full pipeline behavior is tested separately with
real worker futures and a held blocking pool. There is no before/after speedup
claim or arbitrary payload/process-byte guarantee.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor. Load was
1.51/2.01/1.72 before and 1.18/1.91/1.69 after measurement, with release linking
finished before timing. Child CPU/wall ratios are 0.9931–0.9948, consistent with
CPU-bound bookkeeping in this single-process fixture. No sampling/allocation
profiler was available, so no per-function cost or allocation count is inferred.
The test binary uses Fat LTO/one codegen unit with test unwinding; the separate
production panic-abort build also passes.

Raw runs, source/binary hashes, environment and the pre-measurement claim are
retained for this session in `/tmp/reify-recovery-runs`. The measurements above
survive that temporary directory. Reproduce:

```sh
cargo test --release -p reify-server --lib healing::authority::tests::benchmark_authority_churn_at_capacity -- --ignored --exact --nocapture
```

## Bounded generation residency and preparation (2026-11-27)

The default store now owns at most 1,024 installed generations and four admitted
preparation candidates, including queued/running blocking work and ready
candidates awaiting publication. Trusted preloads share those bounds. Warm reads
remain independent of admission; overload rejects new keys rather than evicting
live apps. Count guarantees come from the ownership implementation and tests,
not from RSS or a byte-size estimate.

Five alternating matched release comparisons against `77a1f60` measure the
following run means. All three before/after ranges overlap, so **no speed change
is established**. Median warm-list time is -69 ns (1.0%), mount-cycle time -255 ns
(1.7%), and warm-bootstrap time -162 ns (0.7%).

| Run | Warm list before, ns | Warm list after, ns | Mount cycle before, ns | Mount cycle after, ns |
| --- | ---: | ---: | ---: | ---: |
| 1 | 7,052 | 6,975 | 15,238 | 14,912 |
| 2 | 7,097 | 7,002 | 15,066 | 15,026 |
| 3 | 7,144 | 7,137 | 15,191 | 14,849 |
| 4 | 7,024 | 7,028 | 15,104 | 14,521 |
| 5 | 7,230 | 7,035 | 14,958 | 14,620 |
| Median | 7,097 | 7,028 | 15,104 | 14,849 |
| Range | 7,024–7,230 | 6,975–7,137 | 14,958–15,238 | 14,521–15,026 |

| Run | Warm bootstrap before, ns | Warm bootstrap after, ns | Full-store replacement, current only, ns |
| --- | ---: | ---: | ---: |
| 1 | 21,728 | 21,691 | 56,998 |
| 2 | 21,802 | 21,547 | 57,061 |
| 3 | 21,707 | 21,178 | 57,545 |
| 4 | 21,467 | 21,527 | 56,885 |
| 5 | 21,709 | 21,929 | 56,429 |
| Median | 21,709 | 21,547 | 56,998 |
| Range | 21,467–21,802 | 21,178–21,929 | 56,429–57,545 |

The warm-list and churn fixtures retain their earlier scopes: 200,000 complete
Axum bodies per child with first/last catalog checks, and 100,000 checked profile
mount/prepared-read/invalidate cycles per child. Across both sides, **2,000,000
HTTP listings** and **1,000,000 mount cycles** complete with zero errors. Churn
uses identical frozen source/flags; the listing's only harness change handles the
fallible preload result outside timing. Its timed driver is verified unchanged.
Both examples use matched server-only Fat LTO/one codegen unit/panic-abort graphs.
Churn RSS growth remains 8–12 KiB on both sides, a resident/allocator diagnostic.

The actual warm bootstrap comparison reuses
`benchmark_warm_bootstrap_under_cold_saturation`: each child holds 32 suspended
custom builds, checks one extra cold call is rejected before builder entry, and
times 10,000 successful cached MCP bootstraps. Every complete body is parsed and
checks ID, token, schema count, tool name and absence of errors. All **100,000**
timed responses succeed across both sides; ten expected setup rejections are
separate. Held builds finish outside timing. The prior executable was preserved
before rebuilding; the new harness only handles the preload result outside
timing. These Cargo release test binaries use Fat LTO with test unwinding.

The new `benchmark_full_store_replacement` fills the actual default **1,024-row**
store before timing, verifies one further key is rejected, then performs 10,000
successful same-key generation replacements plus prepared reads per run. Every
iteration checks the returned tool. All **50,000** operations succeed; five
expected setup rejections are separate. Median run mean is **56.998 µs**, range
**56.429–57.545 µs**, including input cloning, profile preparation, publication,
bounded expiry scanning and prepared lookup. This is a current-only measurement
at full occupancy, not a speedup claim or an extrapolation from one-row churn.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor. Load was
1.05/2.00/1.89 before measurement and 0.90/1.83/1.83 afterward, with release linking
finished before timing. Comparison child CPU/wall ratios are 0.9963–0.9975;
bootstrap 0.9900–0.9956; full-store 0.9952–0.9968. The single-process drivers are
CPU limited; no sampling/allocation profiler was available, so no per-function
cost is assigned. These workloads exclude sockets, browsers, WAN I/O, active
browser/CPU contention, custom detached work, and arbitrary-schema byte bounds.
Caller-held snapshots/receipts can retain older generations outside store counts.

The pre-measurement claim, source/binary hashes, matched build command, environment
and raw runs are retained for this session in `/tmp/reify-store-runs`. The complete
measurements above survive that temporary directory. Reproduce full occupancy:

```sh
cargo test --release -p reify-server --test store_capacity benchmark_full_store_replacement -- --ignored --exact --nocapture
```

## Bounded compilation admission (2026-11-27)

The server now admits at most 32 cold/fresh mount futures, including gate/build
waiters; warm cache hits bypass that quota. Built-in server/CLI synthesis retains
its two-slot build permit until the actual blocking worker finishes, including
after awaiter cancellation. These are ownership bounds established by tests and
implementation, not throughput or whole-process memory claims.

Five alternating matched release runs against `a55249f` give the following run
means. Both before/after ranges overlap, so these measurements do **not** establish
a speed improvement or regression. Median warm-list time is +105 ns (1.5%); median
mount-cycle time is -143 ns (0.9%).

| Run | Warm list before, ns | Warm list after, ns | Mount cycle before, ns | Mount cycle after, ns |
| --- | ---: | ---: | ---: | ---: |
| 1 | 6,946 | 7,051 | 15,083 | 15,172 |
| 2 | 7,017 | 7,044 | 14,215 | 15,038 |
| 3 | 7,051 | 7,078 | 15,210 | 15,043 |
| 4 | 6,945 | 7,002 | 15,186 | 15,057 |
| 5 | 6,854 | 7,111 | 15,239 | 14,998 |
| Median | 6,946 | 7,051 | 15,186 | 15,043 |
| Range | 6,854–7,051 | 7,002–7,111 | 14,215–15,239 | 14,998–15,172 |

The unchanged warm fixture collects all 200,000 complete Axum responses per run
and parses/checks the first and last. The identical frozen churn fixture checks
every profile mount/prepared-read/invalidate cycle, including final token
stability. Across both sides, **2,000,000 listings** and **1,000,000 mount cycles**
succeed with zero errors. Both use concurrency one and matched server-only Fat
LTO/one codegen unit/panic-abort dependency graphs. Churn RSS growth is 8–12 KiB on
both sides; this allocator/resident diagnostic supplies no new memory guarantee.

The new `benchmark_warm_bootstrap_under_cold_saturation` fixture holds 32 admitted
custom build futures, proves one additional cold call is rejected before builder
entry, then times 10,000 ordinary cached MCP bootstraps per run. Every timed body
is fully collected and parsed, and checks HTTP success, request ID, tool name,
schema count, stable mount token, and absence of tool errors. Five current-code
runs measure **22,795, 22,383, 21,544, 21,679, 22,046 ns** per request: median
**22.046 µs**, range **21.544–22.795 µs**. All **50,000** timed requests succeed;
the five expected setup rejections are counted separately. The 32 held builds per
run finish outside timing. This is logical admission saturation with suspended
fixture builders, not active browser/CPU contention or a before/after claim.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor. Load was
0.59/1.38/1.58 before comparison and 0.69/1.25/1.52 afterward. Comparison child
CPU/wall ratios are 0.9959–0.9974; pressure fixture ratios are 0.9948–0.9957. These
single-process drivers are CPU limited; no sampling/allocation profiler was
available and no per-function cost is inferred. Network I/O, sockets, browsers,
physical child reaping, custom detached tasks, store preparation bounds and
arbitrary schema bytes are excluded. The pressure timing additionally includes
JSON parsing and full per-response assertions.

Raw runs, executable/source hashes, environment and the pre-measurement claim are
retained for this session in `/tmp/reify-compilation-runs`. The measurements above
survive that temporary directory. Reproduce the current pressure fixture with:

```sh
cargo test --release -p reify-server --test compilation_admission benchmark_warm_bootstrap_under_cold_saturation -- --ignored --exact --nocapture
```

## Constant-size mount identity (2026-11-26)

Removing lifetime token maps trades a small measured CPU cost for constant-size
identity ownership. The actual warm `tools/list` route is **2.8% slower** in this
fixture: median run mean **6.795 → 6.982 µs** (+187 ns). Complete profile
mount/prepared-read/invalidate cycles are **5.6% slower**, **14.277 → 15.070 µs**.
The codec itself retains one 32-byte secret, independent of historical keys.

Five alternating runs per side, concurrency one, production Fat LTO/one codegen
unit/panic-abort builds, baseline `764657b`:

| Run | Warm list before, ns | Warm list after, ns | Mount cycle before, ns | Mount cycle after, ns | Churn RSS growth before/after, KiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 6,786 | 7,042 | 14,277 | 15,317 | 18,812 / 8 |
| 2 | 6,862 | 6,982 | 14,296 | 15,261 | 18,812 / 8 |
| 3 | 6,767 | 7,057 | 14,518 | 15,061 | 18,812 / 12 |
| 4 | 6,803 | 6,912 | 14,233 | 15,068 | 18,812 / 8 |
| 5 | 6,795 | 6,911 | 14,222 | 15,070 | 18,812 / 12 |
| Median | 6,795 | 6,982 | 14,277 | 15,070 | 18,812 / 8 |
| Range | 6,767–6,862 | 6,911–7,057 | 14,222–14,518 | 15,061–15,317 | 18,812 / 8–12 |

The warm fixture is the existing `examples/hot_paths.rs`: 200,000 complete Axum
responses per run, a synthesized 64-field tool and the root tool, including
request construction/parsing, mount resolution, serialization and full body
collection. It parses/checks the first and last responses. All **2,000,000** timed
responses succeed. The longer opaque token (36 → 89 bytes) is included in the real
request, so its parsing/wire cost is part of this comparison.

`examples/mount_churn.rs` warms the catalog once, then uses one server to compile
and install a profile for each goal, verify its fresh prepared tool, and invalidate
it. Every timed iteration checks a cache miss, expected tool and prepared result;
the final remount must return its original token. Only constant caller state is
retained. All **1,000,000** timed mount cycles succeed. Each process samples Linux
`VmRSS` after warmup and after 100,000 cycles. Those 18,812 versus 8–12 KiB deltas
are diagnostic resident growth, including allocator behavior; they are not heap
allocation counts, per-entry sizes, or proof of a whole-process memory cap. The
constant identity-owner bound comes from the codec's type/implementation/tests.

Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, `powersave` governor; load averaged
about 1.85/2.30/1.91 before and 1.26/2.06/1.86 after comparison. Child CPU/wall
ratios were 0.9968–0.9974: the single-process drivers, routing, serializers and
profile preparation are CPU limited. No sampling/allocation profiler was
available, so no per-function cost is inferred. Setup, sockets, browsers, WAN
I/O, simultaneous callers, and general arbitrary-schema memory use are excluded.
That identity increment left store residency and compilation admission for
separate work; current owner bounds are described in `STATE_DESIGN.md`.

The churn comparison uses identical frozen source and Rust flags against matched
server-only release dependency graphs; the committed example differs only in
formatting. The warm source is unchanged between builds. Binaries, source hashes,
CPU measurements, environment and raw runs are retained for this session in
`/tmp/reify-state-runs`; the measurements above survive that temporary directory.
Reproduce the current paths with:

```sh
cargo run --release -p reify-server --example hot_paths -- 200000
cargo run --release -p reify-server --example mount_churn -- 100000
```

## Prepared resource and prompt catalogs (2026-11-26)

The complete in-process listing routes are faster: median run-mean latency fell
from **18.425 to 14.740 µs** for resources (20.0% lower) and **26.182 to
18.175 µs** for prompts (30.6% lower). Five alternating runs per side, 10,000
requests per method per run, concurrency one; the ranges do not overlap. These
are means per run, not individual-request latency percentiles.

| Run | Resources before, ns | Resources after, ns | Prompts before, ns | Prompts after, ns |
| --- | ---: | ---: | ---: | ---: |
| 1 | 18,365 | 14,762 | 25,726 | 18,343 |
| 2 | 18,641 | 14,658 | 26,338 | 18,181 |
| 3 | 18,425 | 14,771 | 26,376 | 17,824 |
| 4 | 18,627 | 14,740 | 26,042 | 18,175 |
| 5 | 18,380 | 14,599 | 26,182 | 17,994 |
| Median | 18,425 | 14,740 | 26,182 | 18,175 |
| Range | 18,365–18,641 | 14,599–14,771 | 25,726–26,376 | 17,824–18,343 |

The before source is `3699f17` with the same strengthened benchmark harness on
both sides. Each of the **200,000** timed responses is fully collected and parsed,
and checks HTTP success, the request ID, the expected two resources or three
prompts, and absence of errors. Timing includes request construction, protocol and
mount validation, routing, serialization, complete body collection and parsing.
Server construction, mount compilation and catalog preparation are outside the
timed region. There are no sockets, upstream calls, browsers or extraction work.
This does not establish Internet latency, concurrent throughput or a whole-tool
speedup. JSON/SSE shape equivalence is tested separately against the owned models.

Linux x86-64, Rust 1.99.1, Fat LTO, one codegen unit, 16 exposed CPUs, governor
`powersave`; load average was approximately 1.0/1.7/1.6 during the comparison.
A separate process-usage diagnostic consumed 0.447 seconds CPU in 0.449 seconds
wall time, with no major faults or block I/O: this fixture is limited by CPU work
in the driver, router, serializers and parser sharing one process. No sampling or
allocation profiler was available; no per-function cost or allocation count is
inferred. The change removes definition clones and intermediate response JSON
trees by inspection, while request parsing and response parsing remain.

The tradeoff is two compact JSON arrays retained alongside the catalog's routing
models, prepared once outside the store lock for each immutable generation.
Catalog bytes contain public definitions; request IDs, remaining TTL, private
visibility and server metadata remain per request. Replacement and invalidation
use the existing generation lifetime rather than a separate global byte cache.

```sh
cargo test -p reify-server --release --test exports
cargo test -p reify-server --release --test exports benchmark_prepared_export_lists -- --ignored --exact --nocapture
```

For a baseline reconstruction, use `3699f17` with this revision's
`crates/reify-server/tests/exports.rs` harness. The compared executables, raw run
logs, hashes and environment record are retained for this session at
`/tmp/reify-export-lists-{before,after}` and `/tmp/reify-export-runs`; these paths
are temporary, whereas all five measurements are recorded above.

## Native HTTP/2 and HTTP/3 transport (2026-11-26)

Feature 6, Linux x86-64, Rust/Cargo 1.99.1, 16 exposed CPUs, Fat LTO release.
Five independent local TLS fixture runs; the table gives the median of each
run's latency percentile and its observed range. No protocol winner or WAN
speedup is inferred: H2 uses direct loopback TCP, whereas H3 includes a two-socket
UDP relay used by the protocol-proof fixtures. The initial observed load average
was 3.99/1.84/1.32 while release linking was active; unrelated linking could use
one CPU during these repeats. Scheduling and local protocol/serialization work
dominate this tiny response workload.

| Fixture | Requests per run | Median P50 (range), µs | Median P95 (range), µs |
| --- | ---: | ---: | ---: |
| Warm H2 | 100 | 24 (24–25) | 32 (30–88) |
| Warm H3 | 100 | 34 (33–35) | 47 (44–51) |
| H3 redial, early disabled | 20 | 747 (741–752) | 819 (784–1,005) |
| H3 redial, anonymous early eligible | 20 | 653 (646–656) | 699 (684–714) |

Each warm-protocol run reports one server-observed connection for that protocol;
separate barrier fixtures prove simultaneous streams. All calls consume and
check the full two-byte response and observed protocol. There are no response
caches or mocks in this transport fixture. Warm-call timings include request
construction, public transport execution, protocol work, and full-body checking.
Redial per-call latency excludes closing the previous connection and synchronizing
on an available TLS ticket/settings snapshot; whole-loop elapsed time includes
that setup. Every early-eligible run reports **20/20 accepted resumptions**, and
every disabled run reports **0/20 early attempts**. All five runs have zero errors.
The separate held-server-packet test proves that an application request can be
decoded before the handshake completes; an accepted-resumption counter alone is
not packet-timing evidence.

This measures the shared HTTP engine with an in-process TLS peer. It excludes MCP
routing, schema rendering, HTML extraction, server admission delays, browser work,
DNS on these IP-address fixtures, Internet latency and packet loss. It does not
establish unrestricted throughput, a whole-tool SLA, or a production speedup.

```sh
cargo test -p reify-transport --lib --release
cargo test -p reify-transport --lib --release tests::benchmark_transport_pool_and_resumption -- --ignored --exact --nocapture
```

The combined post-transport gate also reran every earlier roadmap fixture with
zero errors: warmed cache lookup batch-mean P50 **222.9 ns**, four-field form
encoding **379 ns** mean, six-page/four-worker crawl **3,155 µs**, resource/prompt
list routes **18,114/25,511 ns** mean, and synthetic origin admission **182 ns**
mean. The uncached rate-enforcement fixture observed all **100 upstream calls**
in **9,003 ms**, P50 **99,606 µs**, P95 **100,678 µs**, at 10/s with burst 10.
These are single-run checkpoints with the individual scopes described below,
not comparisons or new service-level guarantees.

## Local capacity boundary checkpoint (2026-11-26)

After distinguishing local capacity rejection from upstream failure, both
resilience release fixtures pass: **206 ns mean** for 100,000 synthetic healthy
admissions, and **100 real upstream calls**, zero errors, **9,003 ms** elapsed,
P50 **99,658 µs**, P95 **100,646 µs** at 10/s with burst 10. Their scopes remain
the ones below; neither fixture measures capacity-rejection latency. The actual
pending-body saturation regression passes in debug and Fat LTO release and
supplies the correctness evidence for this change.

These are single-run checkpoints, not a speedup comparison. Linux x86-64,
Rust 1.99.1, 16 exposed CPUs; the observed governor was `powersave` and load
average 1.84/2.27/1.99 while the HTTP fixture was linking.

## Upstream resilience (2026-11-26)

Feature 5, Linux x86-64, Rust/Cargo 1.99.1, Fat LTO release, 16 exposed CPUs;
observed load average before this run was approximately 1.2–1.6. These are
single-run fixture measurements and make no before/after speedup claim.

- **192 ns mean**, 100,000 successful origin admissions in the CPU fixture.
  Includes URL-origin materialization, hashing, bounded registry lookup, Arc and
  mutex operations, bucket refill/admission, circuit inspection, and healthy
  completion. The origin is installed before timing. A synthetic monotonic clock
  advances 100 ms per operation so the configured bucket has capacity. Async
  queue permits, actual waiting, network, and response rendering are excluded.
- **100 real upstream calls, zero errors, 9,002 ms elapsed** in the uncached HTTP
  fixture, using one origin at 10 requests/second with burst 10. P50 per-call time
  was **100,307 µs**, P95 **100,510 µs**. The initial burst explains why 100 calls
  finish in roughly nine seconds. Admission waiting intentionally dominates this
  workload. Each timed call uses the public one-shot proxy API, validates a tool,
  sends real loopback HTTP, and consumes/checks the complete body; it excludes the
  MCP envelope and browser startup. A custom request header disables response-cache
  admission, and an independent upstream counter confirms all 100 calls occurred.

The CPU fixture is not whole-invocation latency or unrestricted throughput. The
HTTP fixture demonstrates rate enforcement; it is not a comparison with an
unlimited client, a WAN latency measurement, or a retry-storm throughput benchmark.

```sh
cargo test -p reify-server --release --lib resilience::tests::benchmark_origin_admission -- --ignored --exact --nocapture
cargo test -p reify-server --release --test resilience benchmark_rate_enforcement -- --ignored --exact --nocapture
```

## MCP resource and prompt lists (2026-11-26)

Feature 4 Fat LTO fixture, 10,000 successful requests per method, one mount with
two resources and three prompts: `resources/list` **17,302 ns** mean;
`prompts/list` **24,869 ns** mean. This includes constructing each request,
in-process Axum routing, protocol/mount validation, serialization, collection,
and parsing the complete result. It excludes sockets, upstream I/O, and browsers.
These are single-run averages, not production latency percentiles or a comparison
against an earlier implementation. Results contain the expected catalogs with
zero errors. That historical checkpoint serialized owned exporter models. The
prepared-catalog comparison above records the subsequent borrowed implementation.

```sh
cargo test -p reify-server --release --test exports benchmark_prepared_export_lists -- --ignored --exact --nocapture
```

The audit now covers seven crates. Repeated work moves to compilation or cache
installation while protocol validation, credential scope, resource bounds, and
process cleanup remain enforced.

## Changes

| Area | Optimization |
| --- | --- |
| Core | Borrow canonical hosts for BLAKE3 input; normalize ASCII goals in one buffer; compare MIME types without lowercase copies; consume tool arguments and results. Normalize already parsed URLs without reparsing. Unicode normalization and key preimages remain compatible. |
| CDP | Serialize commands from borrowed fields without an intermediate JSON tree. Deserialize directly into typed envelopes. The probe borrows method/session strings and raw parameters when skipping unused events; general CDP clients retain the full event stream. Prune canceled commands when the bounded pending table fills instead of scanning on every command. |
| Capture | Reject static resource types before URL parsing. Move request IDs, methods, header keys/values, cookie arrays, and raw GraphQL text out of events. Parse plain response JSON directly from existing strings. |
| Process lifecycle | Run discovery and process spawning off the async executor; reuse the stderr buffer; concurrently enable independent CDP domains before navigation. Retain isolated profiles/process groups and TERM/KILL/reap behavior. |
| Synthesis | Accumulate object-field observations in one pass; move schema nodes into parent objects; tokenize deduplicated borrowed JSON field names; cache ranking tie keys; avoid concatenating entire payloads into frame-sort keys; tokenize via a character iterator. |
| Cache | Share immutable snapshots. Prepare validators, ordered query mappings, header mirrors, credential headers, and compact tool-definition JSON before acquiring the write lock. Drop retired validator/schema graphs after unlocking. Use direct mount-token lookup and avoid gate-table scans for existing gates. |
| MCP responses | Serialize borrowed list/bootstrap envelopes and cached `RawValue` definitions. Eliminate repeated schema validation and schema-tree construction/copies. Consume invocation arguments and response text where ownership permits. |
| Upstream HTTP | Retain the pooled Reqwest client. Use prepared validation/headers and borrow JSON bodies through serialization. Reserve bounded Content-Length capacity; transfer valid UTF-8 response buffers into strings. Preserve redirect, retry, and credential policies. |
| Bridge | Prepare configured credentials at insertion and share exact-host header snapshots. Copy only stored headers not overridden by a request. Release retired session bundles after unlocking. Retain pooling and bounded reads. |
| CLI | Stream borrowed probe diagnostics through a 64 KiB stdout buffer. Avoid a second capture JSON tree and whole pretty-printed string; move gateway results out of envelopes. Preserve broken-pipe handling and diagnostic auth exclusions. |

`ServerStore::prepared` ties derived data to the exact `Arc<CachedApp>` generation.
Healing installs complete replacements; running calls finish against their
original snapshots. Invalidations/newer writes still prevent stale healers from
resurrecting old state. Prepared renderers never retain invocation arguments.

Preparation retains validators/plans and one compact JSON copy per definition in
exchange for eliminating repeated compilation and transient trees. Old generations
live only while readers hold snapshots. The store uses short Tokio locks, not a
lock-free algorithm. Public owned lookup and one-shot rendering APIs remain;
server hot paths use prepared shared data.

That optimization did not add browser pooling, speculative mutation retries,
shortened observation windows, unbounded buffers, or unmeasured HTTP pool tuning.
Expiry pruning still scans cache entries during insertion. The later stateless
identity increment removes lifetime token maps. Bounded mount admission is also
implemented; store residency/preparation remain separate work in `STATE_DESIGN.md`.

## Release measurement

[`hot_paths.rs`](crates/reify-server/examples/hot_paths.rs) issues requests through
the actual in-process Axum router. It includes request construction, parsing,
routing, mount lookup, response construction/serialization, and collecting the
complete response body. The fixture uses a real synthesized POST tool with 64
nested body fields plus the root meta-tool, at concurrency one. Compilation,
insertion, and the first request are excluded. There are no sockets, browser
startup, upstream I/O, or retries in this fixture.

Linux x86-64, Rust/Cargo 1.99.1, optimized release builds, five alternating runs
per side, 5,000 timed requests per run:

| Run | Before, ns/request | After, ns/request |
| --- | ---: | ---: |
| 1 | 250771 | 4153 |
| 2 | 296588 | 6090 |
| 3 | 363096 | 6077 |
| 4 | 342278 | 5374 |
| 5 | 361259 | 5899 |
| Median of run averages | 342278 | 5899 |

The scoped warm route is faster: **342.3 µs → 5.9 µs**, about 58×. Ranges are
250.8–363.1 µs before and 4.2–6.1 µs after. These are run averages, not latency
percentiles. The host exposed 16 CPUs with load averages near 2.2 before comparison;
alternating runs reduce shared-host noise. Every request returned success. The
first/last responses were parsed and checked for both tools and all 64 body fields.
Definition JSON was byte-identical across builds (11,528 bytes). All 50,000 timed
requests completed with zero errors.

A separate diagnostic scope measured baseline definition validation,
materialization, and serialization at 111.8 µs/request, approximately 45% of that
diagnostic run's 250.9 µs route time before the handler's additional tree copies.
The optimized route eliminates that work and those copies; it primarily parses
the small request and writes cached bytes. No CPU sampling profiler was available;
the component timing is supporting evidence, not an allocation-count measurement.

The result establishes a sub-millisecond CPU path for this fixture, not production
network latency, concurrent throughput, or a live-site capture speedup. Browser
startup, page behavior, and upstream round trips still require live measurement.

Reproduce the current side:

```sh
cargo run --release -p reify-server --example hot_paths -- 5000
REIFY_PROFILE=1 cargo run --release -p reify-server --example hot_paths -- 1000
```

`REIFY_DEFINITION_OUT=/path/to/tools.json` saves canonical definitions outside the
timed region for cross-build comparison. Session baseline sources and executables
were retained at `/tmp/reify-performance-baseline` and
`/tmp/reify-hot-paths-{before,after}`; `/tmp` is not permanent project storage.

## Correctness

Nine new regression tests cover owned wire projections/metadata, Unicode goal
normalization, prepared rendering and borrowing, filtered CDP parsing (escaped
strings and explicit null replies), captured payload ownership, cache replacement,
validation before dispatch, and exact-host bridge snapshots. Existing expiry,
generation-race, concurrent-miss, healing-failure, and reaping tests remain.
See [VALIDATION.md](VALIDATION.md) for final commands and the six TCP tests blocked
by this environment. The benchmark does not replace those integration tests.

## HTTP response cache benchmark (2026-11-26)

The concurrent TinyLFU cache lookup benchmark uses a precomputed URL key, a
4 KiB immutable body, one million lookups after 10,000 warmup iterations, and
25 timing batches. It includes concurrent-cache lookup, Arc/Bytes cloning,
and freshness calculation. A Fat LTO release run measured a median batch mean
of 222.8 ns and a 96th-percentile batch mean of 223.8 ns, with zero lookup errors.
These are batch statistics, not individual request percentiles.

This is an isolated single-thread benchmark on the current execution host. It
excludes tool validation/rendering, allocations for HTTP request construction,
response serialization, HTML extraction, executor scheduling, and network time.
It establishes sub-microsecond retrieval for this fixture, not a universal
end-to-end latency guarantee or a contention/tail-latency bound.

Reproduce the final implementation and record host-local output with:

```sh
scripts/verify-roadmap.sh
```

## Mutation form serialization (2026-11-26)

A Fat LTO release microbenchmark measured **410 ns mean** to serialize four
URL-encoded fields (including repeated tags and a Unicode message), over 100,000
iterations with zero errors. This measures only deterministic form serialization,
including allocation; it excludes schema preparation, rendering, and networking.

```sh
cargo test -p reify-core --lib --release domain::body::tests::benchmark_form_encoding -- --ignored --nocapture
```

## Parallel document crawl fixture (2026-11-26)

A Fat LTO release run fetched a landing page plus five additional loopback HTML
pages in **2,553 microseconds**, with four simultaneous workers, depth two, and
zero errors. A barrier requires all four first-level requests to be active before
they can complete, so the test also verifies parallel scheduling. The measure
includes HTTP discovery and HTML parsing; it excludes browser startup. This is a
single local fixture measurement, not production-site or tail-latency evidence.

```sh
cargo test -p reify-probe --release --test deep_crawl crawls_four_sections_in_parallel_and_follows_one_more_level -- --exact --nocapture
```

## Fallible schema compilation (2026-11-27)

The hardening slice replaces asserted schema partitions with typed borrowed
partitions and propagates constructor errors. The checked
`schema_hardening` example compares direct induction with a complete in-process
`SynthEngine::synthesize` call. Twelve observed request bodies contain 24,339
encoded bytes, sixteen fields each, nested objects, mixed arrays, dates, and
nullable values. They compile into one real POST tool.

Baseline `f04ba01` and the hardened implementation used the same fixture source
and independent Cargo target directories. Both were optimized release builds
with the workspace's Fat LTO settings and no profile overrides. Five alternating
runs per revision each performed 1,000 operations per scope, at concurrency one,
after all builds completed. On Linux x86-64, Rust/Cargo 1.99.1, the host exposed
16 logical CPUs, used the `powersave` governor, and had one-minute load averages
of 2.05 before and 2.26 after the comparison. Shared-host scheduling and frequency
changes remain measurement limits.

| Scope | Baseline median mean, µs | Hardened median mean, µs | Baseline range, µs | Hardened range, µs |
| --- | ---: | ---: | ---: | ---: |
| Direct schema induction | 218.015 | 172.561 | 216.852–218.503 | 170.878–178.176 |
| Complete synthesis call | 557.709 | 512.049 | 549.423–565.897 | 505.903–524.888 |

These are medians and ranges of five run averages, not request latency
percentiles. Induction used 20.8% less time and complete synthesis used 8.2%
less time on this fixture. The approximately 45 µs reduction in the helper is
consistent with the approximately 46 µs reduction in its enclosing call.
No browser, network request, MCP mount, or MCP dispatch is included.

All 10,000 induction outputs and 10,000 synthesis outputs across both revisions
matched their warmed references, with zero errors. Before timing, the inferred
schema also accepted every observation under format validation. Equality,
initial validation, output destruction, and reporting are outside the timed
regions. Both revisions produced the same BLAKE3 schema digest
`7b4b1599e8ddb4afdeb5fa47bacf6ee5a38f4abbdde436dd2562d27271a3cbb5`
and tool digest
`dc6492aa703c989eea559509985b999c49d016f18ace9f7db52013283f321264`.

A separate Callgrind 3.25.1 run of 100 iterations recorded 583,936,316
instructions for the final fixture process, including warmup, validation,
equality checks, teardown, and both scopes. Its remaining work includes schema
inference, endpoint field enumeration, date parsing, allocation, serialization,
and the fixture's own validation. Instruction counts are diagnostic evidence,
not wall-clock latency or allocation counts. Profiling exposed unnecessary
serialization of owned schema subtrees during development; the final code moves
those subtrees directly into the result.

Reproduce the current side:

```sh
cargo run --release -p reify-synth --example schema_hardening -- 1000
```

For a revision comparison, follow the isolation and output checks in
[HARDENING.md](HARDENING.md). The local comparison JSON and final profile were
retained outside the repository at `/tmp/reify-iteration8-benchmark-final.json`
and `/tmp/reify-iteration8-final-callgrind.out`; these temporary artifacts are
not permanent project storage. The timed executable SHA-256 values were
`e1b8d7d1e0084dddc687b0817b0093afea9af4e3247171354f21a6b1707e66e4`
(baseline) and
`7d8ca16daf972380d1403c326adf8532211445c64ea3409b85bd12ff29bcd44f`
(hardened).
