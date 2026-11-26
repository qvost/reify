# Shared HTTP transport

## Problem and caller usage

Server execution and static probing need HTTP/2 multiplexing, HTTP/3 reuse, and real
QUIC early requests without changing caller-owned authentication, cache fencing,
redirect decisions, byte limits, or progressive response delivery.

```rust,ignore
let transport = reify_transport::Client::builder()
    .connect_timeout(Duration::from_secs(5))
    .timeout(Duration::from_secs(20))
    .build()?;
let request = transport.get(url).build()?;
let response = transport.execute(request, original_deadline,
    reify_transport::EarlyDataPolicy::Anonymous).await?;
```

Only the transport executes outbound page, script, and tool requests. Reqwest
request/response types remain an intentional interoperability boundary: existing
SSR fake-response seams and server completion/cache/mutation guards keep their
current ownership. A response extension reports observed protocol and early-data
outcome; a pool lookup is not evidence that a socket was reused.

## Shape

`reify-transport` privately owns the bounded origin directory, per-origin TCP/H2
clients, native H3 pool, certificate roots, TLS tickets, cancellation adapter,
Alt-Svc policy, absolute deadlines, and body leases. Probe and server retain their
different budgets and application policies. Per-origin TCP clients make idle
eviction effective. Active bodies pin their origin and admission permits.

Early requests require body-absent GET/HEAD/OPTIONS, HTTPS, no URL credentials or
query, and an allowlist of nonsensitive public headers. Any other header excludes
early data, including custom credentials. A first-flight sender stays private;
other callers await confirmation. Mutations and authenticated calls use confirmed
connections only. Only a proven TLS early rejection or HTTP 425 permits one late
replacement. Ordinary ambiguous dispatch errors never trigger TCP replay.

The private Quinn adapter keeps receive streams owned during pending reads and
cancels both directions on drop. It observes bounded control SETTINGS, links
snapshots to individual single-use TLS tickets, enforces remembered header limits,
and checks accepted-session compatibility before exposing a response. QPACK
remains stateless and extensions disabled. This avoids relying on unfinished
0-RTT settings and pending-read cancellation in the stock h3-quinn adapter.

Alt-Svc is learned only from certificate-validated HTTPS, scoped to the exact
origin, and conservatively supports same-host/same-port `h3=":port"` routes.
Advertisements expire, honor clear, and receive failure suppression. Negotiation
is bounded and may fall back to TCP only before application dispatch. Certificates
and hostnames are verified on both transports. Decompression, cookies, proxies,
automatic redirects, and implicit network retries remain disabled.

## Synthesis decision

Two independent sketches were compared against five criteria, scored 0–3:

| Candidate | Safety | Streaming/bounds | Protocol proof | Migration | Interface |
| --- | ---: | ---: | ---: | ---: | ---: |
| Reqwest interoperability | 3 | 3 | 2 | 3 | 2 |
| Owned exchange and native TCP | 3 | 3 | 2 | 1 | 3 |

Protocol-proof scores remain conditional until real fixtures pass. The first
candidate is the base; ticket-linked SETTINGS and explicit accepted-session
compatibility checks come from the second. The proposed native H2 rewrite and
public header/body wrappers add migration without improving the immediate safety
boundary. Default-only HTTP settings were rejected in favor of remembered state.
Only the available model family could run; no independent cross-family judging
is claimed. Grounding and two isolated sketches are retained in the session's
`/tmp/reify-transport-design` directory.

## Bounds and accepted limits

Each configured client owns an isolated pool; cloning shares it. The server and
SSR share this implementation while retaining their different timeout defaults.
Each pool retains at most 64 origins, 256 active exchanges, 32 streams per origin,
two H3 TLS tickets per origin, and one idle TCP connection per origin. Socket
idle time is 30 seconds; origin metadata survives for ten minutes so tickets can
resume a closed connection. Pinned origins cannot be evicted; saturation fails
without an unbounded queue. A pool holds one reusable H3 connection per origin;
failed connections can drain while their already active body leases complete.

QUIC negotiation gets at most 250ms and half the remaining exchange budget.
Failed routes are suppressed for 60 seconds. Alt-Svc lifetime is capped at one
day. Incoming headers are limited to 64KiB decoded and 64KiB per encoded metadata
frame; aggregate encoded metadata is capped at 128KiB per stream before h3 can
accumulate it. DATA remains incremental and subject to the existing caller caps.
QUIC receive windows are 256KiB per stream and 8MiB per connection, with eight
incoming unidirectional streams and no server-initiated bidirectional streams.

QUIC uses the bounded multi-address selector below; TCP retains its own
address/fallback behavior while sharing physical DNS admission below. Native
duplex uploads remain follow-up work.
Body-bearing requests and explicit Host or
connection-specific fields retain TCP/H2. These restrictions do not relax early
data eligibility, retry limits, origin isolation, or certificate validation.

## Tradeoffs, alternatives, and implementation gate

We accept Reqwest interoperability and a private Quinn adapter to preserve the
tested streaming boundary. Rejection discards the early H3 connection and makes
one full-handshake replacement rather than reconstructing rejected control
streams. Conservative early eligibility reduces coverage in exchange for a small
auditable replay policy. Different Alt-Svc ports and cross-origin coalescing are
unsupported. Connection and stream limits are explicit initial policy values,
not performance conclusions.

The implemented fixtures use trusted local TLS peers: prove H2/H3 ALPN, overlapping streams
on one connection, accepted early request delivery before handshake confirmation,
rejected early recovery exactly once, and pending-read cancellation without
damaging sibling streams. A UDP relay holds every server handshake packet while
the server decodes the resumed application request and its handshake future is
still pending. Only after that assertion does the fixture release the packets.
Both SSR send paths and server execution use the transport. The original 243
workspace tests and warning-denied Clippy passed at introduction; current gate
results are recorded in `VALIDATION.md`. `scripts/verify-roadmap.sh` additionally
reproduces the protocol suite and scoped transport measurements under Fat LTO.

Primary protocol constraints: RFC 9114 sections 4.1.1, 4.1.2 and 7.2.4.2; RFC 8470
sections 4 and 5.2. Installed dependencies inspected: Reqwest 0.12.28, h3 0.0.8,
h3-quinn 0.0.10, Quinn 0.11.12, and rustls 0.23.46.

## Overflow-safe deadline composition

`Client::execute` composes the finite caller `Instant`, the configured timeout
and an optional per-request timeout before acquiring exchange/origin admission.
Positive durations beyond the clock's representable range remain valid input:
checked addition cannot make such a duration tighter than the finite caller
deadline. This avoids the previous overflow panic before taking that minimum,
including when the caller was already expired. No arbitrary duration ceiling or
new public configuration type is introduced.

Finite configured and request caps still tighten the caller budget. A zero
builder timeout remains an explicit configuration error; a zero request timeout
or expired caller returns the existing deadline error before origin state or
permits are retained. The selected deadline still covers response body reads on
both native and TCP paths. Maximum-duration configuration does not remove that
caller bound or extend it after receiving headers.

Six added normal tests exercise public builders/requests, real loopback HTTP
success and held bodies. Virtual time advances only after actual headers arrive;
the body must fail within a bounded 2ms of virtual timer-driver allowance after
each tested cap. The outer guard prevents automatic advancement to a much later
deadline from hiding a missed cap. Three regression cases
first reproduced the arithmetic panic. Benchmark server counters now assert
exactly 243 successful calls per run, separating 240 timed requests from three
setup controls. Full gate results and measurement scope are in `VALIDATION.md`
and `PERFORMANCE.md`.

## Bounded QUIC address selection

The original first-supported-address policy could miss live IPv4 QUIC when an
IPv6-first resolver result was blackholed. The cold path now owns resolution,
raw transport selection and the first request behind `native::first`. It retains
at most four distinct supported addresses per family while examining at most 64
resolver outputs, interleaving families from the first supported resolver result.
System resolver allocation and scheduling remain outside that retained-plan bound.

At most two owned attempt futures overlap. Starts are separated by at least
100ms, measured after the actual synchronous Quinn start returns, including
across the one proven early-rejection replacement. This is an initial policy
using RFC 8305's recommended minimum within the existing 250ms maximum dial
opportunity; it is not the RFC's full DNS/connection algorithm or a measured
internet optimum. Short budgets can fit only one start, and two blackholes can
leave later addresses untried. The existing short absolute deadline covers DNS,
all candidates and HTTP/3 initialization without resetting for another address.
Early request dispatch/confirmation and the streamed body retain the original
whole-exchange deadline, as before.

Each attempt gets an independent TLS session store, remembered settings and peer
observer. Only the primary may consume an old ticket; canceled consumption is
never refunded. Usable early keys win immediately only for an eligible request
that fits the remembered field limit. An anonymous call without such keys, or
with an insufficient field limit, joins the confirmed-handshake race. Pending
losers are dropped before initializing a single HTTP/3 connection. An observed
validation failure wins over currently ready successes; tied ready successes
prefer resolver order. A selected winner does not wait for pending losers' future
errors. Once a request may have escaped, another address cannot rescue an
uncertain outcome. Thus immediate genuine 0-RTT on a blackholed resumable primary
retains the existing no-replay tradeoff.

New tickets remain provisional per attempt, at most two each. Only a successfully
confirmed, SETTINGS-compatible winner can publish into the origin's two-ticket
vault, and only once its peer SETTINGS are known. Selection, ticket arrival and
SETTINGS arrival serialize under one small per-store mutex; the observer holds
only a weak store reference. This avoids a loser evicting usable winner tickets,
without making confirmed non-early requests wait for SETTINGS or spawning ticket
tasks. Poisoned ticket-cache locks disable that optimization. No new public
transport configuration or resolver interface is introduced.

One private endpoint gate serializes the sum of both Quinn `open_connections()`
counts with `connect_with`. The default **320** entry limit derives from the
existing 64-origin plus 256-active-exchange policies. Quinn 0.11.12/proto 0.11.19
insert synchronously and retain entries until `Drained`; canceled connections
therefore remain counted while closing/draining. Client-only endpoints cannot
add inbound entries, and concurrent draining can only make the sampled sum
conservative. No shadow permits or guessed drain timers duplicate that authority.
Local saturation preserves any existing attempt and pooled session, then falls
back to TCP before dispatch if necessary, without adding 60s upstream suppression.
A poisoned start gate follows the same local-capacity path. These are per-client
connection and ticket counts, not exact heap/RSS bounds or process-global limits.

Normal tests use actual IPv4 UDP sinks and trusted live QUIC routes, independent
of host DNS ordering. They cover concurrent both-family admission when IPv6 is
available, physical drain/reuse, repeated cancellation, ticket eviction, actual
TLS failure with another live candidate, early rejection spacing and ownership
during critical-stream and SETTINGS waits. The manual public-API comparison
explicitly requires IPv6-first localhost and checks every body, protocol and
actual server call. See `VALIDATION.md` and `PERFORMANCE.md` for final results.

## Physical system-DNS ownership

A private resolver now covers native QUIC, every origin TCP client, and the
request-building TCP client. It uses the existing OS/NSS `ToSocketAddrs` path,
keeps answer order and duplicates, and moves the existing owned iterator without
another collection. Bare IPv4/IPv6 literals bypass admission; Hyper retains its
URL-literal fast path. Config directly owns one private Network containing TLS,
the shared resolver handle and lazy native endpoints. Builder construction still
requires neither a runtime nor network access.

All default resolvers in this linked library instance share **64** nonwaiting
admission slots. Acquiring a slot precedes hostname copying and blocking-pool
submission. The whole owned Input moves into the closure; its hostname is
destroyed before its permit. Success transfers the permit to the private address
iterator, with addresses destroyed before admission. A completed unpolled join
result or consumed but still retained iterator therefore stays charged. Job drop
requests abort; queued captures stay charged until Tokio destroys them, and an
already running OS lookup stays charged through actual completion. Client or
runtime shutdown cannot create replacement capacity.

This bounds admitted inputs/successful resolver results, including canceled
retained work, across clients and runtimes using this library instance. It is
not a byte/thread limit, an answer-size bound, a quota for unrelated libraries or
separately loaded library copies, or a bound on all Hyper background sockets.
Once an iterator's values are consumed into downstream connection state, that
state is outside DNS admission. A stalled OS lookup can permanently occupy a
slot; contention with other Tokio blocking work can delay progress. There is no
provider replacement, result cache, dedicated thread service or admission queue.
The number 64 is initial policy, not a measured optimum or fairness guarantee.

Explicit rejection uses a typed CapacityExceeded cause through Reqwest/Hyper;
classification inspects at most 32 sources rather than matching error text.
Native rejection permits neutral TCP fallback without adding H3 suppression: an
existing H2 connection can still succeed. A new TCP lookup rejected by the same
authority returns typed local capacity, preserving resilience's neutral treatment.
Genuine DNS errors and already-admitted lookup timeouts retain existing handling,
including native failure suppression. All original exchange/body deadlines and
application replay rules remain authoritative; Reqwest's resolver supplies no
per-request deadline and does not invent another timeout budget.

Two independently prepared structures were compared: closure/result-owned Tokio
admission and a dedicated fixed worker service. The first was selected for its
single authority and smaller lifecycle surface; explicit worker ownership did
not justify startup/exit states or permanent threads for this count invariant.
Only the available model family reviewed the designs. The manual native-primitive
reproduction retained 128 exact hostname captures after caller cancellation
behind one held worker, then zero after drainage. It proves a lifetime gap, not
a production incident rate. Grounding, proposals, static review and reproduction
are retained for this session in `/tmp/reify-dns-ownership`.

The DNS increment deliberately left native IPv6 bracket normalization to the
separately verified correction below. Native duplex H3 uploads remain further work.

## Native IPv6 transport identity

The native cold-flight boundary now borrows one transport host from the validated
URL. Only a typed `Url::host()` IPv6 variant loses its serialization brackets;
DNS/IPv4 names remain unchanged. That same borrowed string goes to both system
resolution and Quinn's certificate server-name input. No allocation, URL rewrite,
new public type or resolver bypass for DNS names is introduced. Missing or
inconsistent host data returns ReifyError rather than relying on a panic.

HTTP authority remains `[::1]:port`; the complete original URL still feeds the
request URI and serialized origin/ticket key. Bare IPv6 parsing therefore uses
the existing literal path even when DNS admission is full, while TLS verifies
the actual IP SAN. A resolved IP never replaces a DNS certificate identity.
Ticket scoping and conservative early-data/replay policy stay authoritative.

The baseline `97e0dff` trusted public-client regression bootstraps H2 over real
IPv6 loopback, learns H3, then incorrectly returns H2 at zero DNS capacity. The
serialized bracketed host cannot take the literal bypass; OS primitive evidence
also rejects `[::1]` while resolving `::1`. The correction selects H3 and reuses
its actual connection with the same bracketed HTTP authority. A trusted wrong
IP SAN (`::2`) is rejected on both paths; the native handshake reaches the peer
and sends no application call or TCP replacement. Accepted anonymous IPv6 early
redial proves the original origin/ticket identity is usable after normalization.

The fixture's client-facing TCP/UDP legs use IPv6; its existing internal relay
and QUIC server use IPv4. This is not an IPv6-only host deployment claim. Ordinary
socket tests skip only known address/family unavailability; unrelated binding
failures fail. A pure classifier covers Windows, Linux/Android and Apple/BSD raw
address-family codes as well as typed errors, without claiming those platforms
were executed. The opt-in benchmark requires IPv6 and fails if it is unavailable.
Portable host cases always cover IPv6, mapped IPv6, IPv4, DNS/IDNA, TLS-name type,
malformed/missing hosts and unchanged URL/origin serialization.

A borrowed helper was chosen over a new typed DNS/TLS endpoint struct: one
consumer needs the distinction, while two stored views would add surface without
another invariant to enforce here. Static review found no production issue and
caught a Windows fixture-classification omission, corrected with a portable
classification test. Only the available model family reviewed this scope.
Grounding, failing evidence, review and final measurement artifacts are retained
for this session in `/tmp/reify-ipv6-identity`.

## Physically owned pending TCP establishment (2026-11-27)

A rooted HTTP/1.1 probe on `b41bddc` establishes a distinct lifetime: after three
checked public-client calls complete and the Client is dropped, a started spare
connector still completes TLS when its peer is released. It sends no extra HTTP
request. Hyper explicitly moves a started connector into a background task when
an idle pool checkout wins. That task owns its connector and Hyper pool without
Reify's exchange lease or origin record. A cold-cancellation control reaches
socket EOF normally. This proves lifetime separation, without establishing a
production incident, a count above any prior threshold, or indefinite retention.

A private generic Tower layer now follows the existing Reqwest connector
future. Every initial request-builder client and per-origin TCP client receives
it through the same factory. All default layers share one runtime-free process
semaphore with **256 pending establishment slots**. Admission uses
`try_acquire_owned` before invoking the inner connector; rejection starts no
physical connector and creates no admission waiter. Service readiness and
clones hold no reserved slots. The initial quota matches the scale of one
client's existing logical exchange limit; it is not a measured throughput or
memory optimum. Multiple clients contend without a fairness guarantee.

The admitted future declares its inner connector before its permit, preserving
owner-before-admission destruction on cancellation. On either Ready outcome it
explicitly destroys both before returning the unchanged result. A retained
completed wrapper therefore cannot retain residual connector captures after
making its slot reusable. Hyper's background transfer moves this same owner;
origin eviction and whole-Client drop do not reset the quota. Runtime task
cancellation destroys its async owner. Reqwest's existing connect timeout wraps
the layer and continues to bound background establishment independently of the
departed caller's possibly shorter exchange deadline.

The response remains Reqwest's exact opaque connection type. Its boxed inner
future is already Unpin, so this wrapper adds no future allocation, pinning
dependency or unsafe projection. Reqwest's configured-layer path does introduce
its existing type-erasure allocations compared with the unlayered baseline;
zero allocation overhead is not claimed. A separate Hyper/I/O-owning stack was
considered and rejected because it duplicates execution paths and migrates
mature Reqwest behavior to enforce a stronger live-I/O boundary than this
increment requires. The two source-grounded alternatives and synthesis are
retained in `/tmp/reify-tcp-ownership/decision.md` and its referenced candidates.

A ready H1/H2 pool checkout precedes connector submission, so warm reuse remains
available under full admission. A request racing a later pool return may still
fail fast. Both raw RequestBuilder `.send()` and public `execute` use this
physical gate; raw sends retain their documented lack of logical exchange/body
admission. The shared Reqwest error adapter walks at most 32 typed causes,
recognizing only the owner-defined DNS or TCP `CapacityExceeded` labels. Raw
sends preserve the typed cause in Reqwest's error; `execute` recovers the Reify
variant used for neutral local-pressure handling. Error strings are not used
for classification, and TLS/DNS failures retain their preceding semantics.
Existing original request/body deadlines, TLS roots and names, ALPN, proxy,
redirect/retry, credential, mutation and early-data replay policies still apply.

This count bounds pending connector operations for this linked transport
implementation across clients and runtimes. One operation may race multiple
addresses; it does not count raw sockets, bytes, kernel TIME_WAIT, subsequent
H1/H2 protocol-driver readiness, established/live/idle/draining connections, or
unrelated HTTP libraries. A DNS job surviving connector cancellation remains
charged to its separate physical DNS authority. A successful opaque connection
leaves this quota when establishment completes and retains existing pool rules.

Fourteen added normal regressions cover unpolled/canceled ownership, readiness,
retained success/error futures and drop order, concurrent service clones,
runtime shutdown, typed bounded/cyclic classification, real independent clients,
rooted post-eviction/client-drop TLS completion, background connect timeout,
cold cancellation/deadlines/socket EOF, warm H1/raw-send/H2 saturation, TLS
failure, and unchanged native H3 recovery. Socket tests use isolated instances
of the actual semaphore and production factory, never reset the singleton, and
own their child tasks for cleanup. See the verification and performance records
for final gates and matched cold/warm measurements. No universal live-socket or
production-performance guarantee follows from these fixtures.
