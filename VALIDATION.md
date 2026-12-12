# Release 0.2.10 verification, December 12, 2026

The [release verification report](docs/verification/release-0.2.10/README.md)
and [receipt](docs/verification/release-0.2.10/verification.json) cover the
integrated source through `a5a6632a`. The locked offline workspace suite passed
1,331 tests with zero failures and 35 opt-in tests ignored. Workspace all-target
Clippy with warnings denied, formatting, production panic guards, 29 distribution
tests, 26 evaluator tests and 29 client-verifier tests passed.

The separately invoked Chromium correctness lane passed nine of nine selections,
and five additional hydration, credential and tenant selections passed. Source,
browser and executable hashes matched. The runner removed its owned temporary
root after confirming no browser process referenced it. Runner cleanup is
recorded separately from each fixture's own cleanup assertions.

Claude Code 2.1.319, OpenCode 2.2.7 native tools and manually configured Codex
CLI 0.172.0 completed bootstrap, useful dispatch and a correlated controlled
error with deterministic local providers. They passed on both the integrated
debug binary and optimized production binary. Disposable configuration was
removed and gateways and fixture workers exited. OpenCode default Code Mode,
Cursor, Windsurf and Claude Desktop runtime compatibility remains unverified.

The signed-profile release sequence passed 32 Rust tests and independent OpenSSL
verification, real CLI pull, idempotence, tamper refusal and offline loading.
Native binding verification passed 29 Rust tests, both 16-test installed Python
runs and 15 installed Node tests, including declaration and TypeScript checks.
The optimized CLI release smoke and both selected frozen npm tasks passed.
The frozen Algolia task remains a failure; the historical 19/21 public-site score
is unchanged. All 57 published performance evidence digests still match.

The optimized local CLI reports `reify 0.2.10` and has SHA-256
`25e879088957c67739ade261b42df21a6d61c7591e801c35d42c61970fc05d36`.
Each gate retained exact commands, hashes and logs under
`target/reify-evidence/release-0.2.10/`, with source fingerprints unchanged.
Cargo phases used two jobs and the shared resource lock. Hosted native archives,
container checks and publication are recorded by the CI and release workflows.

# Workspace verification, December 11, 2026

The [runtime verification receipt](docs/performance/evidence/measured-runtime-2026-12-11/final-verification.json)
records 1,319 workspace tests passed, zero failures, and 34 ignored opt-in tests.
Workspace all-target Clippy with warnings denied and formatting passed. Source
fingerprints remained unchanged during each gate. The commands used locked
offline dependencies and two build jobs.

The ignored public-network and general browser suites were not executed by the
workspace run. The [runtime measurement](docs/performance/measured-runtime-2026-12-11.md)
separately exercised real loopback gateways and Chromium discovery, completing
32,000 scored useful calls and a separate 2,000-call paced investigation with
zero errors. Runner, distribution, evaluator, panic-guard and exact sanitizer
checks are recorded separately in the report and receipt. These results do not
establish production performance or execute every opt-in suite.

The dated verification records below describe earlier revisions and environments.
Their original test counts and restrictions remain historical.

# Pending TCP establishment verification (2026-11-27)

`cargo test --workspace --offline`: **418 passed**, zero failures, seventeen
opt-in benchmarks ignored. Every preceding case remains; fourteen normal
regressions were added. Workspace all-target Clippy with `-D warnings` passes.
All **100 normal transport tests** pass under Fat LTO; five opt-in benchmarks
remain ignored. The copied executable's 105-entry test inventory contains every
one of the 91 previous entries plus exactly fourteen new TCP entries, guarding
against stale artifacts from shared build directories.

The baseline public rooted H1 probe finishes all three checked bodies and drops
the entire Client before positively observing the spare TLS connector complete.
It sends no extra HTTP request. The cold-cancellation control reaches EOF. The
new real-socket regression additionally forces origin eviction and verifies the
old weak reference expires while the separately owned connector retains its
physical slot. A distinct case preserves its finite background connect timeout.

Isolated lifecycle cases prove no readiness reservation or rejected submission,
concurrent clone admission, unpolled and canceled capture ownership, destruction
before permit release on both retained Ready outcomes, runtime shutdown, typed
causes and a bounded source depth. Sixteen independently configured real clients
share two held TLS slots: fourteen fail immediately with the exact capacity
variant; cancellation plus EOF restores the two admitted slots. Warm public H1,
raw RequestBuilder and H2 remain usable under a full gate, with exact peer
connection/request counts. TLS failures retain their old error classification;
DNS/cyclic-source and native H3/credential/mutation/replay regressions still pass.
Short caller and connector budgets both close a held cold socket; Reqwest and
outer exchange timers may race to either preexisting error form.

The private semaphore is injected only through the same client factory used by
production. Tests do not reset the singleton or maintain shadow accounting.
Async fixture owners hold their JoinSets and abort children on failure. Local
source review found no remaining production issue; it is not an independent or
cross-family review. The process quota applies to pending establishment groups,
not every live socket, protocol driver or byte of memory. Background DNS retains
its separate admission. See TRANSPORT_DESIGN.md for exact boundaries.

The separate production Fat LTO/panic-abort workspace build and CLI help pass.
The final matched baseline/current benchmark builds use isolated targets and
identical example source. Five paired runs complete **2,200 checked calls**,
**4,400 body bytes**, **200 connections** and **zero errors**. The unreported
resource control and debug preflight each complete another 220 checks, excluded
from that aggregate. All four timing scopes have overlapping run-p50 ranges;
with no causal stage profile, the latency verdict is inconclusive. Exact
scope, current/baseline distributions and limits are in PERFORMANCE.md.

Source, baseline archive and copied executable SHA-256 inventories match before
and after measurement. Feature markers distinguish baseline/current binaries;
the production binary contains the new gate. Formatting, shell syntax and diff
checks pass. No new production unwrap/expect/panic site or unsafe code is added.
The work is committed separately, with no push performed. Synthesis, review,
gates, inventories and raw measurements remain in `/tmp/reify-tcp-ownership`.

# Native IPv6 identity verification (2026-11-27)

`cargo test --workspace`: **404 passed**, zero failures, seventeen opt-in
benchmarks ignored. All 399 preceding cases remain; five normal cases were
added. Warning-denied workspace all-target Clippy passes. All **86** normal
transport tests pass under Fat LTO, with five opt-in fixtures ignored. Exact
executable inventory is checked before copying the final artifact. The separate
production Fat LTO/panic-abort workspace build and CLI help pass.

A trusted public-client IPv6 regression first fails on `97e0dff`: bootstrap H2
works, but the advertised native call returns H2 where H3 is required. With zero
DNS admission, serialized URL brackets prevent the old literal path. The small
borrowed transport-host correction now selects and reuses H3, preserving the
original `[::1]:port` authority through both protocols. A trusted wrong-IP SAN
reaches the native handshake and fails closed with zero application calls or
TCP replay. IPv6 origin tickets resume with accepted anonymous early data.
Portable cases cover IPv6, mapped IPv6, IPv4, DNS/IDNA, TLS-name kind, missing or
malformed hosts, and unchanged URL/origin serialization.

Static review found no production issue and identified a Windows fixture skip
omission. A platform-aware pure classifier now covers known Winsock/Linux/BSD
address-family codes and typed unavailable errors, while unrelated permission,
port and Other failures remain failures. The classifier is tested on this Linux
host; no Windows/BSD execution is claimed. All IPv6 socket cases and the opt-in
benchmark actually run here. Their public TCP/UDP legs are IPv6; the existing
relay's internal server leg remains IPv4, so this is not an IPv6-only deployment
claim. Only the available model family reviewed the implementation.

Final source/driver hashes were frozen before gates. Five final IPv6 children
complete 200 checked server calls with DNS capacity zero; five interleaved
existing warm children add 1,215. Total **1,415 checked calls, 1,350 timed + 65
controls, all 150 eligible anonymous early redials accepted, none under Disabled,
zero errors**. The standalone debug preflight is excluded from measured results.
The IPv6 median run p50 values are 1720.466µs cold, 140.063µs immediate reuse,
710.969µs early redial. These are current-only scopes, not a speedup claim;
`PERFORMANCE.md` records boundaries, sample-size limits and fixture differences.

Source and artifact hashes match afterward. Formatting, shell syntax, diff and
AST checks pass: zero production unwraps, 32 existing expects and one existing
unreachable invariant, with no new production panic sites. Nothing is pushed.

# Physical DNS ownership verification (2026-11-27)

`cargo test --workspace`: **399 passed**, no failures, sixteen opt-in benchmarks
ignored. All 380 preceding cases remain; nineteen normal cases were added.
Workspace all-target Clippy with warnings denied passes. The final Rust/Cargo
sources and benchmark driver were frozen before those gates. AST inspection
still finds zero production unwraps, 32 existing expects and one existing
unreachable invariant; no production panic sites were added.

Controlled blocking-worker fixtures prove canceled queued inputs stay charged
until actual destruction, queued aborts skip the backend, running canceled work
keeps its slot, and runtime shutdown cannot replenish another runtime's capacity.
Unpolled completed join results, delivered answers and exhausted but retained
iterators retain admission. I/O failure and test-only backend unwinding release
it. Literal/unpolled paths need no runtime; malformed hostnames return errors.
Independent default clients share the authority while connection state stays
separate. Sixteen simultaneous isolated clients admit exactly two held lookups
and reject fourteen with typed capacity; aborting their callers still leaves the
two physical jobs charged until completion.

Real trusted TLS/TCP/UDP fixtures cover shared hostname resolution through origin
TCP, native QUIC and raw RequestBuilder clients, explicit ports, wrong-hostname
certificate rejection, and unchanged system-failure suppression. Actual Reqwest
cause chains preserve typed local capacity; text-only lookalikes and cyclic error
sources cannot fool or hang classification. Full DNS admission still permits
warm H2 service without new native suppression, then H3 recovery after release.
A held native lookup outlives its opportunity deadline without releasing its
physical slot or dispatching an application request.

All **81** normal transport cases pass under Fat LTO, with four opt-in fixtures
ignored. The first attempted release comparison exposed a validation error:
sharing one target directory across detached worktrees let Cargo reuse the
baseline test binary for the current invocation. Its 62-test count was caught
before timing. The incorrect log was retained, transport release outputs were
cleaned, and current was rebuilt. Exact executable inventories now assert
baseline 62+3 versus current 81+4, including all nineteen new normal DNS cases;
source hashes alone are not treated as binary identity evidence. Future detached
comparisons must isolate build directories or explicitly clean the package and
check inventories before copying final artifacts.

Static implementation review found no concrete production issue and caught two
fixture defects, both corrected: cleanup ordering on an assertion failure and an
arbitrary local-port assumption. Only one model family reviewed the designs.
The rebuilt production Fat LTO/panic-abort workspace and CLI help pass.
Final source and executable hashes match after all measurements. Five alternating
public-path comparisons complete 1,200 checked server calls; five current-only
warm/resumption runs add 1,215, accepting all 100 eligible early redials and zero
under Disabled. Total 2,415 successful server calls, 2,200 timed + 215 controls.
Five admission runs complete 2,500 real system lookups/5,000 consumed addresses,
40 held canceled backend jobs that physically drain, and 500,000 expected local
rejections, with zero unexpected errors. Median rejection batch mean is 61ns;
cold-hostname median run p50 increases 0.428ms in the matched fixture. These
measurements have distinct scopes; `PERFORMANCE.md` records costs and limits.
Formatting, shell syntax, diff, exact benchmark-harness equivalence, AST and
source/artifact checks pass. Nothing is pushed remotely.

# Bounded QUIC multi-address verification (2026-11-27)

`cargo test --workspace`: **380 passed**, no failures, fourteen opt-in benchmarks
ignored. All 349 preceding cases remain; 31 normal tests were added. Workspace
all-target Clippy with warnings denied passes. Source hashes were frozen before
the final workspace, Clippy and release/production pipeline. The Rust AST audit
still finds zero production unwraps, 32 existing expects and one existing
unreachable invariant; no production panic sites were added.

The unchanged `3cf5040` public client first reproduces the defect: IPv6-first
localhost points to a bound silent UDP socket, trusted IPv4 QUIC is live, but the
call returns H2 after its QUIC opportunity expires. Portable normal regressions
use two actual IPv4 destinations through the production selector instead of
assuming DNS order or IPv6 support. Both cold Anonymous/no-ticket and Disabled
policies select the live backup and dispatch exactly one H3 request. Tests cover
healthy first routes, interleaving, duplicate/unsupported addresses, retention and
scan bounds, short/expired/shared deadlines, actual start spacing after delayed
polling and across early rejection, fatal TLS with another live candidate, and
no ambiguous replay. Ready-result tie/fatal reduction also has focused tests.

Actual socket fixtures hold pending connections, refuse concurrent starts at a
small configured test cap, retain canceled entries through Quinn draining, wait
on endpoint idle events, and then reuse admission. Repeated cancellation and
both real families (when IPv6 is available) share the same authoritative gate.
Local saturation spends no ticket, preserves expired suppression history,
falls back to H2 without a new upstream suppression interval, and later recovers
H3. A full gate preserves an existing reusable session and a viable owned
primary. Cancellation during critical-stream setup, early acceptance and the
later SETTINGS wait closes the right owner. Remote close code `0x100` proves
Session cleanup after Fresh disarms; unrelated pooled streams remain usable.

Read-only implementation review found a ticket-eviction bug in the initial
attempt: an unselected handshake could replace usable origin tickets with ones
whose SETTINGS would never be known. A real two-handshake regression first fails
with NotAttempted versus Accepted. Each store now stages at most two new tickets;
only the confirmed compatible winner publishes after its own SETTINGS are known.
The fixed regression resumes with accepted early data, and a weak-observer test
checks the cache graph cannot retain the store/vault. The real held-handshake
early-delivery, rejected-once, HTTP 425, incompatible SETTINGS and protected-call
fixtures remain passing. Focused follow-up review found no further concrete
race, ownership or deadlock issue; only one model family was available.

The first broad run exposed an old test-fixture TCP/UDP ephemeral-port collision.
The fixture now reserves both protocols before other endpoints and retries only
AddrInUse setup collisions, bounded to 64 tries. This same fixture correction
and exact public benchmark harness are applied to the detached baseline. The
failed fixture run and ticket regression are retained rather than counted as
successful gates or measurements.

All **62** normal transport cases pass under Fat LTO, with two opt-in fixtures
ignored. The separate production Fat LTO/panic-abort workspace build and CLI
help pass, without profile overrides. Formatting, shell syntax, diff, source and
artifact hash checks pass. Frozen current and baseline test executables are
copied outside the shared target directory before timing; no linking occurs
during samples.

Five alternating comparisons complete **800** checked server calls: 400 timed
requests and 400 controls, split equally between production baseline and current
code. Each side includes 150 blackholed-primary calls and 50 healthy calls;
every fixed blackhole call returns H3, while baseline returns H2. Five current
warm runs add exactly **1,215** calls (1,200 timed plus 15 controls), with all
100 eligible early redials accepted and none under Disabled. Total **2,015**
server calls, zero errors. Source and artifact hashes match afterward. Timings,
healthy-range overlap, protocol differences and scope are in `PERFORMANCE.md`;
this is not a general H3 or internet speed claim.


# Transport deadline composition verification (2026-11-27)

`cargo test --workspace`: **349 passed**, no failures, thirteen opt-in benchmarks
ignored; all 343 preceding cases remain. Workspace/all-target Clippy with warnings
denied passes. Six new tests cover expired callers before admission, a real
successful loopback request with maximum configured/connection/request timeouts,
pending-body caller deadlines, tighter configured/request caps, zero request
timeouts and explicit zero builder errors. No production panic sites are added;
the AST audit remains zero `unwrap()` and 32 pre-existing `expect` calls.

Before the fix, three new regression scenarios panic while adding
`Duration::MAX` to an `Instant`, including an already-expired caller. Execution
now uses checked composition at the existing request/deadline boundary. Tests
exercise the actual public builder and request API, not private configuration
mutation or an isolated arithmetic helper. Oversized positive durations remain
compatible; the finite caller deadline still applies.

Held-body tests receive actual HTTP headers before pausing their runtime clock.
They poll the pending body, advance to each cap, and require a body error within
a 2ms virtual-time guard. The first release attempt caught the incorrect
assumption that advancing time also finishes timer processing; its failure log
is retained. The bounded guard permits timer-driver completion without allowing
automatic advancement to a much later deadline to hide a missed cap. Completion
returns the exchange permit. Expired/zero request deadlines retain no origin or admission
state. These checks use no timing sleeps or external services. The existing
H2/H3/0-RTT, credential, framing and cancellation suites continue passing.

The existing local TLS benchmark now asserts actual server counters: 102 H2 and
141 H3 calls, comprising 240 timed requests and three setup controls per child.
It also asserts 20 accepted anonymous early redials and zero accepted early
requests under disabled policy, with every response body checked.

All **31** normal transport cases pass under Fat LTO, with one opt-in benchmark
ignored. The separate production Fat LTO/panic-abort build and resulting CLI help
pass. Formatting, shell syntax, diff and source-hash checks pass. Five runs of
the final benchmark artifact complete 1,200 timed successful calls, 15 successful
controls and exactly 1,215 observed server calls, with 100 accepted anonymous
early redials and zero errors. No linking runs during measurement. Full timing
scope and results are in `PERFORMANCE.md`; no speedup is claimed.

# Physical Chromium ownership verification (2026-11-27)

`cargo test --workspace`: **343 passed**, no failures, thirteen opt-in benchmarks
ignored; all 320 preceding cases remain. Workspace/all-target Clippy with warnings
denied passes. Twenty-three new tests cover shared finite admission, concurrent
reservation and completion notification, zero/extreme wait durations, poison and
quarantine, canceled queued startup, runtime shutdown, failed spawn, endpoint
failure, startup deadlines, reader joins, actual child/profile cleanup, missing
profiles and real cleanup failures. No existing test was removed or disabled.

An unchanged public integration regression first fails on `98d5c88`: a launch
queued behind a held one-thread blocking pool is invisible to cleanup waiting.
It passes after admission moves before queueing. Internal signal-driven tests
also retain the reservation after cancellation and runtime shutdown. An actual
reader join is held while the cleanup API reaches a one-second timeout; the slot
and profile remain owned until that reader is released. A paused Tokio clock
exercises the ten-second startup deadline while native cleanup still completes.

Linux 64-bit fixtures force real native stderr/reaper thread creation failures
using an unsupported stack size. The reaper fallback runs synchronously and the
child PID/profile disappear before capacity is reused. A real filesystem error
and a failed reader join quarantine capacity and report cleanup failure; removing
the offending file does not clear quarantine. Reader panic/poison fixtures use
test unwinding and do not claim production panic-abort recovery. Normal process
fixtures require no Chromium installation or external network access.

The first release attempt exposed intermittent Linux `ETXTBSY` when executing a
newly written fixture. Static executable scripts now avoid writes during parallel
child creation. All final harness/source changes precede the successful rebuild.
Final Fat LTO release tests pass **75 cases** across Probe unit, process admission,
probe, action and deep-crawl suites, with two opt-in benchmarks ignored. The old
profile-deletion polling loop in an existing test now uses real cleanup completion.

The production AST audit finds zero `unwrap()` calls and 32 existing `expect`
calls, one fewer than before: a ready process now owns a mandatory endpoint.
Formatting, shell syntax and diff checks pass. `scripts/verify-roadmap.sh` includes
the release suites and both new benchmark scopes; the real lifecycle benchmark
explicitly requires installed Chromium.

The separate production Fat LTO/panic-abort build and resulting CLI help pass.
Five final-artifact release runs complete 500,000 reservation cycles with five
expected setup rejections and no errors. Five real Chromium startup/cleanup runs
finish with five profiles removed and capacity reusable. Source hashes match
before and after measurement. `PERFORMANCE.md` records all runs and exclusions;
the microfixture does not establish whole-probe latency or a speedup.

# Fresh compiler publication verification (2026-11-27)

`cargo test --workspace`: **320 passed**, no failures, eleven opt-in benchmarks
ignored; all 311 prior tests remain. Workspace Clippy with warnings denied passes.
Nine added tests cover zero/elapsed TTL, past/boundary credential expiry, repeated
cold/fresh rejection with reusable admission, wire/document incumbent retention,
obsolete-CAS precedence before validation/admission and again after preparation,
trusted stale preloads, stale expected generations, and successful later recovery.

The two initial integration tests first fail on the prior implementation: expired
cold output leaves an installed row, and expired fresh output replaces the
incumbent. They pass after moving freshness decisions before commit. The actual
MCP bootstrap route returns sanitized errors for every expiry mode and retains
the exact prepared generation. Signal-driven recovery tests reject stale output,
retain the expected app through cooldown, then successfully install fresh output.

Store tests construct explicit late-expired prepared candidates and hold the real
writer lock. Publication waits for that lock, then rejects before touching live
target rows. Those tests model a missed preparation deadline without pretending
Tokio virtual time advances monotonic app or UTC credential clocks. Unrelated
expired-row cleanup remains the existing store policy, and a finite-lived app may
naturally expire after successful publication. No rollback is used.

Targeted Fat LTO release tests pass **100 cases**: server units plus server and
publication-freshness integration suites, with five opt-in benchmarks ignored.
The final publication integration binary is rebuilt and its three normal cases
rerun after tightening the ignored benchmark's expiry-error assertion.
The separate production Fat LTO/panic-abort build and CLI help pass. Formatting,
shell syntax and diff checks pass; no production unwrap/expect calls were added.
`scripts/verify-roadmap.sh` includes the release suite and rejection benchmark.

Five release runs exercise 50,000 expected expired-result rejections with no
unexpected outcomes. Ten successful setup/postcheck controls establish live
mounting and replacement remain usable with one residency/preparation slot.
`PERFORMANCE.md` reports the full library rejection scope and its exclusions;
neither successful-request latency nor a speedup is claimed.

# Queued observation generation verification (2026-11-27)

`cargo test --workspace`: **311 passed**, no failures, ten opt-in benchmarks
ignored; all 303 prior tests remain. Workspace Clippy with warnings denied passes.
Eight added tests cover fixed queue projection/capacity, weak ownership, no-runtime
submission, manual current-at-dequeue compatibility, stale installed generation
selection, wrong keys, missing rows, dead evidence, queued replacement and
invalidate/remount races, and CAS loss after builder admission. Stale observations
consume no authority reservation, so later manual recovery remains admissible.

Two tests run actual loopback HTTP 401 responses through the Axum MCP router,
one buffered and one SSE. They inspect the real coordinator queue and establish
that both reporters carry weak evidence of the exact request generation. A newer
installed generation defeats that evidence. Virtual-time worker tests use signals
and no sleeps; queued evidence does not keep obsolete app/auth graphs alive.

`cargo test --release -p reify-server --lib --test server` passes **91 tests**
with four opt-in benchmarks ignored, covering all new cases plus the 18 existing
server integration scenarios. The separate production Fat LTO/panic-abort build
and CLI help pass. Formatting, shell syntax and diff checks pass. A scoped Rust
AST audit finds zero production unwrap calls and no added production expect calls;
the existing invariant expects are unchanged.

Five release queue runs complete 500,000 successful rotations at 64-item occupancy
with five expected setup rejections reported separately. `PERFORMANCE.md` records
the component scope and exclusions; no full submission latency or speedup is
inferred. The release test and fixture are in `scripts/verify-roadmap.sh`.

# Recovery authority and deadline verification (2026-11-27)

`cargo test --workspace`: **303 passed**, no failures, nine opt-in benchmarks
ignored; all 289 prior tests remain. Workspace Clippy with warnings denied passes.
Fourteen added tests cover the shared 256-row active/cooling limit, no eviction
of active/unexpired owners, exact completion-based cooldown boundaries, expired
slot reuse, unknown/duplicate completions, zero/extreme cooldowns, backward model
clock inputs, 10,000 distinct authorities with bounded retention, canonical
host/port scope, cross-goal deduplication, and failure/panic completion accounting.
Panic cases exercise an unwinding runtime, not production panic-abort recovery.

Worker tests use paused virtual time without sleeps. A signal-driven test holds
a real one-thread blocking pool, queues two actual non-profile preparations and
proves their permits are occupied. The full 45-second timeout releases logical
recovery jobs so a third authority starts, while real preparation remains charged.
Both incumbents are unchanged before and after detached workers drain, and store
admission is reusable afterward. A one-row registry test proves saturation drops
new authorities through active work and cooldown, then admits one after expiry.

`cargo test --release -p reify-server --lib --test server` passes **83 tests**
with three opt-in benchmarks ignored, including all 14 new cases and the existing
18 server integration scenarios. The separate production
`cargo build --workspace --release --bins` and resulting CLI help pass with Fat
LTO and panic abort. Formatting, shell syntax and diff checks pass; no production
unwrap/expect calls were added. Deadlines are cooperative and cannot preempt
non-yielding custom code or kill started blocking work.

Five release bookkeeping runs complete 500,000 successful reserve/complete cycles
at 256-row occupancy, reporting five expected setup rejections separately. The
model clock, measured cost and exclusions are explicit in `PERFORMANCE.md`.
`scripts/verify-roadmap.sh` includes the release recovery tests and fixture.
`STATE_DESIGN.md` distinguishes queue acceptance, authority admission, current-at-
dequeue generation selection, blocking lifetime and the remaining observation
fencing improvement.

# Store residency and preparation verification (2026-11-27)

`cargo test --workspace`: **289 passed**, no failures, eight opt-in benchmarks
ignored; all 270 prior tests remain. Workspace Clippy with warnings denied passes.
Nineteen added tests cover strict residency across 64 concurrent writes/clones,
same-key replacement at capacity, TTL and credential expiry reclamation,
caller-retained snapshots, positive runtime-independent configuration, oversized
semaphore configuration returning an error, warm reads under full preparation
admission, ready candidates retaining permits through writer contention and
cancellation, canceled queued blocking work retaining its slot until completion,
and no publication after cancellation. Recovery cases exercise obsolete writes
before preparation, second pointer checks after preparation, capacity failure
preserving the incumbent, stale-generation recovery and invalidation fencing.

Publication tests cover document-first lookup, exact document retirement credited
at full capacity, preparation/residency rejection preserving a live document,
duplicate retirement/install keys, and ordinary trusted-preload preparation
errors remaining installed. Public server tests exercise a one-slot store,
sanitized MCP rejection with warm bootstrap still usable, fresh wire replacement
of a document, failed live compilation retaining its document, trusted preload
sharing, and the unchanged token/public mount behavior. Internal receipt tests
pin selected app metadata and serialized definitions across newer publication
and invalidation, while preserving trusted-preload preparation errors.

Targeted Fat LTO release tests pass **93 cases**: server unit tests plus store
capacity, compilation admission, profiles, server/recovery and exporters. Five
opt-in benchmarks are ignored in those ordinary release runs. The separate
production `cargo build --workspace --release --bins` passes with Fat LTO and
panic abort, and the resulting CLI help succeeds. No production unwrap/expect
calls were added. Formatting, shell syntax and diff checks pass. All internal
preload and recovery call sites handle the newly fallible writes; the embedding
API migration is documented in the server README and `STATE_DESIGN.md`.

Five alternating matched release runs finish two million HTTP listings, one
million checked mount cycles and 100,000 fully parsed warm bootstraps without
errors. Five full-default-store release runs finish 50,000 checked replacements
plus prepared reads at 1,024-row occupancy. Fifteen expected setup rejections in
the bootstrap/full-store fixtures are reported separately. Overlapping
before/after timing ranges establish no speed change; the full-capacity
current-only cost and fixture limits are recorded in `PERFORMANCE.md`.

# Compilation admission verification (2026-11-27)

`cargo test --workspace`: **270 passed**, no failures, seven opt-in benchmarks
ignored; all 260 prior tests remain. Workspace Clippy with warnings denied passes.
Six new unit tests cover same-key gate identity, queued cancellation, bounded
gate retention through 10,000 distinct keys, typed poison recovery without a
permit leak, started blocking work retaining its slot after awaiter cancellation,
and worker panic releasing its slot. Four new integration tests exercise the
32-request quota, warm library and HTTP bootstrap availability at saturation,
fresh/cold rejection before builder entry, sanitized MCP errors, cancellation,
45-second timeout using paused time, invalid compiler output, repeated failures,
and no partial publication or leaked capacity. No timing sleeps are needed.

`cargo test --release -p reify-server --lib --test compilation_admission --test
profiles` passes **44 tests** with three opt-in benchmarks ignored, including all
ten added cases and the existing sub-millisecond prewarmed mount check. The
separate production `cargo build --workspace --release --bins` and CLI help check
pass with Fat LTO and panic abort. No production unwrap/expect calls were added;
the old gate registry expect was removed. The CLI transfers its owned permit into
its actual blocking synthesis closure as well as the server builder.

Five alternating matched release comparisons complete 2,000,000 real warm HTTP
listings and 1,000,000 mount/prepared-read/invalidate cycles without errors. Five
release pressure runs complete 50,000 fully parsed warm bootstraps while 32 builds
are held, with five expected setup rejections reported separately. Timing ranges,
CPU diagnostics, fixture scope and limitations are recorded in `PERFORMANCE.md`.
`STATE_DESIGN.md` distinguishes logical admission from physical child reaping and
the remaining store/preparation/recovery bounds. `scripts/verify-roadmap.sh`
includes the added release tests and pressure benchmark.

# Stateless mount identity verification (2026-11-26)

`cargo test --workspace`: **260 passed**, no failures, six opt-in benchmarks
ignored, with all 248 prior tests retained. Workspace Clippy with warnings denied
passes. Twelve new tests cover exact digest round trips, constant-size codec
ownership through 10,000 distinct keys, all key/tag payload bytes, malformed and
oversized metadata, versions, canonical base64, independent server namespaces,
server clones, runtime-independent construction, successful fresh replacement,
expiry/invalidation/remount token stability, historical goal churn, tools/
resources/prompts routing, and bootstrap recovery with invalid old route data.
The existing healing/document/export tests exercise the same new token path.

`cargo test --release -p reify-server --lib --test mount_identity` also passes:
30 unit tests and six identity integration tests, including all 12 added cases,
with two opt-in unit benchmarks ignored. These test binaries use Fat LTO. The
separate production `cargo build --workspace --release --bins --examples` passes
with Fat LTO and panic abort; the resulting `reify --help` succeeds. No production
unwrap/expect sites were added; both old registry-lock expect calls were removed.

Five alternating matched release runs complete 2,000,000 successful real warm
HTTP listings and 1,000,000 successful mount/prepared-read/invalidate cycles. The
historical token is checked again after churn. Process RSS diagnostics and the
measured CPU tradeoff are recorded in `PERFORMANCE.md`; neither is presented as a
whole-process memory guarantee. `scripts/verify-roadmap.sh` includes the new
release identity checks and public churn example. `STATE_DESIGN.md` records the
two design alternatives, ownership decision, compatibility and remaining limits.

# Prepared exporter verification (2026-11-26)

`cargo test --workspace`: **248 passed**, no failures, six opt-in benchmarks
ignored; workspace Clippy with warnings denied passes. All 12 exporter integration
tests also pass with Fat LTO. Four additional tests compare JSON and SSE listings
against owned wire models, root and mounted catalogs, escaped string/numeric IDs,
exact server metadata, private/task visibility, one terminating SSE message,
body/header TTL consistency, replacement generations while an old snapshot is
retained, and invalidated mounts. Unit cases cover escaped catalog fields, empty
arrays, fresh TTL inputs from zero through saturation, and explicit serialization
errors on both response paths. New compatibility cases passed against the old
implementation before the change.

The matched release harness checks ID, success, catalog count, absence of errors,
and complete body parsing on every timed response. Five alternating before/after
runs (200,000 responses total) complete with zero errors. The prepared JSON arrays
are owned by the existing application generation; TTLs and metadata are composed
per request. No production unwrap or expect calls were introduced.
The production `cargo build --workspace --release` also passes with Fat LTO and
panic abort, and the resulting CLI help command succeeds.

# Local capacity error boundary (2026-11-26)

`cargo test --workspace`: **244 passed**, no failures; warning-denied workspace
Clippy passes. One additional real HTTP regression holds all 32 per-origin stream
leases with pending response bodies. Before the fix, five rejected local calls
incremented the upstream failure count to five. Typed capacity rejection now
leaves the normal circuit and any genuine prior failures unchanged, sends no
extra upstream requests, and allows a successful call immediately after one
response is dropped. A completed healthy response still resets prior failures.
The saturation regression also passes with the Fat LTO release test binary.
Existing transport tests now assert the typed variant for origin, global, and
stream capacity. Dropping an abandoned half-open probe retains its conservative
reopen behavior; network failures still count as upstream evidence.

The Feature 6 production `cargo build --workspace --release` also passed with
Fat LTO and `panic = "abort"`; the resulting `reify --help` executes successfully.

# Native HTTP transport verification (2026-11-26)

`cargo test --workspace`: **243 passed**, no failures. Workspace Clippy with
warnings denied passes. The new transport suite adds 25 tests; all 218 prior
workspace tests remain. The 25 transport tests also pass under Fat LTO release.

Local peers use explicit trusted roots and real TLS/QUIC. Tests prove H2 ALPN and
overlapping streams on one TCP connection, H3 ALPN and overlapping streams on one
QUIC connection, and single-flight cold H3 establishment. A UDP relay holds every
server handshake packet while the server decodes a resumed application request;
the server's handshake future must still be pending. The client exposes its
response only after packets are released and TLS confirms acceptance. This is
application delivery before handshake completion, beyond a configuration flag.
Rejecting TLS early data produces exactly one confirmed application call. HTTP
425 receives at most one confirmed replacement. A concurrent protected request
waits behind the private first flight and uses the confirmed connection.

Other fixtures cover unknown roots and wrong hostnames on both transports,
incompatible accepted-session SETTINGS, remembered/omitted/duplicate/malformed
settings, fragmented and oversized encoded metadata, unbounded DATA declarations
without metadata buffering, actual short/long/zero Content-Length failures,
unknown-length streaming, HEAD/304 semantics, repeated Set-Cookie values, URL and
protocol preservation, original body deadlines, pending-read wakeups, canceled
reads with surviving sibling streams, released admission leases, exact origin
ticket isolation, bounded origin/global/stream admission, route expiry/clear,
same-port advertisement validation, UDP blackhole fallback and suppression, and
zero TCP replay after an ambiguous mutating dispatch. Authorization, cookies,
custom headers, sensitive values, queries, bodies and mutation methods cannot
produce early requests. Both SSR page and presentation-script fetches, buffered
tool/resource calls, streaming calls, and SWR refreshes use the shared engine.
Their existing auth, redirect, extraction, cache and health policies remain tested.

The warm-ticket benchmark synchronizes on TLS ticket receipt and its peer SETTINGS
before closing a connection. It does not assume that receiving a response means
a new resumption ticket has arrived. Five repeated release runs each complete
100 warm calls per protocol and 20 redials per policy with valid bodies and no
errors; every anonymous warm-ticket redial reports accepted early data. The
separate held-packet test supplies the stronger delivery-timing proof.

Limits and conservative protocol coverage are recorded in `TRANSPORT_DESIGN.md`.
Run `scripts/verify-roadmap.sh` for correctness, release protocol tests and all
roadmap benchmark fixtures. Performance scope is in `PERFORMANCE.md`.

# Upstream resilience verification (2026-11-26)

`cargo test --workspace`: **218 passed**, no failures. Workspace Clippy with
warnings denied passes. Nineteen additional tests cover burst/refill arithmetic,
adaptive rate floors and recovery, epoch-fenced circuit transitions, single-probe
recovery and cancellation, late overload deferrals, queue deadlines and capacity,
strict registry capacity and idle reclamation, Retry-After dates/seconds and
malformed/duplicate headers, jitter windows, original body deadlines after retry,
real 429/503 recovery, no POST/PUT/PATCH/DELETE or bodyful-GET replay, long server
deferrals, cache hits during open circuits, independent origins, truncated bodies,
credential expiry, streaming retry/cache admission, and streaming body timeouts.
Failed and unreachable writes also invalidate cached reads. Mutation cache
generations are fenced before dispatch and when execution/body streaming ends
or is canceled, preventing pre-write and concurrent fills from surviving an
ambiguous write result. An admission-rejected write conservatively invalidates
the cache as well. Origin shards use randomly seeded hashing.
All existing tests remain. The 1 ms Tokio timer-wheel granularity is accounted for
when testing an expired deadline with a paused clock.

Policy defaults are in `crates/reify-server/src/resilience.rs`: exact origin scope
(scheme, host, effective port), 10 requests/second with burst 10, multiplicative
decrease to 0.5/second after 429/503, additive healthy recovery, 64 queued admissions
per origin, a 3-second admission ceiling, at most 4,096 retained origin states
across 32 bounded shards, idle-state reclamation after 10 minutes, five consecutive
failures to open, five seconds before a single recovery probe, and at most two
status retries for bodyless GET/HEAD/OPTIONS. Safe retries use equal jitter in
50–100 ms and 100–200 ms windows and honor longer Retry-After values. Deferrals
that cannot fit the deadline return the upstream response rather than wait or
retry early. Future calls also respect the shared origin deferral. A 20-second
execution ceiling spans admission, retries, and body reads; shorter request and
credential budgets are preserved. Reqwest's internal retries are disabled.

Breaker outcomes include completed/truncated/timed-out bodies. Canceling a normal
read does not count as an upstream failure; canceling a recovery probe reopens
the breaker so HalfOpen cannot become permanent. Already valid cached responses
bypass network admission. Policies are currently conservative built-in defaults;
operator configuration and exported resilience metrics remain future work.

# MCP resource and prompt verification (2026-11-26)

`cargo test --workspace`: **199 passed**, no failures. Clippy with
`--workspace --all-targets -- -D warnings` passes. Thirteen additional tests cover
portable result types, string-only prompt inputs, capability discovery, empty
root catalogs, mounted resource/cache sharing, mount/URI isolation, stale mount
generations, authenticated cache bypass, inert prompts and mutation warnings,
header mirrors, SSE completion, unsafe document-plan filtering, IPv6 authorities,
and sanitized upstream failures. Existing tests are retained.

The implemented methods are `resources/list`, `resources/read`,
`resources/templates/list` (empty because all resources are concrete),
`prompts/list`, and `prompts/get`. No subscriptions or change notifications are
advertised. Listings are single-page, private, generation-bound catalogs; unknown
cursors are rejected. Unknown resource URIs use the protocol's `-32602` error.

# Parallel document crawl verification (2026-11-26)

**186 workspace tests pass** (181 before this feature), and workspace Clippy
passes with zero warnings. New cases verify four simultaneous requests, a second
discovery level, retention of the landing result on 404/timeouts, rejection of
cross-origin redirects before forwarding, scoped candidate selection, and
deterministic dedicated readers. Existing tests remain enabled.

The release loopback crawl fixture completes six pages in 2,553 microseconds
with four simultaneous workers. See `PERFORMANCE.md` for scope and reproduction.

# Mutation synthesis verification (2026-11-26)

The workspace passes **181 tests**, up from 169 after the response cache.
`cargo clippy --workspace --all-targets -- -D warnings` passes. No existing tests
were removed. A real Chromium fixture confirms contact forms are inspected
without submitting requests or exposing live field/hidden-token values.

New checks cover POST/PUT/PATCH execution, strict nested schemas, form encoding,
repeated fields, malformed escapes and missing capture data, legacy-plan flags,
forged mutation flags, encoding-separated clusters, unsupported bodies, and
speculative provenance. The Fat LTO form serialization benchmark reports
410 ns per operation over 100,000 iterations for a four-field fixture.

# Current verification (2026-11-26)

The HTTP response-cache implementation passes `cargo test --workspace`: **169
tests passed**, with the explicit release microbenchmark excluded from the
normal debug run. The baseline contained 154 passing tests; none were removed.
`cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
Loopback integration fixtures run successfully in the current environment.

New cases cover freshness/SWR boundaries, restrictive and malformed policies,
Age correction, credential and variant isolation, ETag/304 reuse and mismatch,
single-flight refresh guards, timeout rejection, mutation generation fencing,
bounded bodies, JSON/SSE indicators, and retention after a failed refresh.
The release microbenchmark uses the workspace Fat LTO profile; see
[PERFORMANCE.md](PERFORMANCE.md) for measurement scope and results.

Run `scripts/verify-roadmap.sh` to reproduce tests, Clippy, and the benchmark.

---

The following record describes an earlier restricted sandbox, not the current
verification environment.

# Verification record

All six workspace members and the final requested CLI dependencies compile.
The performance audit adds nine regression tests and SSR extraction adds twelve;
no tests were disabled or made to accept a production failure.

## Completed checks

- `cargo test --workspace --offline --no-run` compiles every workspace test.
- `cargo clippy --workspace --all-targets --offline -- -D warnings` passes.
- `cargo fmt --all --check` passes.
- The workspace run excluding only the six TCP fixtures below passes **89 tests**:
  bridge 6, CLI 7, core 21, probe 25, server 17, synth 13.
- SSR tests cover all four state markers, conservative HTML/JavaScript scanning,
  request headers and redirects, streamed body limits, final-response auth,
  browser bypass, timeout cancellation, and Chromium fallback. HTTP dispatch is
  tested in process; live SSR network latency is unverified.
- A real process-level CLI failure fixture confirms browser children and their
  temporary profiles are reaped before binary exit.
- The release-built Axum fixture checks successful routing, complete response
  bodies, and equivalent tools. Its measurements and scope are in
  [PERFORMANCE.md](PERFORMANCE.md).

## Environment restriction

`cargo test --workspace` does **not** pass in this sandbox. The OS rejects TCP
listener binding with `EPERM` / `Operation not permitted`. The same failures
were reproduced before this audit. The workspace run stops at the probe's two
socket fixtures; a separate `cargo test -p reify-server` confirms its four TCP
fixtures fail at the same mock-listener bind, before executing tested behavior:

- `loopback_http_discovers_websocket`
- `socket_correlates_out_of_order_replies_and_reports_disconnect`
- `test_tool_execution_proxy`
- `test_drift_detection_and_self_healing`
- `schema_404_rebuilds_without_retrying_the_upstream_mutation`
- `invalid_arguments_and_missing_mount_never_touch_upstream`

Those tests remain enabled. A complete test pass, live Chromium capture, real
HTTP connection reuse, and production latency remain unverified here.

The explicit reduced run used for this environment is:

```sh
cargo test --workspace --offline -- \
  --skip loopback_http_discovers_websocket \
  --skip socket_correlates_out_of_order_replies_and_reports_disconnect \
  --skip test_tool_execution_proxy \
  --skip test_drift_detection_and_self_healing \
  --skip schema_404_rebuilds_without_retrying_the_upstream_mutation \
  --skip invalid_arguments_and_missing_mount_never_touch_upstream
```

## Re-run with TCP access

```sh
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

A Chromium installation and network access are additionally needed for live-site
smoke tests. No universal cold compilation or network latency guarantee is made.
