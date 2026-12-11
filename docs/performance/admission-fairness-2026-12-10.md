# Fair upstream admission

Upstream admission now grants token access in FIFO order within each origin and
tenant proxy. A new caller cannot take a refilled token before an older queued
caller. The admission turn ends before upstream execution, so admitted requests
can perform network I/O concurrently.

The prior loop gave each waiting call its own refill timer. After the initial
burst, a newly polled call could consume each token before an older timer resumed.
A paused-clock test through the real `Resilience::admit` path reproduced 29 such
overtakes. The oldest healthy call failed with `upstream admission deadline
exceeded` after 2,900 ms, without making an upstream request. With FIFO admission,
the same call receives the first refill at 100 ms with zero overtakes. These clock
values describe a deterministic correctness test, not a performance comparison.

The correction adds one Tokio mutex per origin. The existing 64-waiter semaphore
is acquired before the FIFO mutex. A single queue deadline bounds both mutex
acquisition and token waiting. Cancellation at any queue position returns its
permit and passes the turn without consuming a token. Returning an error also
releases the turn.

Production policy stays at a maximum of 10 requests per second with a burst of
10, a 3 second admission budget, and a maximum 20 second request budget. Adaptive
backoff, Retry-After deferral and circuit recovery keep their existing bounds.
Queue overflow and calls that cannot be admitted within their deadline still
return errors. FIFO scheduling prevents starvation; it does not promise success
for an overloaded origin.

Focused checks cover recurring newcomers, cancellation at the head and middle,
queue overflow, shorter request deadlines, a shared queue budget across both
waits, circuit rejection and independent origin and tenant admission state.
HTTP checks cover complete distinct replies and exact origin counts at
concurrency 1, 8 and 32 with two independent proxy scopes. A response barrier
requires eight requests to reach the same origin before any response starts.
Existing retry, body completion, credential expiry and circuit contracts remain
part of the focused check set.

This change does not establish a speedup or zero errors in the full frozen mixed
workload. The campaign's regression and measurement lanes verify that integrated
workload separately, with the existing production release profile and strict
output and origin-count checks.
