#!/usr/bin/env python3
"""Exercise browser metadata, cookies, CDP backlog and HTTP discovery through the CLI.

Uses only the Python standard library on POSIX. No Chromium or external service
is used. The fake browser is still launched, owned and reaped by Reify itself.
"""

import argparse
import base64
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shlex
import struct
import subprocess
import sys
import tempfile
import threading


CASES = (
    "http_control", "http_exact", "http_fields", "http_bytes", "http_shape",
    "http_status", "http_header_type", "ws_control", "ws_request_fields",
    "ws_response_bytes", "ws_shape",
    "cdp_backlog", "cdp_backlog_control", "cdp_filtered_control",
    "discovery_exact", "discovery_chunked_exact", "discovery_close_exact",
    "discovery_bytes", "discovery_chunked_bytes", "discovery_close_bytes",
    "discovery_header_only", "discovery_json", "discovery_duplicate",
    "discovery_redirect",
    "cookie_control", "cookie_count_exact", "cookie_bytes_exact",
    "cookie_unicode_exact", "cookie_count", "cookie_bytes",
    "cookie_unicode_bytes", "cookie_shape", "cookie_missing",
    "cookie_field_type", "cookie_expiry_type", "cookie_late_invalid",
)

CONTROLS = (
    "http_control", "http_exact", "ws_control", "cdp_backlog_control",
    "cdp_filtered_control", "discovery_exact", "discovery_chunked_exact",
    "discovery_close_exact",
    "cookie_control", "cookie_count_exact", "cookie_bytes_exact",
    "cookie_unicode_exact",
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def exact_headers(extra=None):
    fields = {f"x-{i}": "" for i in range(126)}
    fields.update(extra or {"Content-Type": "application/json"})
    used = sum(len(k.encode()) + len(v.encode()) for k, v in fields.items())
    fields["X-Pad"] = "s" * (65_536 - used - len("X-Pad"))
    require(len(fields) == 128, "exact-field fixture is invalid")
    return fields


def cookie_result(case):
    cookie = {"name": "session", "value": "private-value", "domain": ".example.com", "expires": -1}
    if case == "cookie_missing":
        return {}
    if case == "cookie_shape":
        return {"cookies": {"private-value": True}}
    if case in ("cookie_count", "cookie_count_exact"):
        # Repeated names still consume admission capacity before map collapse.
        return {"cookies": [cookie] * (129 if case == "cookie_count" else 128)}
    if case in ("cookie_bytes", "cookie_bytes_exact", "cookie_unicode_bytes", "cookie_unicode_exact"):
        budget = 65_536 - len(cookie["name"]) - len(cookie["domain"])
        if "unicode" in case:
            cookie["value"] = "é" * (budget // 2) + "s" * (budget % 2)
        else:
            cookie["value"] = "s" * budget
        if case.endswith("bytes"):
            cookie["value"] += "s"
    elif case == "cookie_field_type":
        cookie["value"] = ["private-value"]
    elif case == "cookie_expiry_type":
        cookie["expires"] = "private-value"
    elif case == "cookie_late_invalid":
        return {"cookies": [cookie, {**cookie, "expires": "private-value"}]}
    return {"cookies": [cookie] if case.startswith("cookie_") else []}


def events(case):
    def event(method, **params):
        return {"method": f"Network.{method}", "sessionId": "page", "params": {"requestId": "r", **params}}

    fields = {f"x-private-{i}": "private-value" for i in range(129)}
    if case.startswith("ws_"):
        request = {"Origin": "https://example.com", "Authorization": "Bearer private-value"}
        if case == "ws_request_fields":
            request = fields
        response = {"status": 101, "headers": {"Sec-WebSocket-Protocol": "json.v1"}}
        if case == "ws_response_bytes":
            response["headers"]["x-private"] = "s" * 65_537
        elif case == "ws_shape":
            response = False
        return [
            event("webSocketCreated", url="wss://example.com/quotes"),
            event("webSocketWillSendHandshakeRequest", request={"headers": request}),
            event("webSocketHandshakeResponseReceived", response=response),
            event("webSocketFrameSent", response={"opcode": 1, "payloadData": '{"subscribe":"quotes"}'}),
            event("webSocketFrameReceived", response={"opcode": 1, "payloadData": '{"price":7}'}),
        ]

    headers = exact_headers() if case == "http_exact" else {"Content-Type": "application/json"}
    response = {"status": 200.0, "headers": dict(headers), "mimeType": "application/json"}
    if case == "http_fields":
        response["headers"] = fields
    elif case == "http_bytes":
        response["headers"]["x-private"] = "s" * 65_537
    elif case == "http_shape":
        response = False
    elif case == "http_status":
        response["status"] = 200.5
    elif case == "http_header_type":
        response["headers"]["x-private"] = ["private-value"]
    return [
        event("requestWillBeSent", type="Fetch", request={"url": "https://example.com/api/quotes", "method": "GET", "headers": headers}),
        event("responseReceived", response=response),
        event("loadingFinished", encodedDataLength=8),
    ]


def read_exact(stream, length):
    result = bytearray()
    while len(result) < length:
        chunk = stream.read(length - len(result))
        if not chunk:
            raise EOFError
        result.extend(chunk)
    return result


def read_message(stream):
    first, second = read_exact(stream, 2)
    length = second & 0x7F
    if length in (126, 127):
        length = int.from_bytes(read_exact(stream, 2 if length == 126 else 8), "big")
    require(length <= 8 * 1024 * 1024, "oversized client CDP fixture message")
    mask = read_exact(stream, 4) if second & 0x80 else None
    payload = read_exact(stream, length)
    if mask:
        payload = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
    if first & 0xF == 8:
        raise EOFError
    require(first == 0x81, "fixture expects complete text commands")
    return json.loads(payload)


def send_message(stream, value):
    payload = json.dumps(value, separators=(",", ":")).encode()
    length = len(payload)
    header = bytes((0x81, length)) if length < 126 else (
        b"\x81\x7e" + struct.pack("!H", length) if length < 65_536
        else b"\x81\x7f" + struct.pack("!Q", length)
    )
    stream.write(header + payload)
    stream.flush()


@contextmanager
def peer(case):
    calls = []
    failures = []

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self):
            try:
                calls.append(f"HTTP {self.path}")
                if self.path in ("/json/version", "/redirected-private-value"):
                    body = json.dumps({"webSocketDebuggerUrl": f"ws://127.0.0.1:{self.server.server_port}/devtools/browser/test"}).encode()
                    if case == "discovery_redirect" and self.path == "/json/version":
                        self.send_response(302)
                        self.send_header("Location", f"http://127.0.0.1:{self.server.server_port}/redirected-private-value")
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
                    if case in ("discovery_json", "discovery_duplicate"):
                        body = b'{"webSocketDebuggerUrl":["private-value"]}' if case == "discovery_json" else b"{" + body[1:-1] + b"," + body[1:]
                    if case.startswith("discovery_") and (case.endswith("exact") or case.endswith("bytes")):
                        body += b" " * ((65_536 if case.endswith("exact") else 65_537) - len(body))
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    if "chunked" in case:
                        self.send_header("Transfer-Encoding", "chunked")
                    elif "close" in case:
                        self.send_header("Connection", "close")
                        self.close_connection = True
                    else:
                        self.send_header("Content-Length", str(2**64 - 3 if case == "discovery_header_only" else len(body)))
                    self.end_headers()
                    if case == "discovery_header_only":
                        return
                    if "chunked" in case:
                        for start in range(0, len(body), 4093):
                            chunk = body[start:start + 4093]
                            self.wfile.write(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
                            self.wfile.flush()
                        self.wfile.write(b"0\r\n\r\n")
                    else:
                        self.wfile.write(body)
                    return
                require(self.path == "/devtools/browser/test", "unexpected discovery path")
                key = self.headers["Sec-WebSocket-Key"].encode()
                accept = base64.b64encode(hashlib.sha1(key + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest()).decode()
                self.send_response(101)
                self.send_header("Upgrade", "websocket")
                self.send_header("Connection", "Upgrade")
                self.send_header("Sec-WebSocket-Accept", accept)
                self.end_headers()
                self.connection.settimeout(15)
                while True:
                    call = read_message(self.rfile)
                    method = call["method"]
                    calls.append(method)
                    result = {}
                    if method == "Target.createTarget":
                        result = {"targetId": "target"}
                    elif method == "Target.attachToTarget":
                        result = {"sessionId": "page"}
                        if case.startswith("cdp_"):
                            # Hold the attach reply so the probe cannot consume
                            # events yet. Each event fits the 8 MiB wire limit.
                            count = 2 if case == "cdp_backlog_control" else 3
                            name = "Runtime.consoleAPICalled" if case == "cdp_filtered_control" else "Network.loadingFinished"
                            for _ in range(count):
                                send_message(self.wfile, {"method": name, "sessionId": "page", "params": {"payload": "s" * (6 * 1024 * 1024)}})
                    elif method == "Network.getResponseBody":
                        result = {"body": '{"id":7}', "base64Encoded": False}
                    elif method == "Runtime.evaluate":
                        result = {"result": {"value": {"acted": False, "url": "https://example.com/", "title": "Capture fixture", "links": []}}}
                    elif method == "Network.getCookies":
                        result = cookie_result(case)
                    send_message(self.wfile, {"id": call["id"], "result": result})
                    if method == "Page.navigate":
                        for event in events(case):
                            send_message(self.wfile, event)
                        send_message(self.wfile, {"method": "Page.loadEventFired", "sessionId": "page", "params": {}})
            except (EOFError, BrokenPipeError, ConnectionResetError):
                pass
            except Exception as error:
                failures.append(type(error).__name__)

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = False
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    stopped = False

    def finish():
        nonlocal stopped
        if stopped:
            return
        server.shutdown()
        # Join every handler before inspecting command counts. Commands already
        # buffered when the CLI exited must not escape the zero-dispatch check.
        server.server_close()
        worker.join(timeout=5)
        stopped = True
        require(not worker.is_alive() and not failures, f"{case}: CDP fixture failed {failures}")

    try:
        yield server.server_port, calls, finish
    finally:
        finish()


def disable_core_dumps():
    import resource

    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def exercise(binary, case):
    # Inherit the limit through exec; avoid Python preexec callbacks after the
    # fixture starts its HTTP worker threads.
    disable_core_dumps()
    with tempfile.TemporaryDirectory(prefix="reify-capture-metadata-") as temporary, peer(case) as (port, calls, finish):
        directory = Path(temporary)
        record = directory / "child.json"
        browser_temp = directory / "browser-tmp"
        browser_temp.mkdir()
        child = directory / "child.py"
        child.write_text(
            "import json, os, pathlib, sys, time\n"
            f"record = pathlib.Path({str(record)!r})\n"
            "profile = next(arg.split('=', 1)[1] for arg in sys.argv if arg.startswith('--user-data-dir='))\n"
            "record.write_text(json.dumps({'pid':os.getpid(),'profile':profile}))\n"
            f"print('DevTools listening on ws://127.0.0.1:{port}/devtools/browser/test', file=sys.stderr, flush=True)\n"
            "parent = os.getppid()\n"
            "while os.getppid() == parent and parent != 1:\n    time.sleep(0.05)\n",
            encoding="utf-8",
        )
        executable = directory / "fake-chromium"
        executable.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(child))} \"$@\"\n", encoding="utf-8")
        executable.chmod(0o700)
        environment = {k: v for k, v in os.environ.items() if not k.startswith("REIFY_")}
        environment.update({"REIFY_CHROMIUM_PATH": str(executable), "REIFY_PROFILE_DIR": str(directory / "profiles"), "NO_COLOR": "1", "TMPDIR": str(browser_temp), "TMP": str(browser_temp), "TEMP": str(browser_temp)})
        result = subprocess.run(
            [str(binary), "--color", "never", "--timeout", "10", "probe", "https://example.com/", "search quotes"],
            cwd=directory, env=environment, text=True, capture_output=True,
            timeout=20,
        )
        finish()
        control = case in CONTROLS
        discovery_rejected = case.startswith("discovery_") and not control
        require(result.returncode == (0 if control else 1), f"{case}: unexpected CLI exit {result.returncode}")
        require(calls.count("HTTP /json/version") == 1, f"{case}: unexpected discovery request count")
        require("HTTP /redirected-private-value" not in calls, f"{case}: discovery followed a redirect")
        require(calls.count("Target.createTarget") == (0 if discovery_rejected else 1), f"{case}: unexpected browser setup count")
        require(calls.count("Page.navigate") == (0 if case == "cdp_backlog" or discovery_rejected else 1), f"{case}: unexpected navigation count")
        if discovery_rejected:
            require(calls == ["HTTP /json/version"], f"{case}: rejected discovery continued setup")
        body_calls = calls.count("Network.getResponseBody")
        if case.startswith("cookie_"):
            require(body_calls == 1 and calls.count("Network.getCookies") == 1, f"{case}: incorrect cookie extraction command counts")
            require(calls[-1] == "Network.getCookies", f"{case}: extraction continued after cookies")
            require("private-value" not in result.stdout + result.stderr, f"{case}: extracted cookie leaked into diagnostics")
        if control:
            report = json.loads(result.stdout)
            require(len(report["frames"]) == 1 and len(report["tools"]) == 1, f"{case}: missing captured frame or synthesized tool")
            body = report["frames"][0]["response_body"]
            require(body == ({"price": 7} if case == "ws_control" else {"id": 7}), f"{case}: incorrect response body")
            tool = report["tools"][0]
            require(tool["name"] == ("subscribe_quotes" if case == "ws_control" else "get_quotes"), f"{case}: incorrect synthesized operation")
            require(body_calls == int(case != "ws_control"), f"{case}: incorrect body command count")
        else:
            require(not result.stdout.strip(), f"{case}: rejected probe published output")
            require("private-value" not in result.stderr and "x-private" not in result.stderr, f"{case}: metadata error leaked a field")
            if case.startswith("cookie_"):
                expected = "capacity exceeded: browser cookie" if case in ("cookie_count", "cookie_bytes", "cookie_unicode_bytes") else "protocol violation: invalid browser cookie metadata"
            elif case.startswith("discovery_"):
                expected = "DevTools discovery JSON" if case in ("discovery_json", "discovery_duplicate") else (
                    "unsuccessful HTTP status" if case == "discovery_redirect" else "DevTools discovery body bytes"
                )
            else:
                expected = "event queue overflowed" if case == "cdp_backlog" else "browser capture"
            require(expected in result.stderr, f"{case}: expected admission error")
            if not case.startswith("cookie_"):
                require(body_calls == 0 and "Network.getCookies" not in calls, f"{case}: rejected metadata continued extraction")
        info = json.loads(record.read_text())
        try:
            os.kill(info["pid"], 0)
        except ProcessLookupError:
            pass
        else:
            raise ValueError(f"{case}: browser child was not reaped")
        require(Path(info["profile"]).parent == browser_temp, f"{case}: invalid fixture profile path")
        require(not Path(info["profile"]).exists(), f"{case}: browser profile was not reaped")
        return {"case": case, "exit": result.returncode, "discovery_requests": calls.count("HTTP /json/version"), "setup_commands": calls.count("Target.createTarget"), "navigation_commands": calls.count("Page.navigate"), "body_commands": body_calls, "cookie_commands": calls.count("Network.getCookies"), "child_reaped": True, "profile_removed": True}



def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--case", choices=CASES)
    args = parser.parse_args()
    require(os.name == "posix", "fake executable smoke requires POSIX")
    binary = args.binary.resolve(strict=True)
    results = [exercise(binary, case) for case in ((args.case,) if args.case else CASES)]
    print(json.dumps({"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "cases": results}, indent=2))


if __name__ == "__main__":
    main()
