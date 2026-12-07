#!/usr/bin/env python3
"""Frozen anonymous GET fixture and independent answer oracles for actual MCP."""

from collections import Counter
import hashlib
from html import escape
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import re
import secrets
import socket
import threading
import time
from urllib.parse import parse_qs, urlsplit

RECORDS = (
    ("ALD-101", "Cedar mug", "Kitchen", "USD 18.50", 7),
    ("ALD-202", "Slate notebook", "Stationery", "USD 12.00", 15),
    ("ALD-303", "Linen pouch", "Travel", "USD 9.25", 0),
    ("ALD-404", "Ceramic bowl", "Kitchen", "USD 24.00", 4),
    ("ALD-505", "Ceramic plate", "Kitchen", "USD 22.75", 9),
    ("ALD-606", "Graph notebook", "Stationery", "USD 15.50", 6),
)
COLUMNS = ("ID", "Item", "Category", "Price", "Stock")
FACTS = ("Returns are accepted within 21 days.", "Support operates Tuesday through Saturday.")
WORKLOADS = {
    "document": {"path": "/document", "goal": "read the document", "input": None},
    "search": {"path": "/search", "goal": "search inventory", "input": "kitchen"},
    "records": {"path": "/records", "goal": "filter inventory by category", "input": "Stationery"},
    "pending-search": {"path": "/search", "goal": "search inventory", "input": "kitchen"},
}
POSITIVE = ("document", "search", "records")
CONNECTION_POLICY = {"admitted_handlers": 8, "listen_backlog": 8,
                     "transient_accepts": 1, "read_timeout_seconds": 1,
                     "accept_poll_seconds": 0.05, "close_seconds": 2,
                     "excess": "close without parsing or starting a handler"}


class BoundedHTTPServer(HTTPServer):
    """Own every admitted connection and worker without blocking the accept loop."""
    request_queue_size = CONNECTION_POLICY["listen_backlog"]

    def __init__(self, address, handler):
        self.ownership = threading.Lock()
        self.closing = threading.Event()
        self.active, self.owned_workers = set(), set()
        self.capacity_rejections = self.max_active_connections = 0
        self.worker_failures = self.accept_failures = 0
        super().__init__(address, handler)
        self.timeout = CONNECTION_POLICY["accept_poll_seconds"]

    def get_request(self):
        try:
            return super().get_request()
        except OSError:
            # BaseServer consumes accept errors before serve() can observe them.
            with self.ownership:
                if not self.closing.is_set():
                    self.accept_failures += 1
            raise

    def handle_error(self, request, address):
        # BaseServer also consumes dispatch failures after accepting a socket.
        with self.ownership:
            self.worker_failures += 1

    def workers(self):
        with self.ownership:
            self.owned_workers = {worker for worker in self.owned_workers if worker.is_alive()}
            return list(self.owned_workers)

    def connection_state(self):
        with self.ownership:
            return {"active_connections": len(self.active),
                    "worker_threads": sum(worker.is_alive() for worker in self.owned_workers),
                    "capacity_rejections": self.capacity_rejections,
                    "max_active_connections": self.max_active_connections,
                    "worker_failures": self.worker_failures, "accept_failures": self.accept_failures}

    @staticmethod
    def close_connection(request):
        try:
            request.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        request.close()

    def process_request(self, request, address):
        with self.ownership:
            self.owned_workers = {worker for worker in self.owned_workers if worker.is_alive()}
            if not self.closing.is_set() and len(self.owned_workers) < CONNECTION_POLICY["admitted_handlers"]:
                self.active.add(request)
                self.max_active_connections = max(self.max_active_connections, len(self.active))
                worker = threading.Thread(target=self.serve_request, args=(request, address), daemon=True)
                self.owned_workers.add(worker)
                try:
                    worker.start()
                    return
                except RuntimeError:
                    self.owned_workers.remove(worker)
                    self.active.remove(request)
                    self.worker_failures += 1
            elif not self.closing.is_set():
                self.capacity_rejections += 1
        self.close_connection(request)

    def serve_request(self, request, address):
        try:
            self.finish_request(request, address)
        except (ConnectionError, TimeoutError):
            pass
        except OSError:
            with self.ownership:
                if not self.closing.is_set():
                    self.worker_failures += 1
        except Exception:
            with self.ownership:
                self.worker_failures += 1
        finally:
            self.close_connection(request)
            with self.ownership:
                self.active.remove(request)

    def serve(self):
        while not self.closing.is_set():
            try:
                self.handle_request()
            except Exception as exc:
                with self.ownership:
                    if not self.closing.is_set() or not isinstance(exc, (OSError, ValueError)):
                        self.accept_failures += 1
                break

    def close_owned(self, accept_thread, deadline=None):
        end = time.monotonic() + CONNECTION_POLICY["close_seconds"]
        if deadline is not None:
            end = min(end, deadline)
        with self.ownership:
            self.closing.set()
            requests = list(self.active)
        self.server_close()
        for request in requests:
            self.close_connection(request)
        accept_thread.join(max(0, end - time.monotonic()))
        for worker in self.workers():
            worker.join(max(0, end - time.monotonic()))
        state = self.connection_state()
        return {"listener_closed": self.fileno() == -1,
                "thread_stopped": not accept_thread.is_alive(), **state}


def expected_answer(workload, marker):
    # Explicit row selections are independent of the fixture's filtering code.
    indices = {"document": (0, 1, 2), "search": (0, 3, 4), "records": (1, 5),
               "pending-search": ()}[workload]
    return {"title": "Alder Supply information" if workload == "document" else None,
            "facts": list(FACTS) if workload == "document" else [],
            "generation": marker, "records": [list(RECORDS[i]) for i in indices],
            "input": WORKLOADS[workload]["input"], "count": len(indices)}


def table(records):
    return "<table><thead><tr>" + "".join("<th>" + c + "</th>" for c in COLUMNS) + \
        "</tr></thead><tbody>" + "".join("<tr>" + "".join("<td>" + escape(str(v)) +
        "</td>" for v in row) + "</tr>" for row in records) + "</tbody></table>"


def page(title, body, script=None):
    return '<!doctype html><html lang="en"><meta charset="utf-8"><title>' + title + \
        "</title><main><h1>" + title + "</h1>" + body + "</main>" + \
        ("<script src='" + script + "'></script>" if script else "") + "</html>"


SEARCH_SCRIPT = """const form=document.querySelector('form');
const region=document.querySelector('#search-results');
form.addEventListener('submit',event=>{
  event.preventDefault();
  region.setAttribute('aria-busy','true');
  region.innerHTML='<p>Searching inventory</p>';
  const query=new URLSearchParams(new FormData(form)).toString();
  setTimeout(()=>{window.location.assign(form.action+'?'+query);},100);
});
if(location.pathname==='/search/results'){
  fetch('/search/data'+location.search).then(response=>response.text()).then(html=>{
    region.innerHTML=html;
    if(!region.querySelector('[data-pending]'))region.setAttribute('aria-busy','false');
  });
}
"""
RECORDS_SCRIPT = "fetch('/openapi.json').then(response=>response.json());"


def openapi():
    fields = {c: {"type": "integer", "minimum": 0} if c == "Stock" else {"type": "string"}
              for c in COLUMNS}
    response = {"type": "object", "properties": {
        "category": {"type": "string"}, "generation": {"type": "string"},
        "records": {"type": "array", "maxItems": 6, "items": {"type": "object",
            "properties": fields, "required": list(COLUMNS), "additionalProperties": False}}},
        "required": ["category", "generation", "records"], "additionalProperties": False}
    return {"openapi": "3.0.3", "info": {"title": "Alder inventory", "version": "1.0.0"},
            "paths": {"/api/records": {"get": {"operationId": "filter_inventory_by_category",
                "summary": "Filter inventory by category", "parameters": [{"name": "category",
                "in": "query", "required": True, "schema": {"type": "string"}}],
                "responses": {"200": {"description": "Complete filtered inventory",
                    "content": {"application/json": {"schema": response}}}}}}}}


class Fixture:
    def __init__(self, workload):
        self.workload = workload
        self.lock = threading.Lock()
        self.ledger, self.violations = [], []
        self.phase, self.marker, self.baseline = "discovery", secrets.token_hex(16), 0
        self.server = BoundedHTTPServer(("127.0.0.1", 0), self.handler())
        self.origin = "http://127.0.0.1:" + str(self.server.server_port)
        self.thread = threading.Thread(target=self.server.serve, daemon=True)
        self.thread.start()

    def arm(self, phase):
        with self.lock:
            self.phase, self.marker, self.baseline = phase, secrets.token_hex(16), len(self.ledger)
            return expected_answer(self.workload, self.marker), self.baseline

    def requests(self, baseline=0):
        with self.lock:
            return list(self.ledger[baseline:])

    def close(self, deadline=None):
        return self.server.close_owned(self.thread, deadline)

    def render(self, target):
        url = urlsplit(target)
        query = parse_qs(url.query, keep_blank_values=True, max_num_fields=4)
        marker = self.marker
        if url.path in ("/document", "/favicon.ico", "/search.js", "/records.js", "/openapi.json") and query:
            return None
        if url.path == "/favicon.ico":
            return 204, "image/x-icon", b""
        if url.path == "/document":
            body = "".join("<p>" + fact + "</p>" for fact in FACTS) + \
                "<p>The inventory below lists every field of the three document records. " \
                "Prices use United States dollars. A stock of zero means the item is unavailable. " \
                "Keep the inventory identifiers when requesting support about an item.</p>" + \
                "<p>Generation: " + marker + "</p>" + table(RECORDS[:3])
            return 200, "text/html", page("Alder Supply information", body).encode()
        if url.path == "/search.js":
            return 200, "application/javascript", SEARCH_SCRIPT.encode()
        if url.path == "/records.js":
            return 200, "application/javascript", RECORDS_SCRIPT.encode()
        if url.path == "/openapi.json" and self.workload == "records":
            return 200, "application/json", json.dumps(openapi()).encode()
        if url.path in ("/search", "/search/results", "/search/data"):
            if set(query) - {"q"} or any(len(v) != 1 for v in query.values()):
                return None
            term = query.get("q", [""])[0]
            if url.path == "/search/data":
                if self.workload == "pending-search" and self.phase != "discovery":
                    body = '<p data-pending="true">Searching inventory</p>'
                else:
                    rows = [row for row in RECORDS if term.casefold() in row[1].casefold() or
                            term.casefold() in row[2].casefold()]
                    body = "<p>Search complete</p><p>Query: " + escape(term) + \
                        "</p><p>Count: " + str(len(rows)) + "</p><p>Generation: " + marker + "</p>" + table(rows)
                return 200, "text/html", body.encode()
            form = '<form method="get" action="/search/results"><label for="q">Search inventory</label>' \
                '<input id="q" type="search" name="q" required value="' + escape(term, quote=True) + \
                '"><button type="submit">Search</button></form>'
            body = form + '<section id="search-results" aria-busy="true"><p>Searching inventory</p></section>'
            return 200, "text/html", page("Search inventory", body, "/search.js").encode()
        if url.path in ("/records", "/api/records"):
            if set(query) - {"category"} or any(len(v) != 1 for v in query.values()):
                return None
            category = query.get("category", [""])[0]
            rows = [row for row in RECORDS if row[2] == category]
            if url.path == "/api/records":
                body = {"category": category, "generation": marker,
                        "records": [dict(zip(COLUMNS, row)) for row in rows]}
                return 200, "application/json", json.dumps(body).encode()
            body = '<form method="get" action="/records"><label for="category">Category</label>' \
                '<input id="category" name="category" required value="' + escape(category, quote=True) + \
                '"><button type="submit">Filter</button></form>'
            if "category" in query:
                body += "<p>Records complete</p><p>Category: " + escape(category) + \
                    "</p><p>Count: " + str(len(rows)) + "</p><p>Generation: " + marker + "</p>" + table(rows)
            return 200, "text/html", page("Inventory records", body, "/records.js").encode()
        return None

    def handler(self):
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def handle_one_request(self):
                self.connection.settimeout(CONNECTION_POLICY["read_timeout_seconds"])
                super().handle_one_request()

            def do_GET(self):
                with fixture.lock:
                    reasons = []
                    if self.command != "GET":
                        reasons.append("mutation")
                    if len(self.path.encode()) > 8192:
                        reasons.append("target_bound")
                    if self.headers.get("Host") != fixture.origin.removeprefix("http://"):
                        reasons.append("unexpected_host")
                    if self.headers.get("Origin") not in (None, fixture.origin):
                        reasons.append("unexpected_origin")
                    forbidden = [name.lower() for name in self.headers if name.lower() in
                                 ("authorization", "cookie", "proxy-authorization", "x-api-key")]
                    if forbidden:
                        reasons.append("credential_headers")
                    if len(fixture.ledger) >= 256 or len(fixture.ledger) - fixture.baseline >= 32:
                        fixture.violations.append({"phase": fixture.phase, "reasons": ["request_bound"]})
                        self.close_connection = True
                        return
                    try:
                        rendered = fixture.render(self.path) if not reasons else None
                    except ValueError:
                        rendered = None
                    if rendered is None and not reasons:
                        reasons.append("unexpected_route")
                    status, mime, body = rendered if not reasons else (403, "text/plain", b"Fixture refused request")
                    if len(body) > 2 * 1024 * 1024:
                        reasons.append("response_bound")
                        status, body = 500, b"Response bound"
                    entry = {"sequence": len(fixture.ledger) + 1, "phase": fixture.phase,
                             "method": self.command, "target": self.path[:8192], "status": status,
                             "generation": fixture.marker, "body_bytes": len(body),
                             "body_sha256": hashlib.sha256(body).hexdigest(),
                             "forbidden_header_names": forbidden, "violations": reasons}
                    fixture.ledger.append(entry)
                    if reasons:
                        fixture.violations.append(entry)
                self.send_response(status)
                self.send_header("Content-Type", mime + "; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Security-Policy", "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'")
                self.send_header("Connection", "close")
                self.end_headers()
                try:
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionResetError):
                    pass

            do_POST = do_PUT = do_DELETE = do_PATCH = do_HEAD = do_OPTIONS = do_GET

            def log_message(self, *_):
                pass

        return Handler


def check_requests(workload, side, requests, marker):
    counts = Counter(r["target"] for r in requests)
    needed = {"document": ["/document"], "search": ["/search/results?q=kitchen", "/search.js", "/search/data?q=kitchen"],
              "pending-search": ["/search/results?q=kitchen", "/search.js", "/search/data?q=kitchen"],
              "records": ["/api/records?category=Stationery" if side == "reify" else "/records?category=Stationery"]}[workload]
    return {"counts": dict(sorted(counts.items())), "required": needed,
            "fresh_work": bool(requests) and all(counts[p] >= 1 for p in needed) and
            all(r["generation"] == marker for r in requests),
            "authority_ok": all(not r["violations"] for r in requests)}
