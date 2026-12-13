#!/usr/bin/env python3
"""Check installed client behavior with disposable config and a local model fixture.

The model fixture bootstraps a site, dispatches a compiled call, and checks a
controlled error. It never contacts a cloud model provider. This verifies
client integration, not model quality.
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
import tomllib
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
LEGACY = "2025-11-25"
MARKER = "The client verification sample contains 27 observations."
MAX_OUTPUT = 1024 * 1024
MISSING_TOOL = "client_verification_missing_operation"
ERROR_MESSAGE = "Tool is not in this mount"
CLIENTS = ("claude", "opencode", "codex")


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
        except PermissionError:
            # macOS can reject a zombie-only group. Reap and probe below.
            pass
        deadline = time.monotonic() + 1
        pause = threading.Event()
        while True:
            process.poll()
            try:
                os.killpg(process.pid, 0)
            except ProcessLookupError:
                break
            except PermissionError:
                # Only ESRCH proves absence. Keep reaping until escalation.
                pass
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
        process = subprocess.Popen(arguments, cwd=cwd, env=environment, stdin=subprocess.DEVNULL,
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
        result = {"exit_code": process.returncode, "timed_out": timed_out,
                  "process_cleanup": {"leader_reaped": process.returncode is not None,
                                      "owned_group_signalled": os.name == "posix"}}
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


def rpc(endpoint, method, params=None, mount=None, notification=False, accept="application/json, text/event-stream"):
    message = {"jsonrpc": "2.0", "method": method}
    if not notification:
        message["id"] = "client-verification"
    if params is not None:
        message["params"] = params
    headers = {"Content-Type": "application/json", "Accept": accept,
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
        if response.headers.get_content_type() == "text/event-stream":
            events = [json.loads(line[5:]) for line in body.decode().splitlines() if line.startswith("data:")]
            require(len(events) == 1, "expected one terminal MCP result")
            value = events[0]
        else:
            value = json.loads(body)
        require("error" not in value, f"MCP {method} failed")
        return value["result"]


def redact(value):
    """Remove opaque mount capabilities from retained fixture evidence."""
    return json.loads(re.sub(r"r1\.[A-Za-z0-9_-]{86}", "<redacted-mount>", json.dumps(value)))


def result_objects(value):
    """Decode structured MCP results and JSON text forwarded by real clients."""
    if isinstance(value, str):
        # Codex prefixes structured output with elapsed time and an Output line.
        if value.startswith("Wall time: ") and "\nOutput:\n" in value:
            value = value.split("\nOutput:\n", 1)[1]
        try:
            yield from result_objects(json.loads(value))
        except (ValueError, RecursionError):
            # OpenCode joins separate MCP text blocks with newlines.
            for line in value.splitlines():
                if line.startswith("{"):
                    try:
                        yield from result_objects(json.loads(line))
                    except (ValueError, RecursionError):
                        continue
            return
    elif isinstance(value, list):
        for item in value:
            yield from result_objects(item)
    elif isinstance(value, dict):
        yield value
        for item in value.values():
            yield from result_objects(item)


def client_evidence():
    return {"bootstrap_tool_advertised": False, "dispatch_tool_advertised": False,
            "bootstrap_requested": False, "dispatch_requested": False,
            "bootstrap_result_seen": False, "useful_tool_result": False,
            "controlled_error_requested": False, "controlled_error_seen": False,
            "request_limit_exceeded": False, "model_requests": 0, "auxiliary_requests": 0,
            "transitions": []}


def normalized_message(message, protocol):
    """Convert provider envelopes without synthesizing client tool results."""
    if protocol == "anthropic":
        return message
    results = []
    if protocol == "chat":
        tools = [{"name": tool.get("function", {}).get("name", "")}
                 for tool in message.get("tools", [])]
        for entry in message.get("messages", []):
            if entry.get("role") == "tool":
                results.append({"type": "tool_result", "tool_use_id": entry.get("tool_call_id"),
                                "content": entry.get("content")})
    else:
        tools = []
        for tool in message.get("tools", []):
            if tool.get("type") == "namespace":
                tools.extend({"name": tool["name"] + "." + member["name"]}
                             for member in tool.get("tools", []))
            else:
                tools.append(tool)
        for entry in message.get("input", []):
            if entry.get("type") == "function_call_output":
                results.append({"type": "tool_result", "tool_use_id": entry.get("call_id"),
                                "content": entry.get("output")})
    return {"tools": tools, "messages": [{"role": "user", "content": results}]}


def tool_failed(block):
    return (bool(block.get("is_error"))
            or any(node.get("isError") is True or "error" in node
                   for node in result_objects(block.get("content"))))


def model_turn(message, evidence, document):
    names = [tool.get("name", "") for tool in message.get("tools", [])]
    bootstrap_name = next((name for name in names if name in
                           ("mcp__reify__reify", "reify_reify", "mcp__reify.reify")), None)
    dispatch_name = next((name for name in names if name in
                          ("mcp__reify__reify_call", "reify_reify_call", "mcp__reify.reify_call")), None)
    evidence["bootstrap_tool_advertised"] |= bootstrap_name is not None
    evidence["dispatch_tool_advertised"] |= dispatch_name is not None
    tool_results = [block for entry in message.get("messages", [])
                    if isinstance(entry.get("content"), list)
                    for block in entry["content"] if block.get("type") == "tool_result"]
    successful = [block for block in tool_results if not tool_failed(block)]
    useful = any(block.get("tool_use_id") == "call_reify_dispatch"
                 and MARKER in json.dumps(block.get("content")) for block in successful)
    evidence["useful_tool_result"] |= useful
    evidence["controlled_error_seen"] |= any(
        block.get("tool_use_id") == "call_reify_error"
        and ERROR_MESSAGE in json.dumps(block.get("content"))
        for block in tool_results)
    mounted = next((node for block in successful for node in result_objects(block.get("content"))
                    if isinstance(node.get("mount"), str) and node["mount"]
                    and isinstance(node.get("primaryToolName"), str)
                    and isinstance(node.get("tools"), list)), None)
    evidence["bootstrap_result_seen"] |= mounted is not None
    evidence["model_requests"] += 1
    transition = {"model_request": evidence["model_requests"], "advertised_tools": names,
                  "tool_results": redact(tool_results)}
    if evidence["model_requests"] > 4:
        evidence["request_limit_exceeded"] = True
        blocks = [{"type": "text", "text": "Local fixture model request limit exceeded."}]
        reason = "end_turn"
    elif evidence["useful_tool_result"] and evidence["controlled_error_seen"]:
        blocks = [{"type": "text", "text": f"Verified through Reify. {MARKER}"}]
        reason = "end_turn"
    elif useful and mounted and dispatch_name and not evidence["controlled_error_requested"]:
        blocks = [{"type": "tool_use", "id": "call_reify_error", "name": dispatch_name,
                   "input": {"mount": mounted["mount"], "tool": MISSING_TOOL, "arguments": {}}}]
        reason = "tool_use"
        evidence["controlled_error_requested"] = True
    elif mounted and dispatch_name is not None and not evidence["dispatch_requested"]:
        primary = mounted["primaryToolName"]
        definition = next((tool for tool in mounted["tools"] if tool.get("name") == primary), None)
        require(definition is not None, "bootstrap primary tool has no returned definition")
        schema = definition.get("inputSchema", {})
        require(schema.get("type") == "object" and not schema.get("required"),
                "fixture document operation must accept an empty arguments object")
        blocks = [{"type": "tool_use", "id": "call_reify_dispatch", "name": dispatch_name,
                   "input": {"mount": mounted["mount"], "tool": primary, "arguments": {}}}]
        reason = "tool_use"
        evidence["dispatch_requested"] = True
        transition["selected_definition"] = redact(definition)
    elif bootstrap_name is not None and not evidence["bootstrap_requested"]:
        blocks = [{"type": "tool_use", "id": "call_reify_bootstrap", "name": bootstrap_name,
                   "input": {"url": document + "/"}}]
        reason = "tool_use"
        evidence["bootstrap_requested"] = True
    else:
        blocks = [{"type": "text", "text": "Ordinary Reify bootstrap/dispatch did not return a useful document."}]
        reason = "end_turn"
    transition["response"] = redact(blocks)
    evidence["transitions"].append(transition)
    return blocks, reason


def chat_events(blocks, reason):
    delta = {"role": "assistant"}
    for block in blocks:
        if block["type"] == "tool_use":
            delta["tool_calls"] = [{"index": 0, "id": block["id"], "type": "function",
                                    "function": {"name": block["name"],
                                                 "arguments": json.dumps(block["input"])}}]
        else:
            delta["content"] = block["text"]
    base = {"id": "chat_fixture", "object": "chat.completion.chunk", "created": 1, "model": "local-fixture"}
    return [f"data: {json.dumps({**base, 'choices': [{'index': 0, 'delta': delta, 'finish_reason': None}]})}\n\n",
            f"data: {json.dumps({**base, 'choices': [{'index': 0, 'delta': {}, 'finish_reason': 'tool_calls' if reason == 'tool_use' else 'stop'}]})}\n\n",
            "data: [DONE]\n\n"]


def responses_events(blocks):
    items = []
    events = [{"type": "response.created", "response": {
        "id": "resp_fixture", "object": "response", "status": "in_progress", "output": []}}]
    for index, block in enumerate(blocks):
        if block["type"] == "tool_use":
            item = {"id": "fc_" + block["id"], "type": "function_call", "call_id": block["id"],
                    "name": block["name"], "arguments": json.dumps(block["input"])}
            if "." in block["name"]:
                item["namespace"], item["name"] = block["name"].split(".", 1)
        else:
            item = {"id": "msg_fixture", "type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": block["text"], "annotations": []}]}
        items.append(item)
        events.extend([{"type": "response.output_item.added", "output_index": index, "item": item},
                       {"type": "response.output_item.done", "output_index": index, "item": item}])
    events.append({"type": "response.completed", "response": {
        "id": "resp_fixture", "object": "response", "status": "completed", "output": items,
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}})
    return [f"data: {json.dumps(event)}\n\n" for event in events]


def model_handler(evidence, document, protocol="anthropic"):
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
            paths = {"anthropic": "/v1/messages", "chat": "/v1/chat/completions", "responses": "/v1/responses"}
            if self.path.split("?", 1)[0] != paths[protocol]:
                self.send_error(404)
                return
            if protocol == "chat" and not message.get("tools"):
                evidence["auxiliary_requests"] += 1
                if evidence["auxiliary_requests"] > 1:
                    evidence["request_limit_exceeded"] = True
                blocks, reason = [{"type": "text", "text": "Client verification"}], "end_turn"
            else:
                blocks, reason = model_turn(normalized_message(message, protocol), evidence, document)
            if protocol != "anthropic":
                events = chat_events(blocks, reason) if protocol == "chat" else responses_events(blocks)
                self.stream("".join(events).encode())
                return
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
                    delta = {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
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
            self.stream(body)

        def stream(self, body):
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


def isolated_environment(directory):
    """Keep real user configuration, provider credentials and proxies out of children."""
    environment = {key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "WINDIR") if key in os.environ}
    for key in ("HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
                "XDG_CACHE_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"):
        path = directory / key
        path.mkdir()
        environment[key] = str(path)
    environment.update({"REIFY_PROFILE_DIR": str(directory / "profiles"), "NO_COLOR": "1",
                        "DISABLE_AUTOUPDATER": "1", "DISABLE_TELEMETRY": "1",
                        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                        "OPENCODE_DISABLE_MODELS_FETCH": "true", "OPENCODE_DISABLE_LSP_DOWNLOAD": "true"})
    return environment


def source_hashes():
    paths = subprocess.check_output(["git", "ls-files", "-z", "crates", "bindings", "test-support",
        "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo", "scripts/verify_clients.py",
        "scripts/test_verify_clients.py"], cwd=ROOT, text=True).split("\0")
    return {path: hashlib.sha256((ROOT / path).read_bytes()).hexdigest()
            for path in paths if path and (ROOT / path).is_file()}


def exercise_client(client, executable, binary, directory, environment, endpoint, document, token):
    """Use real client execution with a deterministic loopback model, never a cloud model."""
    if client == "codex":
        require(environment.get("CODEX_HOME") == str(directory / "CODEX_HOME"),
                "Codex verification requires a disposable CODEX_HOME")
    port = endpoint.rsplit(":", 1)[1].split("/", 1)[0]
    client_env = dict(environment)
    client_result = {"version": command([executable, "--version"], directory, environment)["stdout"].strip(),
                     "config": "temporary workspace and home", "initial_mount_header": False,
                     "mount_routing": "bootstrap token in reify_call arguments"}
    scope = "--global" if client == "codex" else "--local"
    install_args = [str(binary), "install", "--agent", client, scope, "--port", port]
    if client == "opencode":
        installation = command([*install_args, "--mount-token", token], directory, environment)
        require(installation["exit_code"] == 0, "OpenCode mounted installation failed")
        client_env["OPENCODE_CONFIG"] = str(directory / "opencode.json")
        sources = command([executable, "debug", "config", "--standalone"], directory, client_env)
        listed = command([executable, "mcp", "list", "--standalone"], directory, client_env)
        client_result["mounted_config_discovery"] = {
            "config_source_loaded": '"reify"' in sources["stdout"],
            "health": listed["stdout"].strip(), "exit_code": listed["exit_code"],
            "useful_document_call": False, "connection_verified": False}
    installation = command(install_args, directory, environment)
    require(installation["exit_code"] == 0, f"{client} installation failed")
    if client == "codex":
        config_path = Path(environment["CODEX_HOME"]) / "config.toml"
        config = tomllib.loads(config_path.read_text(encoding="utf-8"))
        require(config.get("mcp_servers") == {"reify": {"url": endpoint}},
                "Codex installer must supply only the unmounted Reify endpoint")
        client_result["configuration_method"] = "reify install --agent codex --global in disposable CODEX_HOME"
    else:
        config_path = directory / (".mcp.json" if client == "claude" else "opencode.json")
        config = json.loads(config_path.read_text())
        entry = config["mcpServers"]["reify"] if client == "claude" else config["mcp"]["servers"]["reify"]
        require(not entry.get("headers"), "ordinary client configuration must have no injected headers")
    client_result["generated_config"] = redact(config)
    evidence = client_evidence()
    protocol = {"claude": "anthropic", "opencode": "chat", "codex": "responses"}[client]
    with fixture_server(model_handler(evidence, document + "/ordinary-" + client, protocol)) as model:
        prompt = "Bootstrap the verification site and read its document through Reify, then verify a controlled error."
        if client == "claude":
            client_env.update({"ANTHROPIC_BASE_URL": model, "ANTHROPIC_API_KEY": "synthetic-local-fixture-key",
                               "ENABLE_TOOL_SEARCH": "false"})
            arguments = [executable, "--bare", "--strict-mcp-config", "--no-session-persistence",
                "--setting-sources", "", "--tools", "", "--allowedTools", "mcp__reify__reify,mcp__reify__reify_call",
                "--permission-mode", "dontAsk", "--max-turns", "4", "--output-format", "json", "--print",
                prompt, "--mcp-config", str(directory / ".mcp.json")]
        elif client == "opencode":
            config["mcp"]["servers"]["reify"]["codemode"] = False
            client_result["runtime_config_overrides"] = {"mcp.servers.reify.codemode": False}
            config.update({"model": "fixture/local-fixture", "small_model": "fixture/local-fixture",
                "providers": {"fixture": {"name": "Local deterministic fixture", "env": [],
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": {"baseURL": model + "/v1", "apiKey": "synthetic-local-fixture-key"},
                    "models": {"local-fixture": {"name": "Local fixture", "limit": {"context": 32000, "output": 1024}}}}},
                "policies": [{"action": "provider.use", "resource": "*", "effect": "deny"},
                             {"action": "provider.use", "resource": "fixture", "effect": "allow"},
                             {"action": "tool.use", "resource": "*", "effect": "deny"},
                             {"action": "tool.use", "resource": "reify_reify:*", "effect": "allow"},
                             {"action": "tool.use", "resource": "reify_reify_call:*", "effect": "allow"}]})
            config_path.write_text(json.dumps(config))
            arguments = [executable, "run", "--standalone", "--auto", "--model", "fixture/local-fixture",
                         "--format", "json", prompt]
        else:
            # The headless fixture cannot answer approval prompts. Restrict this
            # session to the two public gateway tools without replacing the URL.
            client_result["runtime_config_overrides"] = {
                "mcp_servers.reify.enabled_tools": ["reify", "reify_call"],
                "mcp_servers.reify.default_tools_approval_mode": "approve"}
            arguments = [executable, "exec", "--ephemeral", "--ignore-rules",
                "--skip-git-repo-check", "--sandbox", "read-only", "--color", "never", "--json",
                "-c", 'approval_policy="never"', "-c", 'model_provider="fixture"', "-c", 'model="fixture"',
                "-c", f'model_providers.fixture={{name="Local fixture",base_url="{model}/v1",wire_api="responses",requires_openai_auth=false,request_max_retries=0,stream_max_retries=0}}',
                "-c", 'features.responses_websockets_v2=false', "-c", 'web_search="disabled"']
            for key, value in client_result["runtime_config_overrides"].items():
                arguments.extend(["-c", f"{key}={json.dumps(value)}"])
            arguments.append(prompt)
        run = command(arguments, directory, client_env)
    passed = (run["exit_code"] == 0 and not run["timed_out"]
              and all(evidence[key] for key in ("bootstrap_tool_advertised", "dispatch_tool_advertised",
                  "bootstrap_requested", "bootstrap_result_seen", "dispatch_requested", "useful_tool_result",
                  "controlled_error_requested", "controlled_error_seen"))
              and not evidence["request_limit_exceeded"] and evidence["model_requests"] <= 4
              and MARKER in run["stdout"])
    client_result.update({"status": "pass" if passed else "failed", "model": "local deterministic " + protocol + " fixture",
        "evidence": evidence, "exit_code": run["exit_code"], "timed_out": run["timed_out"],
        "stdout": redact(run["stdout"]), "stderr": redact(run["stderr"]),
        "process_cleanup": run["process_cleanup"]})
    return redact(client_result)


def verify(binary, include_clients, clients=None):
    binary = Path(binary).resolve(strict=True)
    result = {"baseline": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
              "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "source_sha256": source_hashes(),
              "protocol": LEGACY, "raw_protocol": {}, "installed_clients": {}}
    with tempfile.TemporaryDirectory(prefix="reify-client-verify-") as temporary:
        directory = Path(temporary)
        environment = isolated_environment(directory)
        result["binary_version"] = command([str(binary), "--version"], directory, environment)["stdout"].strip()
        with (directory / "gateway.log").open("w+") as log, fixture_server(Document) as document:
            gateway = subprocess.Popen([str(binary), "--color", "never", "--chromium",
                                        "/missing/reify-client-verification-chromium", "serve",
                                        "--warm-browser=false", "--port", "0"],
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
                    try:
                        gateway.wait(timeout=min(0.05, max(0.001, deadline - time.monotonic())))
                    except subprocess.TimeoutExpired:
                        continue
                require(endpoint is not None, "gateway readiness timed out")
                rpc(endpoint, "initialize", {"protocolVersion": LEGACY, "capabilities": {},
                    "clientInfo": {"name": "reify-client-check", "version": "1"}})
                rpc(endpoint, "notifications/initialized", notification=True)
                require([tool["name"] for tool in rpc(endpoint, "tools/list")["tools"]] == ["reify", "reify_call"],
                        "unexpected unscoped tools")
                mounted = rpc(endpoint, "tools/call", {"name": "reify", "arguments": {"url": document + "/"}})
                sse_mounted = rpc(endpoint, "tools/call", {"name": "reify", "arguments": {"url": document + "/"}},
                                  accept="text/event-stream")
                require(sse_mounted["structuredContent"] == mounted["structuredContent"]
                        and sse_mounted["content"] == mounted["content"],
                        "bootstrap mount/schema/content changed with SSE preference")
                token = mounted["structuredContent"]["mount"]
                require(any(tool["name"] == "read_document" for tool in rpc(endpoint, "tools/list", mount=token)["tools"]),
                        "compiled document tool not listed")
                read = rpc(endpoint, "tools/call", {"name": "read_document", "arguments": {}}, mount=token)
                require(not read.get("isError") and MARKER in json.dumps(read), "useful compiled document call failed")
                dispatched = rpc(endpoint, "tools/call", {"name": "reify_call", "arguments": {
                    "mount": token, "tool": mounted["structuredContent"]["primaryToolName"], "arguments": {}}})
                require(not dispatched.get("isError") and MARKER in json.dumps(dispatched),
                        "useful raw dispatch without routing header failed")
                result["raw_dispatch"] = {"status": "pass", "mount_routing": "reify_call arguments",
                                          "external_routing_header": False, "useful_document_call": True}
                result["raw_protocol"] = {"status": "pass", "initialize": True, "notification": True,
                    "bootstrap_list": True, "mount": True, "compiled_list": True, "useful_document_call": True,
                    "bootstrap_json_sse_content_identical": True,
                    "mount_routing": "explicit Reify-Mount header", "model": "none"}
                for client in (clients or CLIENTS) if include_clients else []:
                    executable = shutil.which(client)
                    if not executable:
                        result["installed_clients"][client] = {"status": "unavailable"}
                        continue
                    result["installed_clients"][client] = exercise_client(client, executable, binary, directory,
                        environment, endpoint, document, token)
            finally:
                terminate(gateway)
        result["cleanup"] = {"gateway_reaped": gateway.returncode is not None,
                             "fixture_server_workers_joined": True,
                             "temporary_config_removed": False}
    result["cleanup"]["temporary_config_removed"] = not directory.exists()
    result["source_unchanged"] = result["source_sha256"] == source_hashes()
    require(result["source_unchanged"], "source changed during client verification")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=ROOT / "target/debug/reify", type=Path)
    parser.add_argument("--installed-clients", action="store_true", help="exercise available Claude/OpenCode/Codex with disposable state")
    parser.add_argument("--client", action="append", choices=CLIENTS,
                        help="exercise only this installed client; repeat to select more than one")
    parser.add_argument("--output", type=Path)
    arguments = parser.parse_args()
    result = verify(arguments.binary, arguments.installed_clients or bool(arguments.client), arguments.client)
    text = json.dumps(result, indent=2) + "\n"
    if arguments.output:
        arguments.output.parent.mkdir(parents=True, exist_ok=True)
        arguments.output.write_text(text, encoding="utf-8")
    print(text, end="")
    statuses = {client["status"] for client in result["installed_clients"].values()}
    return 1 if "failed" in statuses else 2 if statuses & {"unverified", "unavailable"} else 0


if __name__ == "__main__":
    raise SystemExit(main())
