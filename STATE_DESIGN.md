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
compilation keys authenticate users; each server/store still represents one
trusted principal. A valid historical token with no fresh installed app follows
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
not custom detached tasks or physical browser reaping after probe cancellation.
Healing still independently owns up to two jobs and 64 queued observations.
Store preparation requires its separate next admission increment.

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

## Next bounded increments

These are planned work, not guarantees of the completed increments:

1. Bound current store-owned generations and preparation candidates through
   publication. Make all public writes fallible, without an unchecked preload
   path. Atomically install fresh domain output and retire its exact document;
   preserve retained preparation errors, snapshots and both recovery CAS checks.
2. Reserve bounded active/cooling authority state for recovery and include
   preparation in its deadline. Queued observations currently carry keys; the
   expected generation is captured at dequeue, not at the original failed call.

Chosen count defaults will be explicit initial policy, not measured production
SLAs. Caller-held Arcs/clones, arbitrary payload sizes, custom detached builder
internals, and physical browser reaping require separate guarantees. Removing
identity maps alone does not bound store residency or whole-process memory.
