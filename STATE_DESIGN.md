# Bounded server state

## Problem

Mount identity, current application residency, and compilation work have different
lifetimes. Tokens are documented as stable for a cache key throughout a server's
lifetime, including healing (`crates/reify-server/README.md`; original contract
in `ea84173`). Forgetting expired key/token pairs would break that promise.
Keeping the old bidirectional registry forever makes identity retention grow
with every distinct historical target, even after all applications are removed.

Immutable app/prepared snapshots and pointer-checked recovery serve a different
purpose: requests finish on the generation they captured, while invalidation or
a newer write defeats a late healer. Those ownership rules remain authoritative.

## Usage

The caller continues to treat a token as an opaque string. Public mount and
snapshot signatures stay the same; construction still needs no async runtime.
Store writes now return `Result`: embedded callers must handle admission failure.

```rust,ignore
let first = server.mount(target.clone()).await?;
server.store().invalidate(&first.key).await;
let second = server.mount(target.clone()).await?;
assert_eq!(first.token, second.token);

let refreshed = server.mount_fresh(target).await?;
if refreshed.key == second.key {
    assert_eq!(refreshed.token, second.token);
}

// Clients keep sending the returned string verbatim, in either transport.
let params = serde_json::json!({"_meta": {"reify/mount": second.token}});
```

## Implemented shape: constant-size identity

`mount_token.rs` privately owns `MountTokens { secret: [u8; 32] }` and only three
operations: construct a server namespace, issue a token for a `CacheKey`, and
resolve a token to `Option<CacheKey>`. `State` owns this value instead of both
registry maps. No historical key, token, app, or credential is retained by it.
`CacheKey::from_bytes` restores the authenticated digest without hashing again;
that constructor by itself authenticates nothing.

The current token is `r1.` followed by canonical unpadded base64url encoding of
the 32-byte digest and its complete 32-byte keyed BLAKE3 tag: **89 bytes**. This
is an implementation format, not a client parsing contract. A domain-separated
BLAKE3 derivation over two independent OS-backed UUID v4 values creates the
server secret, using the existing randomness source. Clones share their State;
independently constructed servers use independent namespaces.

Resolution rejects wrong width/version before decoding, decodes into a fixed
stack buffer, and compares the complete tag using BLAKE3 `Hash`'s constant-time
comparison. The pinned base64 engine rejects padding, alternate alphabets, and
nonzero unused bits. No mutable registry or lock participates in identity lookup.
The codec allocates the returned token string; it retains only its secret.

The digest is public routing data, not encrypted credentials. Neither tokens nor
compilation keys authenticate users. Each tenant now owns an independent State,
store, token secret, proxy/cache and recovery coordinator; gateway identity is
resolved before entering that State. See [tenant isolation](TENANCY.md) for scoped
bearers, the shared compilation/preparation admission and partition limits.
A valid historical token with no fresh installed app follows
the existing expired-mount error path. It does not retain or resurrect an app.
Document-first/domain-fallback lookup, domain-key gates, fresh/live compilation,
generation-bound schemas/auth/exports, and healing CAS are unchanged.

This interface hides encoding, namespace creation, bounded parsing, and tag
verification behind the existing routing boundary, per boundary-discipline.
Identity is derived from its one owner rather than synchronized across indexes.

## Implemented shape: bounded mount work

`admission.rs` owns `CompilationAdmission`: a 32-permit semaphore and the weak
domain-key gate map. `enter(key)` tries to claim capacity before retaining a gate
or waiter, then returns an opaque guard holding both the actual async mutex guard
and its permit. The guard spans building, preparation, publication and result
selection. Failure, timeout and cancellation drop it. There is no admission wait
queue in front of those 32 permits; excess cold/fresh work returns the existing
`ReifyError::CapacityExceeded`. MCP bootstrap retains its sanitized tool-error
response. The count is initial policy, not a production sizing claim.

Ordinary warm lookup precedes admission. Accepted same-key waiters retain one
gate identity and recheck freshness; separate fresh requests still rebuild live.
Existing live-gate lookup stays scan-free. New-gate creation prunes dead weak
entries; with every owner/waiter holding admission, retained gate entries never
exceed the admitted high-water count of 32. Gate release precedes permit release.
No participant counter, registry mutation during Drop, or live-gate eviction is
needed. The weak-map shape from the alternate design supplies a smaller interface
than the primary sketch's explicit participant ledger.

The production server and CLI builders own their two-slot build permits across
probing and transfer them into blocking synthesis. Started synthesis therefore
stays charged when its caller/JoinHandle is canceled. The private server helper
encodes that transfer; signal-based tests hold actual blocking work through
awaiter cancellation and worker panic. This bounds built-in synthesis ownership,
not custom detached tasks. Physical browser ownership has its separate shared
registry described below.
Healing still independently owns up to two jobs and 64 queued observations.

## Implemented shape: store residency and preparation

One shared `StoreInner` owns the installed-generation map, its capacity, and its
preparation semaphore. Defaults are **1,024 installed rows** and **four admitted
preparation candidates**, shared by every store clone and trusted preload path.
`ServerStore::with_limits(NonZeroUsize, NonZeroUsize)` accepts explicit positive
limits and returns an error for preparation counts above Tokio's supported
semaphore maximum. `ReifyServer::with_builder_and_store` accepts that trusted
store. These constructors still need no async runtime.

`insert` now returns `Result<(), ReifyError>`; `replace_if_current` returns
`Result<bool, ReifyError>`. An obsolete recovery write is `Ok(false)`, distinct
from admission failure. All in-repository callers handle the result, including
preload fixtures and recovery. There is no infallible bypass. At residency
capacity, new keys fail without evicting a live app; same-key replacements and
expired-row reclamation can proceed. Public trusted preloads continue accepting
stale generations and retaining ordinary preparation-validation errors. An
actual blocking-worker failure instead returns an error and keeps the incumbent.

`PreparedCandidate { entry, permit }` owns admission from before preparation
through publication or destruction. A non-profile blocking closure returns the
permit inside its result, so cancellation cannot release still-queued/running
work. Ready candidates keep the permit while waiting for the writer lock. The
entry drops before its permit. No unpublished entry clone escapes to the caller:
publication borrows the candidate, and successful install returns its generation
only after commit. Embedded profile preparation keeps its existing fast path.
Excess preparation work fails immediately rather than retaining another queue.
Ordinary fresh reads do not acquire preparation admission.

Publication performs its expected-pointer check, expiry reclamation, capacity
calculation, optional document retirement and insertion under one write lock.
Fresh domain output can credit retirement of its exact document row even when
the store is full. Admission rejection never removes that live document first.
Both recovery pointer checks remain, so invalidation/newer publication defeats a
late prepared candidate. Retired/rejected schema graphs drop after unlocking.

Mount selection retains an internal receipt for the exact `StoredApp` generation.
Document-first/domain-fallback lookup uses one read guard; successful install
returns the committed generation directly. Bootstrap obtains its definitions and
metadata from that receipt, and the public library converts it to the existing
`MountedApp`. A later preload/heal/invalidation cannot change an already-selected
receipt's fresh app or definitions. New invocations still select current state.

These are store-owned row/candidate counts. Caller-held snapshots, clones,
request receipts, unpolled future inputs and arbitrary schema/auth bytes can
retain more memory. No whole-process byte cap or arbitrary custom-task bound is
claimed. Full-capacity publication still scans at most the configured resident
map to reclaim expiry; its measured cost is recorded separately from one-row
churn in `PERFORMANCE.md`.

## Implemented shape: recovery authority reservations

Recovery's 64-event queue and two jobs now share a separate finite authority
registry: **256 active/cooling rows** in total. A new authority claims its row
before a job is spawned; completion transitions that same row to Cooling.
Expired cooling rows can be reclaimed, while active and unexpired cooling rows
are never evicted to admit another authority. Known active/cooling lookups are
scan-free, and an expired known authority can reuse its own slot. Unknown or
duplicate completion cannot insert a row or extend an existing cooldown.

The registry replaces both the unbounded recent map and the active-domain set.
The at-most-two task identities supply active-key deduplication and map both
normal and failed job completion to the reserved authority. Authority scope
remains canonical host/explicit port, excluding goal, path and scheme. Full state
drops best-effort recovery observations; foreground failure handling and mutation
non-replay are unchanged. `submit(true)` means queued, not guaranteed admission.

The cooperative 45-second timeout encloses the entire build/validation/fallible
CAS pipeline, including preparation and publication. Started blocking work is
not killed: builder/store permits stay in the actual workers/results, while
canceled async jobs cannot publish those results afterward. Signal-driven tests
hold the real blocking pool, advance virtual time, prove new logical jobs start,
and verify incumbent generations again after the detached workers drain. Panic
identity tests use unwinding; production's panic-abort setting is not panic
recovery. Synchronous non-yielding custom code cannot be preempted by Tokio.

## Implemented shape: observation generation evidence

Both internal drift reporters, buffered WireRpc completion and SSE completion,
call `submit_observed(event, &generation)`. The private queue stores only a key
and optional weak generation evidence. A delayed observation must upgrade and
pointer-match the installed generation before authority admission or builder
entry. Replacing a generation, or invalidating and remounting the same key,
therefore discards old evidence without spending an authority reservation.
Both later preparation/publication pointer checks still apply once admitted.
An expired but still-installed observed generation remains eligible for recovery.

Weak queue evidence retains the Arc control block, not the obsolete app's
credential/schema graph. Public event status/reason payloads are discarded during
projection because the worker does not use them. This bounds the retained record
shape in the 64-item queue; it does not bound caller inputs or process memory.
`submit_observed(true)` means queued, not admitted or guaranteed to rebuild.

The public `submit(event)` remains explicit manual recovery: its record has no
generation evidence and selects the current generation at dequeue. Existing enum
constructors, detection and manual submission are compatible. Both methods use
the same lazy startup and nonblocking queue path; no runtime, a closed queue or
a full queue returns false. Real loopback HTTP tests exercise both internal
reporters and verify the exact queued generation, in addition to worker race tests.

## Implemented shape: fresh compiler publication

Private `Publication` distinguishes trusted preload, compilation with optional
document retirement, and recovery with an expected generation. Callers cannot
combine retirement and recovery fencing through independent optional arguments.
Public `insert` deliberately accepts trusted stale input, while compilation and
recovery reject an already-expired result before preparation. An obsolete
recovery still returns `Ok(false)` before result validation or admission.

Strict publication rechecks the candidate's current TTL/credential lifetime
under the writer immediately before replacing its target or retiring its exact
document. Preparation and writer contention cannot bypass that check. Rejection
preserves live incumbent/document generations; unrelated expired-row reclamation
retains its existing behavior. A stale expected app can be recovered with a fresh
result. The old mount error check after publication is removed: validity is
decided before commit, with no rollback that could overwrite a newer generation.
A finite-lived result can naturally expire after successful publication.

Regression tests first reproduced expired cold rows being installed and expired
fresh results replacing usable incumbents. The completed tests cover TTL=0,
elapsed monotonic TTL, past/boundary credential expiry, held-writer publication,
CAS precedence, trusted stale imports, worker retry after cooldown and sanitized
MCP errors. Late-expired prepared candidates are constructed explicitly at the
publication boundary; virtual Tokio time is not treated as a clock for
`std::Instant` or UTC credential expiry.

## Implemented shape: physical browser ownership

One runtime-independent `Registry` owns a mutex-protected active/quarantined
count and a completion condition variable. Its shared initial limit is **64**
startup/process/reaper reservations, covering explicit public launches and
automatic discovery. A private non-Clone `Lease` reserves before `spawn_blocking`,
moves into that actual closure, then follows the child and reaper. Cancellation,
queued work and runtime shutdown cannot release admission ahead of their owner.
Full admission returns the existing typed local capacity error without queueing.

Startup owns `ProcessOwner` and its endpoint receiver; a ready `ChromiumProcess`
owns that guard and a mandatory `Url`. This two-phase shape removes the former
optional-endpoint expect. The guard transfers one `ReapTask` into a fallible
native reaper thread; task destruction also performs synchronous cleanup when
native thread creation fails. Stderr-reader thread creation is fallible too.

The reaper preserves the 500ms SIGTERM grace, final process-group signal before
leader wait, stderr join and profile deletion. The lease is the last field to
drop. Failed child wait, reader join or profile deletion quarantines one slot
until process restart; already-absent profiles are clean. This rejects future
work rather than allowing uncertain cleanup to accumulate without a count bound.
There is no public quarantine reset. Other slots remain reusable.

`wait_for_cleanup` now waits on completion notifications and includes queued
startup, live children, reader joins and reapers. Timeout preserves owners;
poison and quarantine return errors. Admission/wait need no Tokio runtime, while
lease destruction recovers poisoned storage solely to release and notify without
a second panic. Callers must stop new launches and drop owners before waiting;
this is a process-exit hook, not an admission-closing shutdown operation.

The selected global registry covers built-in and direct public callers without
adding a separate per-engine pool or aggregate tracking map. Sixty-four is an
explicit initial count policy, not measured production sizing. Escaped process
groups and arbitrary browser RSS/threads are outside the guarantee. An escaped
descendant holding stderr can retain a slot indefinitely; cleanup waiting times
out and admission stays bounded. Real Linux native-failure, filesystem-error and
reader-completion fixtures exercise these paths. A public canceled queued-launch
regression fails on the preceding implementation before passing with this owner.

## Synthesis decision

Two complete design passes compared a finite retained UUID directory with
stateless authenticated identity. The stateless design is the base: it removes
both unbounded identity maps without imposing permanent rejection after a fixed
number of historical targets. The retained-directory alternative also needed
provisional reservations shared with trusted preload admission to avoid bypasses.
Its shorter wire token did not justify that lifecycle and operator policy.

The comparison scored compatibility, single ownership, interface depth,
implementable increments, and regression/measurement coverage: 17/20 for the
stateless base and 14/20 for the retained-directory design. Both passes used the
available model family; no different-family judge was available. No independent
model-family consensus or external cryptographic audit is claimed.

From the retained-directory design, carry forward closure-owned work permits,
explicit count-versus-byte guarantees, and expensive destruction after unlocking.
Do not add a custom cipher, a second token index, new overload variants, or a
general background supervisor merely to replace identity retention.

## Tradeoffs and verification

We accept longer tokens and a keyed hash per issue/resolve in exchange for
constant identity state and lifetime stability without an all-time key limit.
Tests cover exact digest round trips, every payload byte, noncanonical encodings,
invalid versions/widths, independent servers, clones, invalidation, expiry,
successful fresh replacement, historical churn, and all listing namespaces.
Existing document and healing tests continue exercising the same token path.
Performance and full gate results are recorded in `PERFORMANCE.md` and
`VALIDATION.md`; `examples/mount_churn.rs` exercises real publication/prepared
lookup/invalidation rather than only the codec.

## Remaining scope

The staged identity, compilation, store, recovery and physical browser owner
counts are implemented. Chosen defaults remain initial policy, not measured
production SLAs. Caller-held Arcs/clones, arbitrary payload sizes, custom detached
builder internals and escaped process groups require separate guarantees. These
owner counts do not establish a whole-process memory limit. Further changes need
fresh grounding and their own regression and measurement scope.
