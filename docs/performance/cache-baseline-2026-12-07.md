# Response cache baseline

Forty-one real loopback HTTP MCP checks passed exact complete visible/structured output, schema, cache metadata and request-count oracles. All processes exited zero with empty stderr. Every fixture explicitly joined both listeners with zero active exchanges; every outer process was reaped with an empty process group. Source, fixture, tools and immutable executable hashes stayed unchanged. No latency or allocator diagnostic was collected.

| Case | Observed upstream work |
| --- | --- |
| Cold, eight gated callers | Eight GETs and eight simultaneous origin exchanges, then a final HIT without another GET. |
| Fresh, eight callers | One seed GET, then all HITs. |
| Expired validation, eight gated callers | One seed plus eight conditional GETs. Complete 304-derived HITs, then fresh HIT. |
| No-store, private, unsafe Vary, Set-Cookie | One GET/MISS per caller, zero reusable TTL. |
| Stale while revalidate | One seed plus one gated conditional refresh. All callers returned STALE while refresh was held. |
| Conflicting 304 ETag | Tool error without structured content, then unconditional MISS and HIT. Three GETs, one conditional including seed. |
| Mutation epoch | Two writes. Old initiating read could finish, but could not fill the later epoch. Next generation-two MISS then HIT. |
| SSE body cancellation | Consumer dropped after a 128-byte prefix. Producer cancellation observed. No partial fill; subsequent complete MISS then HIT. |

Cold/fresh/validate/expired/no-store/SWR/private/vary/cookie cases ran at concurrency one and eight over JSON and SSE. Mismatch and mutation ran over both encodings; cancellation used SSE. Validate and expired are two names for the same implemented validator scenario. Empty 304 producer completions do not imply full payload transfers. Small ungated uncacheable controls observed peak origin occupancy one despite eight tasks.

This establishes duplicate dispatch in the gated cold and expired baseline fixtures. It does not establish a latency benefit from coalescing, cache-lock cost, allocator cost or transport occupancy. SWR producer completion is not cache-publication evidence; no post-refresh HIT was asserted. Private response policy is not tenant/auth isolation. Mutation checks cache-fill epochs, not linearizable reads or rollback. Successful cleanup does not establish failed-process cleanup under an abort profile.

The executable was built from pinned d6c5534 plus the unchanged fixture using release, offline, locked, two jobs and a dedicated target. Runtime-supplied provenance fields establish claim consistency; the separate Cargo/source/tool receipts bind the actual build. Snapshot SHA-256 is `551998a0fdefd3d50764e08cb9572862d4d5d46ffbe4e59647e2bec517c303bb`.

A bounded expired-entry gate remains an isolated candidate. Cold coalescing, detached fills and broad transport changes are deferred. Gate-exit and response-publication checks cannot guarantee revocation of an ETag already waiting in downstream admission. No candidate is integrated from these baseline results.

[Complete slot counts, cleanup and receipt hashes](cache-baseline-2026-12-07.json). Original evidence lives under `/home/qvost/.local/share/reify-performance/cache-attribution-check-01`, `02` and `03`; historical files remain unchanged.
