# Buffered response copy experiment, 7 December 2026

The ordinary buffered HTTP response path now moves the Bytes already returned by read_response. It previously copied the complete body into a Vec and wrapped that Vec in Bytes again. gRPC-Web still serializes its decoded envelope into a new buffer. Cache and response consumers continue to share Bytes.

An isolated conversion diagnostic checked 4 KiB, 256 KiB and 2 MiB inputs. The old operation requested one allocation equal to the body length. Moving Bytes requested zero allocations and retained the source pointer. This establishes the operation-level allocation saving. It does not count allocations inside the complete server.

The independent body-copy-only binary passed exact complete JSON/SSE record calls at 20, 400 and 4,000 rows, projection, GET MISS/HIT, POST no-store and separate gRPC-Web binary/text controls. Five alternating paired timing blocks showed overlapping full-call ranges, so no consistent latency improvement is established. Cold SSE uses a different incremental path and is a control. The body-copy result must not inherit the compactor's measured improvement.

See [the complete body-copy results](buffered-body-2026-12-07.json) and [shared experiment boundaries](records-2026-12-07.md). The source and build identities, raw samples and diagnostics remain at the recorded local evidence directory. Root integration runs the field-projection and gRPC protocol gates before committing this separate feature.
