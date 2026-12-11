# Production performance target

Use complete mixed API and document calls as the production target. Count useful
completions and failures before comparing latency. The current
[mixed fixture](production-mixed-2026-12-09.md) supplies reproducible synthetic
weights. Actual production weights and deployment latency budgets are not yet
available.

The [final cache experiment](cache-final-2026-12-09.md) proves that eight
simultaneous expired reads require one conditional validation instead of eight.
It does not establish an increase in sustainable production throughput. The
mixed release comparison exercises a different boundary and retains its own
frozen acceptance rule.

## Establish a production result

1. Measure the deployment's API/document ratio, response sizes, projection use,
   cache states and key reuse, transport, tenant/origin distribution and
   concurrency. Replace synthetic weights only in a newly versioned protocol.
   Preserve this campaign.
2. Set useful-output requirements, error budget and p95/p99 deadlines before
   measurement. Keep startup/discovery, warm mounted calls and long subscriptions
   as separate workloads.
3. Use an arrival schedule independent of response completion, with bounded
   queues. Count scheduled calls that cannot be offered, errors, refusals and
   timeouts. Use a separate load process or host and establish that it can supply
   the offered rate. The current closed-loop fixture cannot measure capacity.
4. Compare immutable builds in alternating pairs at the same workload and
   deployment settings. Test multiple offered rates. Define sustainable useful
   throughput as useful completions per second while meeting the declared error
   and latency budgets throughout a declared steady interval.
5. Target at least 5% higher sustainable useful throughput across five pairs,
   without a workload stratum violating its latency or correctness budget.
   Retain the current resource guards of at most 15% more CPU per useful call and
   no gateway RSS increase above both 15% and 16 MiB. Publish every pair and host
   observation. A smaller difference or a failed guard is inconclusive or a
   rejection.
6. Confirm the result in a deployment canary with the same useful-output, error,
   tail-latency and resource measurements. Name the traffic distribution and
   environment in any production claim.

## Priorities supported by this campaign

The mixed release comparison completed 12,000 HTTP replies, including 1,054
timeout tool errors. Every c8 and c32 batch failed useful-output and origin-count
checks. Failed requests did not appear in the origin ledger. Low sampled CPU
and waits near three seconds agree with the existing admission policy. Exact
queue occupancy and wait spans were not instrumented. The report retains all
failures and labels successful-call percentiles as conditional on success.

The [admission source](../../crates/reify-server/src/resilience.rs) currently
limits each tenant's origin bucket to 10 requests per second with burst 10, 64
waiters and a three-second queue budget. Each tenant owns its proxy and admission
state. Cache hits can avoid origin admission. The
[error mapping](../../crates/reify-server/src/handler.rs) presents an admission
deadline failure as an upstream timeout.

- Make local admission waiting and rejection observable separately from upstream
  connection and response time. Distinguish a local admission deadline in safe
  client diagnostics. This should precede CPU optimization or a rate change.
- Design an explicit tenant/origin admission policy from actual upstream limits.
  Measure queue fairness and burst behavior. Preserve bounded queues,
  Retry-After handling, circuit recovery and the rule against retrying mutations.
- Investigate the no-store SSE interval with transport-level evidence and an
  independent origin/load implementation. Both cache arms took about 62 ms with
  a 20 ms origin delay. Its cause remains unattributed.
- Keep the opt-in local Chromium checks distinct from manual timing benchmarks.
  Retain the demonstrated test owner-lifetime correction and original failed
  receipt. The corrected selection passes all three child cases with the
  unchanged cleanup deadline. Broader cancellation, physical process cleanup,
  TLS, WAN and subscription behavior need their own representative workloads.
