#!/usr/bin/env python3
"""Check installed client behavior with disposable config and a local model fixture.

The model fixture requests one actual MCP tool call. It is deterministic and never
contacts a model provider. This verifies client integration, not model quality.
"""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
LEGACY = "2025-11-25"
MARKER = "The client verification sample contains 27 observations."
MAX_OUTPUT = 1024 * 1024


def require(condition, message):
    if not condition:
        raise ValueError(message)


def terminate(process):
    """Clean up a child launched with start_new_session=True and reap it.

    POSIX descendants remain owned after the leader exits. Escaped groups and
    Windows descendant trees are outside this cleanup boundary.
    """
    if os.name == "posix":
        require(process.pid > 0 and process.pid != os.getpgrp(),
                "refusing to signal invalid or verifier process group")
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        deadline = time.monotonic() + 1
        pause = threading.Event()
        while True:
            process.poll()
            try:
                os.killpg(process.pid, 0)
            except ProcessLookupError:
                break
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                break
            pause.wait(min(remaining, 0.05))
    elif process.poll() is None:
        try:
            process.terminate()
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            try:
                process.kill()
            except ProcessLookupError:
                pass
    process.wait(timeout=3)


def command(arguments, cwd, environment, timeout=45):
    """Bound execution and retained output, terminating the owned process group."""
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        process = subprocess.Popen(arguments, cwd=cwd, env=environment,
                                   stdout=stdout, stderr=stderr, start_new_session=True)
        timed_out = False
        exceeded = False
        try:
            deadline = time.monotonic() + timeout
            while process.poll() is None:
                exceeded = any(os.fstat(stream.fileno()).st_size > MAX_OUTPUT for stream in [stdout, stderr])
                timed_out = time.monotonic() >= deadline
                if exceeded or timed_out:
                    break
                try:
                    process.wait(timeout=min(0.05, max(0.001, deadline - time.monotonic())))
                except subprocess.TimeoutExpired:
                    continue
        finally:
            terminate(process)
        require(not exceeded, f"{Path(arguments[0]).name} output exceeds 1 MiB")
        result = {"exit_code": process.returncode, "timed_out": timed_out}
        for name, stream in [("stdout", stdout), ("stderr", stderr)]:
            size = os.fstat(stream.fileno()).st_size
            require(size <= MAX_OUTPUT, f"{Path(arguments[0]).name} {name} exceeds 1 MiB")
            stream.seek(0)
            result[name] = stream.read(MAX_OUTPUT).decode("utf-8", errors="replace")
        return result


@contextmanager
def fixture_server(handler):
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    server.timeout = 3
    server.daemon_threads = True
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=5)
        require(not worker.is_alive(), "fixture server did not stop")


class Document(BaseHTTPRequestHandler):
    def do_GET(self):
        body = f"<!doctype html><main><h1>Client verification</h1><p>{MARKER}</p></main>".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


def rpc(endpoint, method, params=None, mount=None, notification=False):
    message = {"jsonrpc": "2.0", "method": method}
    if not notification:
        message["id"] = "client-verification"
    if params is not None:
        message["params"] = params
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
               "MCP-Protocol-Version": LEGACY}
    if mount:
        headers["Reify-Mount"] = mount
    request = urllib.request.Request(endpoint, data=json.dumps(message).encode(), headers=headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=15) as response:
        body = response.read(MAX_OUTPUT + 1)
        require(len(body) <= MAX_OUTPUT, "MCP result exceeds 1 MiB")
        if notification:
            require(response.status == 202 and not body, "notification must receive empty HTTP 202")
            return None
        value = json.loads(body)
        require("error" not in value, f"MCP {method} failed")
        return value["result"]


def model_handler(evidence):
    class Model(BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= MAX_OUTPUT:
                self.send_error(413)
                return
            message = json.loads(self.rfile.read(length))
            if self.path.split("?", 1)[0].endswith("/count_tokens"):
                self.reply({"input_tokens": 1})
                return
            if self.path.split("?", 1)[0] != "/v1/messages":
                self.send_error(404)
                return
            names = [tool.get("name", "") for tool in message.get("tools", [])]
            tool = next((name for name in names if name == "mcp__reify__read_document"), None)
            evidence["tool_advertised"] |= tool is not None
            tool_results = [block for entry in message.get("messages", [])
                            if isinstance(entry.get("content"), list)
                            for block in entry["content"] if block.get("type") == "tool_result"]
            useful = any(MARKER in json.dumps(block.get("content")) and not block.get("is_error")
                         for block in tool_results)
            evidence["useful_tool_result"] |= useful
            evidence["model_requests"] += 1
            if useful:
                blocks = [{"type": "text", "text": "Verified 27 observations through the Reify tool."}]
                reason = "end_turn"
            elif tool:
                blocks = [{"type": "tool_use", "id": "call_reify_fixture", "name": tool, "input": {}}]
                reason = "tool_use"
                evidence["tool_requested"] = True
            else:
                blocks = [{"type": "text", "text": "Reify tool was not advertised."}]
                reason = "end_turn"
            model = message.get("model", "claude-fixture")
            if not message.get("stream"):
                self.reply({"id": "msg_fixture", "type": "message", "role": "assistant",
                            "content": blocks, "model": model, "stop_reason": reason,
                            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}})
                return
            events = [("message_start", {"type": "message_start", "message": {
                "id": "msg_fixture", "type": "message", "role": "assistant", "content": [],
                "model": model, "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 1, "output_tokens": 0}}})]
            for index, block in enumerate(blocks):
                start = dict(block)
                if block["type"] == "tool_use":
                    start["input"] = {}
                    delta = {"type": "input_json_delta", "partial_json": "{}"}
                else:
                    start["text"] = ""
                    delta = {"type": "text_delta", "text": block["text"]}
                events.extend([
                    ("content_block_start", {"type": "content_block_start", "index": index, "content_block": start}),
                    ("content_block_delta", {"type": "content_block_delta", "index": index, "delta": delta}),
                    ("content_block_stop", {"type": "content_block_stop", "index": index}),
                ])
            events.extend([
                ("message_delta", {"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": None},
                                   "usage": {"output_tokens": 1}}),
                ("message_stop", {"type": "message_stop"}),
            ])
            body = "".join(f"event: {event}\ndata: {json.dumps(value)}\n\n" for event, value in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def reply(self, value):
            body = json.dumps(value).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass
    return Model


def verify(binary, include_clients):
    binary = Path(binary).resolve(strict=True)
    result = {"baseline": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
              "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
              "protocol": LEGACY, "raw_protocol": {}, "installed_clients": {}}
    with tempfile.TemporaryDirectory(prefix="reify-client-verify-") as temporary:
        directory = Path(temporary)
        environment = {key: value for key, value in os.environ.items()
                       if not key.startswith(("REIFY_", "ANTHROPIC_", "OPENAI_", "CLAUDE_", "OPENCODE_", "OTEL_", "OTLP_"))
                       and not key.lower().endswith("_proxy")}
        for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "CLAUDE_CONFIG_DIR"]:
            environment[key] = str(directory / key)
            (directory / key).mkdir()
        environment.update({"REIFY_PROFILE_DIR": str(directory / "profiles"), "NO_COLOR": "1",
                            "DISABLE_AUTOUPDATER": "1", "DISABLE_TELEMETRY": "1",
                            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"})
        with (directory / "gateway.log").open("w+") as log, fixture_server(Document) as document:
            gateway = subprocess.Popen([str(binary), "--color", "never", "serve", "--port", "0"],
                                       cwd=directory, env=environment, stdout=log, stderr=log,
                                       start_new_session=True)
            try:
                deadline = time.monotonic() + 15
                endpoint = None
                while time.monotonic() < deadline:
                    require(os.fstat(log.fileno()).st_size <= MAX_OUTPUT, "gateway log exceeds 1 MiB")
                    log.seek(0)
                    match = re.search(r"http://127\.0\.0\.1:(\d+)/mcp", log.read(MAX_OUTPUT))
                    if match:
                        endpoint = match.group(0)
                        break
                    require(gateway.poll() is None, "gateway exited before readiness")
                    time.sleep(0.05)
                require(endpoint is not None, "gateway readiness timed out")
                rpc(endpoint, "initialize", {"protocolVersion": LEGACY, "capabilities": {},
                    "clientInfo": {"name": "reify-client-check", "version": "1"}})
                rpc(endpoint, "notifications/initialized", notification=True)
                require([tool["name"] for tool in rpc(endpoint, "tools/list")["tools"]] == ["reify"],
                        "unexpected unscoped tools")
                mounted = rpc(endpoint, "tools/call", {"name": "reify", "arguments": {"url": document + "/"}})
                token = mounted["structuredContent"]["mount"]
                require(any(tool["name"] == "read_document" for tool in rpc(endpoint, "tools/list", mount=token)["tools"]),
                        "compiled document tool not listed")
                read = rpc(endpoint, "tools/call", {"name": "read_document", "arguments": {}}, mount=token)
                require(not read.get("isError") and MARKER in json.dumps(read), "useful compiled document call failed")
                result["raw_protocol"] = {"status": "pass", "initialize": True, "notification": True,
                    "bootstrap_list": True, "mount": True, "compiled_list": True, "useful_document_call": True,
                    "mount_routing": "explicit Reify-Mount header", "model": "none"}
                port = endpoint.rsplit(":", 1)[1].split("/", 1)[0]
                for client in ["claude", "opencode"] if include_clients else []:
                    executable = shutil.which(client)
                    if not executable:
                        result["installed_clients"][client] = {"status": "unavailable"}
                        continue
                    installation = command([str(binary), "install", "--agent", client, "--local",
                        "--port", port, "--mount-token", token], directory, environment)
                    require(installation["exit_code"] == 0, f"{client} installation failed")
                    client_result = {"version": command([executable, "--version"], directory, environment)["stdout"].strip(),
                                     "config": "temporary workspace", "mount_routing": "explicit installed Reify-Mount header"}
                    result["installed_clients"][client] = client_result
                    if client == "claude":
                        evidence = {"tool_advertised": False, "tool_requested": False,
                                    "useful_tool_result": False, "model_requests": 0}
                        with fixture_server(model_handler(evidence)) as model:
                            client_env = {**environment, "ANTHROPIC_BASE_URL": model,
                                          "ANTHROPIC_API_KEY": "synthetic-local-fixture-key", "ENABLE_TOOL_SEARCH": "false"}
                            run = command([executable, "--bare", "--strict-mcp-config", "--no-session-persistence",
                                "--setting-sources", "", "--tools", "", "--allowedTools", "mcp__reify__read_document",
                                "--permission-mode", "dontAsk", "--output-format", "json", "--print",
                                "Read the verification document using the Reify MCP tool.",
                                "--mcp-config", str(directory / ".mcp.json")], directory, client_env)
                        client_result.update({"status": "pass" if run["exit_code"] == 0 and evidence["useful_tool_result"] else "failed",
                            "model": "local deterministic Anthropic protocol fixture", "evidence": evidence,
                            "exit_code": run["exit_code"], "timed_out": run["timed_out"]})
                        if client_result["status"] != "pass":
                            client_result["diagnostic"] = (run["stderr"] + run["stdout"])[-4000:].replace(token, "<redacted>")
                    else:
                        client_env = {**environment, "OPENCODE_CONFIG": str(directory / "opencode.json")}
                        sources = command([executable, "debug", "config", "--standalone"], directory, client_env)
                        listed = command([executable, "mcp", "list", "--standalone"], directory, client_env)
                        client_result.update({"status": "unverified", "config_source_loaded": '"reify"' in sources["stdout"],
                            "health": listed["stdout"].strip(), "exit_code": listed["exit_code"],
                            "useful_document_call": False})
            finally:
                terminate(gateway)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=ROOT / "target/debug/reify", type=Path)
    parser.add_argument("--installed-clients", action="store_true", help="exercise available Claude/OpenCode with disposable state")
    parser.add_argument("--output", type=Path)
    arguments = parser.parse_args()
    result = verify(arguments.binary, arguments.installed_clients)
    text = json.dumps(result, indent=2) + "\n"
    if arguments.output:
        arguments.output.parent.mkdir(parents=True, exist_ok=True)
        arguments.output.write_text(text, encoding="utf-8")
    print(text, end="")
    statuses = {client["status"] for client in result["installed_clients"].values()}
    return 1 if "failed" in statuses else 2 if statuses & {"unverified", "unavailable"} else 0


if __name__ == "__main__":
    raise SystemExit(main())
