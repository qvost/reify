#!/usr/bin/env python3
"""Check cache metadata rejection and recovery through a real CLI gateway."""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time

from smoke_release import require, rpc


@contextmanager
def upstream_fixture(mode):
    lock = threading.Lock()
    state = {"armed": False, "requests": 0, "conditional": 0}
    body = (
        b"<!doctype html><html><head><title>Metadata fixture</title></head>"
        b"<body><main><h1>Metadata fixture</h1>"
        b"<p>The complete cache metadata fixture document.</p></main></body></html>"
    )

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            with lock:
                armed = state["armed"]
                n = state["requests"]
                conditional = self.headers.get("If-None-Match") == '"v1"'
                if armed:
                    state["requests"] += 1
                    state["conditional"] += int(conditional)
            self.send_response(304 if armed and conditional else 200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", "0" if conditional else str(len(body)))
            self.send_header("ETag", '"v1"')
            if not armed:
                policy = "no-store"
            elif n == 0 and mode != "initial_bytes":
                policy = "max-age=0"
            else:
                policy = "max-age=60"
            self.send_header("Cache-Control", policy)
            if armed and n < 2:
                if mode in ("fields", "replace"):
                    generation = 0 if mode == "replace" else n
                    for i in range(80):
                        self.send_header(
                            f"X-Private-{generation}-{i}", "private-upstream-value"
                        )
                else:
                    size = (
                        70_000 if mode == "initial_bytes"
                        else (30_000 if n == 0 else 40_000)
                    )
                    self.send_header(f"X-Private-{n}", "s" * size)
            self.end_headers()
            if not conditional:
                self.wfile.write(body)

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/{time.monotonic_ns()}", state, lock
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=5)
        require(not worker.is_alive(), "metadata fixture did not stop")


@contextmanager
def gateway(binary):
    with tempfile.TemporaryDirectory(prefix="reify-cache-metadata-") as directory:
        directory = Path(directory)
        environment = {k: v for k, v in os.environ.items() if not k.startswith("REIFY_")}
        environment.update(
            {
                "REIFY_PROFILE_DIR": str(directory / "profiles"),
                "REIFY_CHROMIUM_PATH": str(directory / "missing-chromium"),
                "NO_COLOR": "1",
            }
        )
        with (directory / "gateway.log").open("w+", encoding="utf-8") as log:
            process = subprocess.Popen(
                [str(binary), "--color", "never", "serve", "--host", "127.0.0.1",
                 "--port", "0"],
                cwd=directory,
                env=environment,
                stdout=log,
                stderr=log,
            )
            try:
                endpoint = None
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    log.seek(0)
                    output = log.read()
                    match = re.search(r"http://127\.0\.0\.1:[0-9]+/mcp", output)
                    if match:
                        endpoint = match.group(0)
                        break
                    require(
                        process.poll() is None,
                        f"gateway exited before readiness: {output}",
                    )
                    time.sleep(0.05)
                require(endpoint, "metadata gateway readiness timed out")
                yield endpoint, process
                require(process.poll() is None, "gateway exited during metadata checks")
            finally:
                process.terminate()
                try:
                    process.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
                    raise ValueError("metadata gateway did not stop after termination")
            if os.name != "nt":
                require(
                    process.returncode == 0,
                    f"metadata gateway shutdown returned {process.returncode}",
                )
            log.seek(0)
            output = log.read()
            require(
                "private-upstream-value" not in output,
                "upstream header value leaked to logs",
            )
            require("x-private-" not in output.lower(), "header name leaked to logs")


def check_case(endpoint, process, mode, accept):
    with upstream_fixture(mode) as (url, state, lock):
        mounted = rpc(
            endpoint, "tools/call",
            {"name": "reify", "arguments": {"url": url, "fresh": True}}, 1,
        )
        require(mounted["result"]["isError"] is False, "metadata fixture mount failed")
        token = mounted["result"]["structuredContent"]["mount"]
        with lock:
            state["armed"] = True

        def call(request_id):
            require(process.poll() is None, "gateway exited before a metadata call")
            result = rpc(
                endpoint, "tools/call", {"name": "read_document", "arguments": {}},
                request_id, token, accept,
            )["result"]
            encoded = json.dumps(result)
            require("private-upstream-value" not in encoded, "header value leaked to result")
            require("x-private-" not in encoded.lower(), "header name leaked to result")
            return result

        def healthy(result, expected_cache):
            require(result["isError"] is False, f"metadata call failed: {result}")
            require(
                result["_meta"]["reify/cache"] == expected_cache,
                f"expected cache {expected_cache}: {result}",
            )
            require(
                "The complete cache metadata fixture document." in json.dumps(result),
                "incomplete document",
            )

        first = call(2)
        healthy(first, "MISS")
        second = call(3)
        if mode in ("fields", "bytes"):
            require(second["isError"] is True, "excessive merged metadata was not rejected")
        elif mode == "initial_bytes":
            healthy(second, "MISS")
            for result in (first, second):
                hint = result["_meta"]["reify/cacheHint"]
                require(hint["ttlMs"] == 0, "oversized metadata advertised freshness")
                require(
                    hint["revalidateInBackground"] is False,
                    "oversized metadata advertised SWR",
                )
        else:
            healthy(second, "HIT")
            require(
                first["content"] == second["content"],
                "revalidation changed the stored body",
            )
        recovered = call(4)
        healthy(recovered, "HIT" if mode == "replace" else "MISS")
        hit = call(5)
        healthy(hit, "HIT")
        require(
            recovered["content"] == hit["content"], "cache hit changed the recovered body"
        )
        expected_calls = 2 if mode == "replace" else 3
        expected_conditional = 0 if mode == "initial_bytes" else 1
        with lock:
            require(
                state["requests"] == expected_calls, f"unexpected dispatch count: {state}"
            )
            require(
                state["conditional"] == expected_conditional,
                f"old validator survived eviction: {state}",
            )
        return {
            "mode": mode, "accept": accept, "checked_upstream_calls": expected_calls,
        }


def smoke(binary):
    binary = Path(binary).resolve(strict=True)
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    cases = []
    with gateway(binary) as (endpoint, process):
        for mode, accept in (
            ("fields", "application/json"),
            ("fields", "text/event-stream"),
            ("bytes", "application/json"),
            ("initial_bytes", "application/json"),
            ("initial_bytes", "text/event-stream"),
            ("replace", "application/json"),
        ):
            cases.append(check_case(endpoint, process, mode, accept))
    require(
        hashlib.sha256(binary.read_bytes()).hexdigest() == digest,
        "CLI changed during the smoke check",
    )
    return {
        "artifact_sha256": digest,
        "cases": cases,
        "checked_upstream_calls": sum(case["checked_upstream_calls"] for case in cases),
        "shutdown": "clean",
        "errors": 0,
        "scope": "real CLI document tools over JSON and SSE; discovery calls excluded from counts",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(smoke(args.binary), sort_keys=True))


if __name__ == "__main__":
    main()
