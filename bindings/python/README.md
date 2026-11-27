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

Compiler functions exchange explicit UTF-8 JSON strings. `json.loads`/`dumps` is
the caller's choice; the native ABI does not round large JSON integers through
a floating-point conversion. Compiler calls and synchronous HTTP requests release
the GIL. Use `await asyncio.to_thread(client.request, "GET", url)` in an asyncio
application. Cancelling that await does not stop the accepted native request;
its original whole-exchange timeout still applies.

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
