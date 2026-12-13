#!/usr/bin/env python3
"""Check fresh, browser-free CLI discovery and execution on a local catalog."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import threading

import eval_sites


CASES = [
    ("scalar", "3.0.3", {"type": "string"}, "a & b", "/items?q=a+%26+b"),
    ("nullable", "3.0.3", {"type": "string", "nullable": True}, "a & b", "/items?q=a+%26+b"),
    ("union", "3.1.0", {"anyOf": [{"type": "integer"}, {"type": "null"}]}, 42, "/items?q=42"),
    ("array", "3.1.0", {"oneOf": [{"type": "null"}, {"type": "array", "items": {"type": "string"}}]},
     ["a b", "c&d"], "/items?q=a+b&q=c%26d"),
]


def evaluate(binary, case, deep):
    name, version, schema, argument, expected = case
    operation = {"operationId": "listItems", "parameters": [
        {"in": "query", "name": "q", "required": True, "schema": schema}],
        "responses": {"200": {"description": "Matching items"}}}
    spec = {"openapi": version, "info": {"title": "Catalog", "version": "1.0"},
            "paths": {"/items": {"get": operation}}}
    requests = []

    class Catalog(BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            if self.path == "/":
                mime, body = "text/html", b'<h1>Catalog</h1><a href="/openapi.json">OpenAPI</a>'
            elif self.path == "/openapi.json":
                mime, body = "application/json", json.dumps(spec).encode()
            elif self.path == expected:
                mime, body = "application/json", b'{"items":[{"id":17,"name":"Paper books"}]}'
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Catalog) as server:
        thread = threading.Thread(target=server.serve_forever, args=(.02,))
        thread.start()
        origin = f"http://127.0.0.1:{server.server_port}"
        task = {"id": ("linked-" if deep else "direct-") + name, "mode": "fresh", "deep": deep,
                "url": origin + ("/" if deep else "/openapi.json"), "goal": "list items",
                "endpoint": origin + "/items", "arguments": {"q": argument}, "assertions": [
                    {"kind": "json_equals", "path": "/items/0/id", "value": 17},
                    {"kind": "json_equals", "path": "/items/0/name", "value": "Paper books"}]}
        try:
            record = eval_sites.evaluate_task(binary, task, 10, "/missing/reify-fixture-browser")
        finally:
            server.shutdown()
            thread.join()
    listing = (["/"] if deep else []) + ["/openapi.json"]
    if record["status"] == "PASS" and requests != listing * 2 + [expected]:
        record.update(status="FAIL", reason="unexpected_requests")
    return {"case": task["id"], "status": record["status"], "reason": record["reason"],
            "requests": requests}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    digest = eval_sites.digest_file(binary)
    rows = [evaluate(binary, case, deep) for deep in (False, True) for case in CASES]
    eval_sites.require(eval_sites.digest_file(binary) == digest, "binary changed")
    passed = sum(row["status"] == "PASS" for row in rows)
    with args.output.open("x") as output:
        json.dump({"sha256": digest, "passed": passed, "cases": rows}, output, indent=2)
        output.write("\n")
    print(f"{passed}/{len(rows)} passed")
    return int(passed != len(rows))


if __name__ == "__main__":
    raise SystemExit(main())
