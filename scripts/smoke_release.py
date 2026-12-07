#!/usr/bin/env python3
"""Exercise an installed CLI and its real loopback MCP route without Chromium."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
PROTOCOL = re.search(
    r'PROTOCOL_VERSION: &str = "([^"]+)"',
    (ROOT / "crates/reify-core/src/mcp/mod.rs").read_text(encoding="utf-8"),
).group(1)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def rpc(endpoint, method, params, request_id, mount=None, accept="application/json"):
    params = dict(params)
    params["_meta"] = {
        "io.modelcontextprotocol/protocolVersion": PROTOCOL,
        "io.modelcontextprotocol/clientCapabilities": {},
    }
    if mount:
        params["_meta"]["reify/mount"] = mount
    headers = {
        "Content-Type": "application/json",
        "Accept": accept,
        "MCP-Protocol-Version": PROTOCOL,
        "Mcp-Method": method,
    }
    if method == "tools/call":
        headers["Mcp-Name"] = params["name"]
    payload = {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
    request = urllib.request.Request(
        endpoint, data=json.dumps(payload).encode(), headers=headers, method="POST"
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        response = opener.open(request, timeout=10)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        body = response.read(1024 * 1024 + 1)
        require(len(body) <= 1024 * 1024, "MCP smoke response exceeds 1 MiB")
        if accept == "text/event-stream":
            events = [
                line[5:].strip()
                for line in body.decode().splitlines()
                if line.startswith("data:")
            ]
            require(len(events) == 1, "expected one SSE result event")
            value = json.loads(events[0])
        else:
            value = json.loads(body)
    require(value.get("jsonrpc") == "2.0", "missing JSON-RPC version")
    require(value.get("id") == request_id, "mismatched JSON-RPC request ID")
    return value


def exercise_gateway(endpoint):
    """Mount an embedded plan, check JSON and SSE, and reject invalid input."""
    listing = rpc(endpoint, "tools/list", {}, 1)
    require(
        [tool["name"] for tool in listing["result"]["tools"]] == ["reify", "reify_call"],
        "unexpected bootstrap catalog",
    )
    mounted = rpc(
        endpoint,
        "tools/call",
        {
            "name": "reify",
            "arguments": {
                "url": "https://news.ycombinator.com",
                "goal": "search stories",
            },
        },
        2,
    )
    require(
        not mounted.get("result", {}).get("isError"), "embedded profile mount failed"
    )
    token = mounted["result"]["structuredContent"]["mount"]
    require(isinstance(token, str) and token, "mount token missing")
    mounted_listing = rpc(endpoint, "tools/list", {}, 3, token)
    tools = mounted_listing["result"]["tools"]
    require(
        {tool["name"] for tool in tools} == {"reify", "reify_call", "search_stories"},
        "unexpected mounted tools",
    )
    require([tool["name"] for tool in tools[:2]] == ["reify", "reify_call"],
            "built-ins must precede compiled tools")
    search = next(tool for tool in tools if tool["name"] == "search_stories")
    require(
        search["inputSchema"]["properties"]["q"]["type"] == "string",
        "profile schema changed",
    )
    invalid = rpc(
        endpoint,
        "tools/call",
        {
            "name": "search_stories",
            "arguments": {"q": 7},
        },
        5,
        token,
    )
    require(
        invalid.get("error", {}).get("code") == -32602,
        "invalid input was not rejected before execution",
    )
    invalid_dispatch = rpc(endpoint, "tools/call", {"name": "reify_call", "arguments": {
        "mount": token, "tool": "search_stories", "arguments": {"q": 7}}}, 12)
    require(invalid_dispatch.get("error", {}).get("code") == -32602,
            "dispatcher did not enforce compiled input schema")
    resources = rpc(endpoint, "resources/list", {}, 6, token)
    require(
        isinstance(resources["result"]["resources"], list), "resource listing failed"
    )
    prompts = rpc(endpoint, "prompts/list", {}, 7, token)
    require(isinstance(prompts["result"]["prompts"], list), "prompt listing failed")
    streamed = rpc(endpoint, "prompts/list", {}, 4, token, "text/event-stream")
    require(
        streamed["result"]["prompts"] == prompts["result"]["prompts"],
        "JSON and SSE catalogs differ",
    )
    return {"requests": 8, "mounted_tool": "search_stories", "network_discovery": False}


@contextmanager
def document_fixture():
    """Supply an actual local upstream for discovery and compiled HTTP execution."""
    state = {"requests": 0}
    lock = threading.Lock()
    body = b"<!doctype html><html><head><title>Release fixture</title></head><body><main><h1>Release fixture</h1><p>Reify packaged transport returned this complete fixture document.</p></main></body></html>"

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            with lock:
                state["requests"] += 1
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/", state
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=5)
        require(not worker.is_alive(), "document fixture did not stop")


def exercise_document(endpoint, url, state):
    mounted = rpc(
        endpoint,
        "tools/call",
        {
            "name": "reify",
            "arguments": {"url": url, "fresh": True},
        },
        8,
    )
    require(
        not mounted.get("result", {}).get("isError"),
        "live document mount failed without Chromium",
    )
    token = mounted["result"]["structuredContent"]["mount"]
    before = state["requests"]
    require(before >= 1, "live discovery did not reach the local fixture")
    result = rpc(
        endpoint,
        "tools/call",
        {
            "name": "read_document",
            "arguments": {},
        },
        9,
        token,
    )["result"]
    require(not result.get("isError"), "compiled document call failed")
    require(
        "Reify packaged transport returned this complete fixture document."
        in json.dumps(result),
        "compiled document result is incomplete",
    )
    require(
        state["requests"] == before + 1,
        "compiled call must reach its upstream exactly once",
    )
    for request_id, accept in [(10, "application/json"), (11, "text/event-stream")]:
        dispatched = rpc(endpoint, "tools/call", {"name": "reify_call", "arguments": {
            "mount": token, "tool": mounted["result"]["structuredContent"]["primaryToolName"],
            "arguments": {}}}, request_id, accept=accept)["result"]
        require(not dispatched.get("isError") and dispatched["content"] == result["content"],
                "dispatch without routing metadata did not preserve useful JSON/SSE output")
    require(state["requests"] == before + 3, "dispatcher repeated or skipped an upstream call")
    return {"checked_http_calls": 3, "live_document_discovery": True, "raw_dispatch_json_and_sse": True}


def smoke(binary, version):
    binary = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="reify-release-smoke-") as directory:
        directory = Path(directory)
        environment = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith("REIFY_")
        }
        environment.update(
            {
                "REIFY_PROFILE_DIR": str(directory / "profiles"),
                "REIFY_CHROMIUM_PATH": str(directory / "missing-chromium"),
                "NO_COLOR": "1",
            }
        )

        def command(*args):
            result = subprocess.run(
                [str(binary), *args],
                cwd=directory,
                env=environment,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=30,
                check=True,
            )
            return result.stdout

        require(
            command("--version").strip() == f"reify {version}",
            "packaged version does not match Cargo",
        )
        help_text = command("--help")
        for name in (
            "bench",
            "pull",
            "install",
            "serve",
            "probe",
            "watch",
            "call",
            "bridge",
            "profiles",
        ):
            require(name in help_text, f"missing CLI command: {name}")
        profiles = command("profiles")
        require(
            len(
                [
                    line
                    for line in profiles.splitlines()
                    if line and not line.startswith(" ")
                ]
            )
            == 25,
            "embedded service count changed",
        )
        require(
            len([line for line in profiles.splitlines() if line.startswith("  ")])
            == 40,
            "embedded tool count changed",
        )
        preview = command("install", "--agent", "claude", "--local", "--dry-run")
        require(
            "127.0.0.1:8080/mcp" in preview, "installer preview has no gateway endpoint"
        )
        require(
            not (directory / ".mcp.json").exists(),
            "installer dry run wrote configuration",
        )
        with (directory / "gateway.log").open("w+", encoding="utf-8") as log:
            process = subprocess.Popen(
                [
                    str(binary),
                    "--color",
                    "never",
                    "serve",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    "0",
                ],
                cwd=directory,
                env=environment,
                stdout=log,
                stderr=log,
            )
            try:
                deadline = time.monotonic() + 30
                endpoint = None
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
                require(endpoint, "gateway readiness timed out")
                result = exercise_gateway(endpoint)
                with document_fixture() as (url, state):
                    result.update(exercise_document(endpoint, url, state))
                    result["requests"] += 4
            finally:
                process.terminate()
                try:
                    process.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
                    raise ValueError("gateway did not stop after termination")
            # On Windows terminate() uses TerminateProcess instead of SIGTERM.
            if os.name != "nt":
                require(
                    process.returncode == 0,
                    f"gateway shutdown returned {process.returncode}",
                )
    return {"version": version, "profiles": 25, "tools": 40, **result}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    print(json.dumps(smoke(args.binary, args.version), sort_keys=True))


if __name__ == "__main__":
    main()
