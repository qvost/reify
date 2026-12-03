# Reify for Python

PyO3/maturin source scaffold for the actual Reify compiler and HTTP transport.
The package imports as `reify`; its distribution name is `shaligram-reify`.
No server, browser, subprocess, or network connection is needed for compilation.

Build from the repository root with Rust and CPython 3.10 or later:

```sh
python3 -m venv /tmp/reify-python
. /tmp/reify-python/bin/activate
python -m pip install maturin==1.16.0
maturin build --locked --release --manifest-path bindings/python/Cargo.toml --out /tmp/reify-wheels
python -m pip install /tmp/reify-wheels/*.whl
```

```python
import json
import reify

target = json.loads(reify.normalize_target_json("https://example.com", " Read docs "))
key = reify.cache_key(target["url"], target["goal"])
schema = json.loads(reify.induce_schema_json('[{"id":1},{"id":2,"name":"Reify"}]'))
catalog = json.loads(reify.synthesize_json(target["url"], "[]", target["goal"]))

with reify.HttpClient(timeout_ms=20_000, connect_timeout_ms=5_000) as client:
    response = client.request("GET", "https://example.com")
    print(response.status, response.protocol, len(response.body))
```

The existing `_json` functions exchange UTF-8 JSON strings without converting
large integers through floating point. `normalize_target`, `induce_schema`,
`synthesize`, `compile_workflow`, `execute_workflow`, and `render_request` accept Python values and
return dictionaries. `PreparedPlan` and `PreparedSession` accept either tool JSON
or a dictionary. Header arguments also accept dictionaries or lists of pairs.

`parse_document_markdown`, `parse_document_links`, and `parse_document_contacts`
extract an explicit HTML string without network access. `lookup_profile` returns
embedded profile metadata and compiled tools, or `None`; `list_profiles` returns
embedded profile summaries.

`probe` returns metadata from one public HTML request. `probe_and_synthesize`
also returns standard document tools. Both accept `timeout_ms`, defaulting to
5,000 ms with a maximum of 20,000 ms. `execute_workflow` accepts a compiled
workflow, arguments, optional origin-scoped credentials, and a `timeout_ms`
of at most 20,000 ms. Their `_json` forms return JSON strings.

Compiler calls and synchronous HTTP requests release the GIL. In asyncio code,
use `await client.request_async(...)` or `await session.call_async(...)`.
`synthesize_async`, `induce_schema_async`, `compile_workflow_async`,
`execute_workflow_async`, `probe_async`, `probe_and_synthesize_async`, and
`render_request_async` run the corresponding dictionary helper in a worker.
Cancelling an await does not stop accepted native work; the HTTP request's
original whole-exchange timeout still applies. An accepted workflow can continue
through later steps within its original invocation deadline.

Both clients and prepared sessions support `with` and `async with`, closing on
exit. Responses retain raw `body` bytes and provide `text(encoding="utf-8")`
and `json()` decoding methods. Prepared sessions validate declared output schemas
and cache only eligible anonymous GET responses with explicit freshness.

The wheel contains an `abi3` extension, stubs, and `py.typed`. The supported
scaffold targets standard GIL-enabled CPython, not PyPy, subinterpreters, or
free-threaded CPython. Use multiprocessing `spawn` or fork followed by `exec`.
Calls in a child inheriting an imported binding via `fork` fail before touching
inherited runtime or pool locks. Do not use or finalize inherited clients in
such a child; initialize the module after `exec` instead. Requests made from an
embedded foreign Tokio runtime are rejected; dispatch from a Python worker
thread in that embedding scenario.

See the repository's [shared binding contract](../README.md) for every function,
error code, limit, credential policy, supported scope, and verification command.
