#!/usr/bin/env python3
"""Reproducible real-CLI mixed API/document fixture, using only Python stdlib.

Origin, gateway and client are separate processes. API discovery may use Chromium
outside timing. Mounted calls are browser-free. Closed-loop rates are not capacity.
"""
import argparse
from collections import Counter
from contextlib import contextmanager
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path, PurePosixPath
from queue import Empty, Full, Queue
import random
import re
import signal
import shutil
import socket
import statistics
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import traceback
import tomllib
from urllib.parse import parse_qs, urlsplit

PROTOCOL = "2026-07-28"
MIB = 1024 * 1024
BASELINE_COMMIT = "f7ac1a937d6958190a4843a7caa7186caf0ba95f"
CANDIDATE_COMMIT = "8e0a53dec0157940c7139aeea4dd280410534a0d"
COMPOSITE_INPUTS = {
    "base_archive": "b68998f77007b89b407230482b245e1ae7b3a8fcb9a54695c710e1d4e5560120",
    "prior13_patch": "679af9ec035d8a1f301aadd7510c45e45215fca1baaf142deba8cfb95531ac09",
    "preserved_input": "d48931f0a606780c59ec5bd00f6281a8749256bcce74afe736e95bdcf8dff5f5",
}
WEIGHTS = {
    "api_small_miss_json": 15, "api_large_nostore_sse": 10,
    "api_large_projected_nostore_json": 15, "api_small_hit_sse": 15,
    "api_expired_json": 10, "document_small_nostore_json": 15,
    "document_large_nostore_sse": 10, "document_large_hit_json": 10,
}
CONFIG = {
    "schema_version": 1, "seed": 290829, "weights_percent": WEIGHTS,
    "requests_per_batch": 400, "pairs": 5, "concurrency": [1, 8, 32],
    "origin_delay_ms": 5, "request_deadline_seconds": 20,
    "batch_deadline_seconds": 120, "startup_deadline_seconds": 45,
    "max_response_bytes": 4 * MIB, "max_origin_requests": 20000,
    "small_records": 4, "large_records": 48, "record_description_bytes": 192,
    "small_document_paragraphs": 8, "large_document_paragraphs": 160,
    "p95_min_observations": 200, "p99_min_observations": 1000,
    "percentile_index": "floor((n - 1) * p + 0.5), clamped to n - 1",
    "acceptance": {
        "useful_output_errors": 0, "unexpected_refusals": 0,
        "all_five_pair_signs": True, "minimum_median_gain_percent": 5,
        "gain_exceeds_paired_delta_range": True,
        "maximum_closed_loop_useful_throughput_regression_percent": 5,
        "stratum_regression_percent": 10, "stratum_regression_ms": 1,
        "cpu_per_request_increase_percent": 15,
        "gateway_peak_rss_increase_percent": 15, "gateway_peak_rss_increase_mib": 16,
    },
    "aggregate_formula": "actual mixed useful completions / measured batch wall seconds",
    "descriptive_formula": "sum(weight_i / 100 * median(successful stratum_i latency_ms))",
    "scope": "synthetic loopback fixture on shared host, no production traffic distribution or capacity claim",
}
# This is parent-side containment after the declared batch deadline or a worker
# failure. It bounds cancellation cleanup without extending any request or batch
# deadline used by the workload.
WORKER_CANCELLATION_GRACE_SECONDS = 2
ARRIVAL_PROTOCOL = {
    "schema_version": 1, "requests": 400, "pairs": 5, "max_inflight": 64,
    "diagnostic_rates_rps": [20, 30, 40, 80], "ceiling_rps": 80,
    "initial_healthy_rate_rps": 20, "maximum_dispatch_delay_ms": 50,
    "scheduled_p95_ms": 1000, "scheduled_p99_ms": 3000,
    "quality": "all planned arrivals offered/dispatched/completed/useful, zero errors/refusals/count/cleanup failures",
    "selection": "highest diagnostic rate meeting every budget in both arms; no upward interpolation",
    "tail_minima": "p95>=200 useful; p99>=1000 pooled useful; retain five pair ids",
    "resource_guards": "gateway/client CPU per useful <= baseline*1.15; gateway peak RSS increase not both >15% and >16MiB; p95/p99 increase not both >15% and >1ms",
    "capacity_scope": "bounded fixed-rate synthetic envelope; no completion-driven arrival scheduling",
}

def require(condition, message):
    if not condition:
        raise ValueError(message)

class UnsupportedCapability(RuntimeError):
    """A required frozen workload could not be exposed by this release/environment."""

def encoded(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()

def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(MIB), b""):
            digest.update(block)
    return digest.hexdigest()

def source_identity(source, archive, commit):
    source, archive = Path(source).resolve(strict=True), Path(archive).resolve(strict=True)
    with archive.open("rb") as stream:
        require(subprocess.check_output(["git", "get-tar-commit-id"], stdin=stream, text=True).strip() == commit,
                "source archive commit mismatch")
    digest, expected = hashlib.sha256(), set()
    with tarfile.open(archive) as snapshot:
        for member in sorted(snapshot.getmembers(), key=lambda entry: entry.name):
            if member.isdir():
                continue
            require(member.isfile(), "unsupported source archive member")
            expected.add(member.name)
            path = source / member.name
            require(path.is_file() and not path.is_symlink() and path.read_bytes() == snapshot.extractfile(member).read(),
                    "source differs from immutable archive: " + member.name)
            digest.update(member.name.encode() + b"\0")
            digest.update(path.read_bytes())
    require({p.relative_to(source).as_posix() for p in source.rglob("*") if p.is_file()} == expected,
            "source snapshot has extra or missing files")
    return {"source_path": str(source), "archive_path": str(archive), "source_commit": commit,
            "archive_sha256": sha(archive), "source_tree_sha256": digest.hexdigest(),
            "lock_sha256": sha(source / "Cargo.lock"), "manifest_sha256": sha(source / "Cargo.toml"),
            "cli_manifest_sha256": sha(source / "crates/reify-cli/Cargo.toml"),
            "cli_src_sha256": sha(source / "crates/reify-cli/src/main.rs")}

def safe_source_members(snapshot):
    """The source snapshot permits regular files and directories only."""
    seen, members = set(), []
    for member in snapshot.getmembers():
        path = PurePosixPath(member.name)
        require(path.parts and path.parts[0] != ".git" and member.name == path.as_posix() and not path.is_absolute() and
                all(part not in ("", ".", "..") for part in path.parts), "unsafe source member path")
        require(member.name not in seen, "duplicate source member path")
        require(member.isdir() or member.isfile(), "source links and special files are unsupported")
        seen.add(member.name)
        members.append(member)
    return members

def source_inventory(source):
    source = Path(source)
    files, digest = [], hashlib.sha256()
    for path in sorted(source.rglob("*"), key=lambda item: item.relative_to(source).as_posix()):
        require(not path.is_symlink(), "source snapshot contains a link")
        if path.is_dir():
            continue
        require(path.is_file(), "source snapshot contains a special file")
        require(path.stat().st_nlink == 1, "source snapshot contains a hardlink")
        name, body = path.relative_to(source).as_posix(), path.read_bytes()
        files.append({"path": name, "sha256": hashlib.sha256(body).hexdigest(),
                      "size_bytes": len(body), "mode": path.stat().st_mode & 0o777})
        digest.update(name.encode() + b"\0" + body)
    return files, digest.hexdigest()

def composite_source_identity(source, archive, sidecar):
    """Reconstruct ordered coordinator patches from the released candidate base."""
    source, archive, sidecar = (Path(path).resolve(strict=True) for path in (source, archive, sidecar))
    provenance = json.loads(sidecar.read_text())
    require(provenance.get("schema_version") == 1 and provenance.get("kind") == "reify-composite-source-v1",
            "unsupported composite source sidecar")
    require(provenance["base_commit"] == CANDIDATE_COMMIT, "composite source base mismatch")
    require(sha(archive) == provenance["archive_sha256"], "composite archive hash mismatch")
    inventory, tree = source_inventory(source)
    require(inventory == provenance["members"] and tree == provenance["source_tree_sha256"],
            "composite source inventory/tree mismatch")
    with tarfile.open(archive) as snapshot:
        members = safe_source_members(snapshot)
        archived, tar_inventory, directories = [], [], set()
        for member in sorted(members, key=lambda item: item.name):
            item = {"path": member.name, "kind": "directory" if member.isdir() else "file",
                    "size_bytes": member.size, "mode": member.mode & 0o777}
            if member.isdir():
                directories.add(member.name)
                tar_inventory.append(item)
                continue
            body = snapshot.extractfile(member).read()
            item["sha256"] = hashlib.sha256(body).hexdigest()
            tar_inventory.append(item)
            directories.update(parent.as_posix() for parent in PurePosixPath(member.name).parents if parent.parts)
            archived.append({"path": member.name, "sha256": hashlib.sha256(body).hexdigest(),
                             "size_bytes": len(body), "mode": member.mode & 0o777})
        require(archived == inventory, "composite archive/extracted inventory mismatch")
        require(tar_inventory == provenance["tar_members"], "composite complete tar inventory mismatch")
        require({path.relative_to(source).as_posix() for path in source.rglob("*") if path.is_dir()} == directories,
                "source snapshot has extra or missing directories")
    base = Path(provenance["base_archive"]["path"]).resolve(strict=True)
    require(sha(base) == provenance["base_archive"]["sha256"] == COMPOSITE_INPUTS["base_archive"],
            "base archive changed")
    with base.open("rb") as stream:
        require(subprocess.check_output(["git", "get-tar-commit-id"], stdin=stream, text=True).strip() ==
                provenance["base_commit"], "composite base archive commit mismatch")
    preserved = Path(provenance["preserved_input"]["path"]).resolve(strict=True)
    require(sha(preserved) == provenance["preserved_input"]["sha256"] == COMPOSITE_INPUTS["preserved_input"],
            "prior13 source receipt changed")
    frozen = json.loads(preserved.read_text())
    require(frozen["base_revision"] == CANDIDATE_COMMIT and len(frozen["preserved_files"]) == 13,
            "prior13 source receipt mismatch")
    layers = provenance["layers"]
    require(layers and layers[0]["name"] == "prior13" and len({layer["name"] for layer in layers}) == len(layers),
            "composite layers must start with unique prior13 checkpoint")
    require(layers[0]["patch_sha256"] == COMPOSITE_INPUTS["prior13_patch"], "unreviewed prior13 patch")
    checkpoints = []
    with tempfile.TemporaryDirectory(prefix="composite-verify-", dir=source.parent) as temporary:
        reconstructed = Path(temporary)
        with tarfile.open(base) as snapshot:
            safe_source_members(snapshot)
            snapshot.extractall(reconstructed, filter="data")
        apply_env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        apply_env.update(GIT_CEILING_DIRECTORIES=str(reconstructed.parent), GIT_CONFIG_NOSYSTEM="1",
                         GIT_CONFIG_GLOBAL="/dev/null")
        for layer in layers:
            patch = Path(layer["patch_path"]).resolve(strict=True)
            require(sha(patch) == layer["patch_sha256"], "composite patch changed: " + layer["name"])
            # A restrictive service umask otherwise changes rewritten file modes
            # and makes the mode-aware inventory reject identical source content.
            subprocess.run(["git", "apply", "--check", str(patch)], cwd=reconstructed, check=True,
                           env=apply_env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, umask=0o022)
            subprocess.run(["git", "apply", str(patch)], cwd=reconstructed, check=True,
                           env=apply_env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, umask=0o022)
            layer_inventory, layer_tree = source_inventory(reconstructed)
            require(layer_tree == layer["source_tree_sha256"] and
                    hashlib.sha256(encoded(layer_inventory)).hexdigest() == layer["inventory_sha256"],
                    "reconstructed patch checkpoint mismatch: " + layer["name"])
            if layer["name"] == "prior13":
                require(all(sha(reconstructed / item["path"]) == item["sha256"]
                            for item in frozen["preserved_files"]), "prior13 checkpoint differs from reviewed files")
            checkpoints.append({"name": layer["name"], "patch_sha256": sha(patch),
                                "source_tree_sha256": layer_tree, "inventory_sha256": layer["inventory_sha256"]})
        require(layer_inventory == inventory and layer_tree == tree, "reconstructed final source differs from snapshot")
    return {"kind": provenance["kind"], "source_path": str(source), "archive_path": str(archive),
            "source_commit": provenance["base_commit"], "archive_sha256": sha(archive), "source_tree_sha256": tree,
            "sidecar_path": str(sidecar), "sidecar_sha256": sha(sidecar), "layers": checkpoints,
            "lock_sha256": sha(source / "Cargo.lock"), "manifest_sha256": sha(source / "Cargo.toml"),
            "cli_manifest_sha256": sha(source / "crates/reify-cli/Cargo.toml"),
            "cli_src_sha256": sha(source / "crates/reify-cli/src/main.rs")}

def current_source_identity(identity):
    if identity.get("kind") == "reify-composite-source-v1":
        return composite_source_identity(identity["source_path"], identity["archive_path"], identity["sidecar_path"])
    require("kind" not in identity, "unknown source identity kind")
    return source_identity(identity["source_path"], identity["archive_path"], identity["source_commit"])

def build_tools():
    result = {}
    for name in ("rustc", "cargo"):
        executable = shutil.which(name)
        require(executable is not None, "missing build tool: " + name)
        path = Path(executable).resolve(strict=True)
        if path.name == "rustup":
            path = Path(subprocess.check_output([str(path), "which", name], text=True).strip()).resolve(strict=True)
        result[name] = {"path": str(path), "sha256": sha(path),
                        "version": subprocess.check_output([str(path), "--version", "--verbose"], text=True).strip()}
    return result

def write_json(path, value):
    Path(path).write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")

def records(large=False):
    count = CONFIG["large_records" if large else "small_records"]
    return [{"id": i, "name": f"Fixture record {i:03d}", "amount": i * 13 + 7,
             "description": (f"Record {i:03d} complete fixture content. " + "abcdefghijklmnopqrstuvwxyz" * 8)
             [:CONFIG["record_description_bytes"]]} for i in range(count)]

def api_body(mode):
    rows = records(mode == "large-nostore")
    return {"dataset": "reify-production-mixed-v1", "source": "/api/" + mode,
            "total": len(rows), "items": rows}

def paragraphs(large):
    count = CONFIG["large_document_paragraphs" if large else "small_document_paragraphs"]
    return [f"Paragraph {i:03d}. Complete deterministic document content for record {i:03d}. "
            "All identifiers, amounts and provenance must reach the caller without omission."
            for i in range(count)]

def document_body(large):
    return ("<!doctype html><html><head><title>Mixed fixture document</title></head><body><main>"
            "<h1>Mixed fixture document</h1>" + "".join("<p>" + p + "</p>" for p in paragraphs(large)) +
            "</main></body></html>").encode()

def openapi():
    item = {"type": "object", "required": ["id", "name", "amount", "description"],
            "additionalProperties": False, "properties": {"id": {"type": "integer"},
            "name": {"type": "string"}, "amount": {"type": "integer"}, "description": {"type": "string"}}}
    schema = {"type": "object", "additionalProperties": False,
              "required": ["dataset", "source", "total", "items"], "properties": {
                  "dataset": {"type": "string"}, "source": {"type": "string"},
                  "total": {"type": "integer"}, "items": {"type": "array", "items": item}}}
    paths = {}
    for mode in ("small-miss", "large-nostore", "small-hit", "expired"):
        paths["/api/" + mode] = {"get": {
            "operationId": "read_" + mode.replace("-", "_"), "summary": "Read complete fixture records " + mode,
            "parameters": [{"name": "nonce", "in": "query", "required": True,
                            "schema": {"type": "string", "maxLength": 80}}],
            "responses": {"200": {"description": "Complete records", "content": {
                "application/json": {"schema": schema}}}}}}
    return {"openapi": "3.0.3", "info": {"title": "Mixed fixture records", "version": "1.0.0"}, "paths": paths}

def serve_origin(directory):
    ledger, mutex, admission = [], threading.Lock(), threading.BoundedSemaphore(96)
    class Server(ThreadingHTTPServer):
        daemon_threads = True
        request_queue_size = 96
        def process_request(self, request, address):
            if not admission.acquire(blocking=False):
                request.close()
                with mutex:
                    ledger.append({"violation": "connection_bound"})
                return
            super().process_request(request, address)
        def process_request_thread(self, request, address):
            try:
                super().process_request_thread(request, address)
            finally:
                admission.release()
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def setup(self):
            super().setup()
            self.connection.settimeout(10)
            # Headers and body use separate writes. Avoid a delayed-ACK pause
            # becoming an unintended part of the declared origin delay.
            self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        def do_GET(self):
            received = time.monotonic()
            parsed = urlsplit(self.path)
            if parsed.path == "/__ledger":
                with mutex:
                    body = encoded(ledger)
                return self.reply(200, "application/json", body, "no-store")
            bad = self.command != "GET" or len(self.path) > 1024 or any(
                self.headers.get(key) for key in ("Authorization", "Cookie", "X-Api-Key", "X-Reify-Tenant"))
            mode, body, mime, cache, status = None, b"", "text/html", "no-store", 200
            if not bad and parsed.path == "/catalog":
                body = b"<!doctype html><html><title>Fixture records</title><main><h1>Fixture records</h1></main><script src='/catalog.js'></script></html>"
            elif not bad and parsed.path == "/catalog.js":
                mime, body = "application/javascript", b"fetch('/openapi.json').then(r=>r.json());"
            elif not bad and parsed.path == "/openapi.json":
                mime, body = "application/json", encoded(openapi())
            elif not bad and parsed.path.startswith("/api/"):
                mode = parsed.path.removeprefix("/api/")
                query = parse_qs(parsed.query, keep_blank_values=True)
                bad = mode not in ("small-miss", "large-nostore", "small-hit", "expired") or set(query) != {"nonce"}
                if not bad:
                    mime, body = "application/json", encoded(api_body(mode))
                    cache = "no-store" if mode == "large-nostore" else (
                        "max-age=0, must-revalidate" if mode == "expired" else "max-age=300")
            elif not bad and parsed.path in ("/docs/small-nostore", "/docs/large-nostore", "/docs/large-hit"):
                body = document_body("large" in parsed.path)
                cache = "max-age=300" if parsed.path.endswith("-hit") else "no-store"
            elif not bad and parsed.path == "/favicon.ico":
                status = 204
            else:
                status, bad = 404, True
            if bad:
                status, body, mime = 403, b"Fixture refused request", "text/plain"
            etag = '"' + hashlib.sha256(body).hexdigest() + '"'
            conditional = self.headers.get("If-None-Match")
            if mode == "expired" and conditional == etag:
                status, body = 304, b""
                cache = "max-age=60"
            if mode or parsed.path.startswith("/docs/"):
                time.sleep(CONFIG["origin_delay_ms"] / 1000)
            with mutex:
                if len(ledger) >= CONFIG["max_origin_requests"]:
                    status, body, bad = 429, b"Fixture request bound", True
                ledger.append({"target": self.path, "status": status, "body_bytes": len(body),
                    "body_sha256": hashlib.sha256(body).hexdigest(), "conditional": bool(conditional),
                    "connection": self.client_address[1], "received_monotonic": received,
                    "complete_monotonic": time.monotonic(), "violation": bool(bad)})
            self.reply(status, mime, body, cache, etag)
        do_POST = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = do_HEAD = do_GET
        def reply(self, status, mime, body, cache, etag=None):
            self.send_response(status)
            self.send_header("Content-Type", mime + "; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", cache)
            if etag:
                self.send_header("ETag", etag)
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass
        def log_message(self, *_):
            pass
    server = Server(("127.0.0.1", 0), Handler)
    write_json(Path(directory) / "origin-ready.json", {"port": server.server_port, "pid": os.getpid()})
    try:
        server.serve_forever(poll_interval=0.1)
    finally:
        server.server_close()

class Rpc:
    def __init__(self, port, tenant="a"):
        self.port, self.tenant, self.connection, self.connections, self.requests = port, tenant, None, 0, 0
    def close(self):
        if self.connection:
            self.connection.close()
            self.connection = None
    def abort(self):
        connection = self.connection
        active_socket = getattr(self, "active_socket", None) or (connection.sock if connection else None)
        if active_socket:
            try:
                active_socket.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                active_socket.close()
            except OSError:
                pass
    def call(self, method, params, request_id, mount=None, sse=False, selector=None, token=True,
             absolute_deadline=None):
        self.requests += 1
        request_deadline = time.monotonic() + CONFIG["request_deadline_seconds"]
        if absolute_deadline is not None:
            request_deadline = min(request_deadline, absolute_deadline)
        require(request_deadline > time.monotonic(), "absolute request deadline before dispatch")
        if not self.connection:
            self.connection = HTTPConnection("127.0.0.1", self.port,
                                             timeout=max(0.001, request_deadline - time.monotonic()))
            self.connections += 1
        params = {**params, "_meta": {"io.modelcontextprotocol/protocolVersion": PROTOCOL,
                                    "io.modelcontextprotocol/clientCapabilities": {}}}
        if mount:
            params["_meta"]["reify/mount"] = mount
        headers = {"Content-Type": "application/json", "Accept": "text/event-stream" if sse else "application/json",
                   "MCP-Protocol-Version": PROTOCOL, "Mcp-Method": method,
                   "x-reify-tenant": selector or self.tenant}
        if token:
            headers["Authorization"] = "Bearer fixture-tenant-" + self.tenant + "-local-only"
        if method == "tools/call":
            headers["Mcp-Name"] = params["name"]
        watchdog = None
        deadline = request_deadline
        expired = threading.Event()
        def abort_deadline():
            expired.set()
            self.abort()
        try:
            # The fixture always connects to numeric loopback. Publish its socket
            # before connect so the same watchdog interrupts connect and body reads.
            connecting = self.connection.sock is None
            if connecting:
                self.connection.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                self.connection.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            self.active_socket = self.connection.sock
            remaining = deadline - time.monotonic()
            require(remaining > 0, "absolute request deadline before dispatch")
            self.active_socket.settimeout(remaining)
            watchdog = threading.Timer(remaining, abort_deadline)
            watchdog.daemon = True
            watchdog.start()
            if connecting:
                self.active_socket.connect(("127.0.0.1", self.port))
            remaining = deadline - time.monotonic()
            require(not expired.is_set() and remaining > 0, "absolute request deadline before dispatch")
            self.active_socket.settimeout(remaining)
            self.connection.request("POST", "/mcp", body=encoded({"jsonrpc": "2.0", "id": request_id,
                "method": method, "params": params}), headers=headers)
            response = self.connection.getresponse()
            body = response.read(CONFIG["max_response_bytes"] + 1)
            require(not expired.is_set() and time.monotonic() <= deadline, "absolute request deadline exceeded")
            require(len(body) <= CONFIG["max_response_bytes"], "gateway response exceeds bound")
            metadata = {key.lower(): value for key, value in response.getheaders()}
            if response.will_close:
                self.close()
            if response.status != 200:
                try:
                    failure = json.loads(body)
                except (ValueError, UnicodeError):
                    failure = {}
                return {**(failure if isinstance(failure, dict) else {}), "http_status": response.status,
                        "raw_sha256": hashlib.sha256(body).hexdigest()}, metadata
            if sse:
                values = [json.loads(line[5:].strip()) for line in body.decode().splitlines() if line.startswith("data:")]
                require(len(values) == 1, "expected one complete SSE response")
                value = values[0]
            else:
                value = json.loads(body)
            require(value.get("id") == request_id and value.get("jsonrpc") == "2.0", "RPC identity mismatch")
            return value, metadata
        except Exception:
            self.close()
            raise
        finally:
            if watchdog is not None:
                watchdog.cancel()
                watchdog.join()
            self.active_socket = None

def proc(pid):
    try:
        raw = Path(f"/proc/{pid}/stat").read_text()
        fields = raw[raw.rfind(")") + 2:].split()
        return {"pid": int(pid), "comm": Path(f"/proc/{pid}/comm").read_text().strip(),
                "state": fields[0], "start_ticks": int(fields[19]),
                "ppid": int(fields[1]), "cpu_seconds": (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK"),
                "rss_bytes": int(fields[21]) * os.sysconf("SC_PAGE_SIZE")}
    except (OSError, ValueError, IndexError):
        return None

def census():
    processes = [p for entry in Path("/proc").iterdir() if entry.name.isdigit() if (p := proc(entry.name))]
    memory = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        name, _, value = line.partition(":")
        if name in ("MemTotal", "MemAvailable"):
            memory[name] = int(value.split()[0]) * 1024
    disk = shutil.disk_usage(Path(__file__).resolve().parents[1])
    return {"monotonic": time.monotonic(), "loadavg": Path("/proc/loadavg").read_text().strip(), "cpu_count": os.cpu_count(),
            "memory_total_bytes": memory.get("MemTotal"), "memory_available_bytes": memory.get("MemAvailable"),
            "disk_free_bytes": disk.free, "processes": processes}

def process_descendants(snapshot, roots):
    parents = {item["pid"]: item["ppid"] for item in snapshot["processes"]}
    selected = set(roots)
    changed = True
    while changed:
        children = {pid for pid, parent in parents.items() if parent in selected}
        changed = not children.issubset(selected)
        selected.update(children)
    return [item for item in snapshot["processes"] if item["pid"] in selected - set(roots)]

def resource_sample(gateway, origin):
    return {"monotonic": time.monotonic(), "gateway": proc(gateway), "origin": proc(origin), "client": proc(os.getpid())}

def quantiles(values):
    ordered = sorted(values)
    def percentile(p):
        return ordered[min(len(ordered) - 1, int((len(ordered) - 1) * p + 0.5))] if ordered else None
    return {"n": len(values), "p50_ms": percentile(.5),
            "p95_ms": percentile(.95) if len(values) >= CONFIG["p95_min_observations"] else None,
            "p99_ms": percentile(.99) if len(values) >= CONFIG["p99_min_observations"] else None,
            "tails": "withheld below 200/1000 observations; pooled samples share process and host state"}

def useful(value, stratum):
    result = value.get("result", {})
    require(not value.get("error") and not result.get("isError") and result.get("content"), "RPC/tool error or empty result")
    text = "\n".join(block.get("text", "") for block in result["content"])
    require("[Document truncated]" not in text and "partial result" not in text.lower(), "truncated useful output")
    if stratum.startswith("api_"):
        mode = "large-nostore" if "large" in stratum else ("expired" if "expired" in stratum else
                "small-hit" if "hit" in stratum else "small-miss")
        expected = api_body(mode)
        require(result.get("structuredContent") == expected, "full API schema/content mismatch")
        visible = json.loads(text)
        if "projected" in stratum:
            require(visible == {"dataset": expected["dataset"], "source": expected["source"],
                "total": expected["total"]},
                "projected API content/count mismatch")
        else:
            require(visible == expected, "complete visible API output mismatch")
    else:
        expected = paragraphs("large" in stratum)
        require("Mixed fixture document" in text and text.count("Paragraph ") == len(expected), "document count mismatch")
        for paragraph in expected:
            require(text.count(paragraph) == 1, "document content mismatch")
    return hashlib.sha256(encoded(result)).hexdigest()

def origin_ledger(port):
    connection = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request("GET", "/__ledger")
        response = connection.getresponse()
        require(response.status == 200, "origin ledger failed")
        return json.loads(response.read(16 * MIB))
    finally:
        connection.close()

def stop(process):
    def group_alive():
        try:
            os.killpg(process.pid, 0)
            return True
        except ProcessLookupError:
            return False
    if group_alive():
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    deadline = time.monotonic() + 5
    while group_alive() and time.monotonic() < deadline:
        process.poll()
        threading.Event().wait(.05)
    if group_alive():
        os.killpg(process.pid, signal.SIGKILL)
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass
    return {"pid": process.pid, "returncode": process.returncode, "alive": process.poll() is None,
            "process_group_alive": group_alive()}

@contextmanager
def session(binary, chromium, directory):
    directory.mkdir(parents=True, exist_ok=False)
    origin_log, gateway_log = (directory / "origin.log").open("wb"), (directory / "gateway.log").open("wb")
    children, receipt = [], {}
    origin_port = None
    def record_children():
        write_json(directory / "owned-processes.json", {"runner": proc(os.getpid()),
            "children": [proc(process.pid) for process in children]})
    try:
        origin = subprocess.Popen([sys.executable, str(Path(__file__).resolve()), "origin", "--output", str(directory)],
            stdout=origin_log, stderr=subprocess.STDOUT, start_new_session=True)
        children.append(origin)
        record_children()
        deadline = time.monotonic() + 10
        while not (directory / "origin-ready.json").exists():
            require(origin.poll() is None and time.monotonic() < deadline, "origin readiness failed")
            threading.Event().wait(.05)
        origin_ready = json.loads((directory / "origin-ready.json").read_text())
        origin_port = origin_ready["port"]
        tenant_path = directory / "tenant-fixture.json"
        write_json(tenant_path, [{"tenant": t, "token": "fixture-tenant-" + t + "-local-only"} for t in ("a", "b")])
        tenant_path.chmod(0o600)
        env = {key: value for key, value in os.environ.items() if not key.startswith("REIFY_") and
               key.lower() not in ("http_proxy", "https_proxy", "all_proxy")}
        env.update({"REIFY_PROFILE_DIR": str(directory / "profiles"), "XDG_CACHE_HOME": str(directory / "cache"), "NO_COLOR": "1"})
        command = [str(binary), "--fresh", "--tenant-tokens", str(tenant_path), "--chromium", str(chromium),
                   "serve", "--host", "127.0.0.1", "--port", "0", "--warm-browser=false"]
        started = time.monotonic()
        gateway = subprocess.Popen(command, cwd=directory, env=env, stdout=gateway_log,
            stderr=subprocess.STDOUT, start_new_session=True)
        children.append(gateway)
        record_children()
        deadline, port = started + CONFIG["startup_deadline_seconds"], None
        while port is None:
            require(gateway.poll() is None and time.monotonic() < deadline, "gateway readiness failed")
            match = re.search(r"http://127\.0\.0\.1:(\d+)/mcp", (directory / "gateway.log").read_text(errors="replace"))
            if match:
                port = int(match.group(1))
            else:
                threading.Event().wait(.05)
        receipt.update({"command": command, "environment_overrides": {k: env[k] for k in ("REIFY_PROFILE_DIR", "XDG_CACHE_HOME", "NO_COLOR")},
                        "startup_ms": (time.monotonic() - started) * 1000, "gateway_pid": gateway.pid, "origin_pid": origin.pid})
        mounted, discovery = {}, []
        origin_url = "http://127.0.0.1:" + str(origin_ready["port"])
        for tenant in ("a", "b"):
            rpc = Rpc(port, tenant)
            try:
                for path in ("/catalog", "/docs/small-nostore", "/docs/large-nostore", "/docs/large-hit"):
                    before = time.monotonic()
                    value, headers = rpc.call("tools/call", {"name": "reify", "arguments": {"url": origin_url + path, "fresh": True}}, "mount-" + path)
                    write_json(directory / ("discovery-" + tenant + path.replace("/", "-") + ".json"),
                               {"response": value, "headers": headers})
                    result = value.get("result", {})
                    if path == "/catalog" and (result.get("isError") or not result.get("structuredContent", {}).get("mount")):
                        raise UnsupportedCapability("OpenAPI API discovery unavailable; compatible local Chromium may be required; API strata were not removed")
                    require(not result.get("isError") and result.get("structuredContent", {}).get("mount"), "discovery failed: " + path)
                    mount = result["structuredContent"]["mount"]
                    listing, _ = rpc.call("tools/list", {}, "list-" + path, mount)
                    tools = listing["result"]["tools"]
                    if path == "/catalog":
                        for mode in ("small-miss", "large-nostore", "small-hit", "expired"):
                            choices = [t for t in tools if t.get("_meta", {}).get("reify/provenance", {}).get("sourceEndpoint")
                                       == origin_url + "/api/" + mode]
                            if len(choices) != 1 or not choices[0].get("outputSchema"):
                                raise UnsupportedCapability("required OpenAPI API operation unavailable: " + mode + "; no stratum was removed")
                            provenance = choices[0].get("_meta", {}).get("reify/provenance", {})
                            require("openapi" in provenance.get("tags", []) and
                                    choices[0].get("annotations", {}).get("readOnlyHint") is True and
                                    choices[0].get("inputSchema", {}).get("properties", {}).get("nonce", {}).get("type") == "string",
                                    "API provenance/read-only/schema capability mismatch: " + mode)
                            expected_schema = openapi()["paths"]["/api/" + mode]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
                            require(choices[0]["outputSchema"] == expected_schema,
                                    "complete OpenAPI output schema mismatch: " + mode)
                            mounted[(tenant, "api", mode)] = (mount, choices[0]["name"])
                    else:
                        tool = next((t for t in tools if t["name"] == "read_document"), None)
                        require(tool is not None, "document reader missing")
                        mounted[(tenant, "document", path.removeprefix("/docs/"))] = (mount, tool["name"])
                    discovery.append({"tenant": tenant, "path": path, "elapsed_ms": (time.monotonic() - before) * 1000, "tools": tools})
            finally:
                rpc.close()
        receipt["discovery"] = discovery
        descendants = process_descendants(census(), [gateway.pid])
        receipt["browser_cleanup_observations"] = [{"monotonic": time.monotonic(), "descendants": descendants}]
        cleanup_deadline = time.monotonic() + 5
        while descendants and time.monotonic() < cleanup_deadline:
            threading.Event().wait(.05)
            descendants = process_descendants(census(), [gateway.pid])
            receipt["browser_cleanup_observations"].append({"monotonic": time.monotonic(), "descendants": descendants})
        receipt["gateway_descendants_after_discovery"] = descendants
        require(not descendants, "gateway retained browser/process after discovery")
        write_json(directory / "setup.json", receipt)
        yield {"port": port, "origin_port": origin_ready["port"], "gateway": gateway.pid, "origin": origin.pid,
               "mounted": mounted, "directory": directory}
    finally:
        if origin_port:
            try:
                write_json(directory / "origin-ledger-final.json", origin_ledger(origin_port))
            except Exception as exc:
                receipt["origin_ledger_final_error"] = str(exc)
        receipt["cleanup"] = [stop(process) for process in reversed(children)]
        receipt["cleanup_ok"] = all(not item["alive"] and not item["process_group_alive"] for item in receipt["cleanup"])
        token_file = directory / "tenant-fixture.json"
        try:
            token_file.unlink()
            receipt["synthetic_token_file_removed"] = True
        except FileNotFoundError:
            receipt["synthetic_token_file_removed"] = True
        origin_log.close()
        gateway_log.close()
        write_json(directory / "lifecycle.json", receipt)

def request_spec(state, stratum, tenant, nonce):
    if stratum.startswith("api_"):
        mode = "large-nostore" if "large" in stratum else ("expired" if "expired" in stratum else
               "small-hit" if "hit" in stratum else "small-miss")
        args = {"nonce": nonce if "miss" in stratum or "expired" in stratum else "stable"}
        if "projected" in stratum:
            args["_select"] = ["dataset", "source", "total"]
    else:
        mode = "small-nostore" if "small" in stratum else "large-hit" if "hit" in stratum else "large-nostore"
        args = {}
    mount, tool = state["mounted"][(tenant, "api" if stratum.startswith("api_") else "document", mode)]
    return {"name": tool, "arguments": args}, mount

def expected_origin_target(stratum, pair, concurrency, index):
    if "hit" in stratum:
        return None
    if stratum.startswith("api_"):
        mode = "large-nostore" if "large" in stratum else "expired" if "expired" in stratum else "small-miss"
        nonce = f"p{pair}-c{concurrency}-i{index}" if mode in ("expired", "small-miss") else "stable"
        return "/api/" + mode + "?nonce=" + nonce
    return "/docs/" + ("small-nostore" if "small" in stratum else "large-nostore")

def request_windows(offsets, width):
    times = sorted(offsets)
    windows = Counter(int(offset // width) for offset in times)
    left, sliding_max = 0, 0
    for right, value in enumerate(times):
        while value - times[left] >= width:
            left += 1
        sliding_max = max(sliding_max, right - left + 1)
    return {"width_seconds": width, "aligned_counts": dict(sorted(windows.items())),
            "maximum_sliding_count": sliding_max, "observations": len(times)}

def controls(state):
    results, first_use = [], []
    for tenant in ("a", "b"):
        rpc = Rpc(state["port"], tenant)
        try:
            for stratum in WEIGHTS:
                params, mount = request_spec(state, stratum, tenant, "acceptance-" + tenant)
                started = time.monotonic()
                value, headers = rpc.call("tools/call", params, "control-" + stratum, mount, stratum.endswith("sse"))
                write_json(state["directory"] / ("control-" + tenant + "-" + stratum + ".json"),
                           {"response": value, "headers": headers})
                useful(value, stratum)
                first_cache = headers.get("x-reify-cache")
                if "hit" not in stratum:
                    require(first_cache == "MISS", "cold/no-store/expired first use did not report MISS: " + stratum)
                else:
                    require(first_cache in ("MISS", "HIT"), "unexpected initial cache state: " + stratum)
                first_use.append({"tenant": tenant, "stratum": stratum, "elapsed_ms": (time.monotonic() - started) * 1000,
                                  "cache": first_cache})
                if "hit" in stratum:
                    warm_value, warm_headers = rpc.call("tools/call", params, "warm-" + stratum, mount, stratum.endswith("sse"))
                    useful(warm_value, stratum)
                    require(warm_headers.get("x-reify-cache") == "HIT", "cache HIT control not satisfied: " + stratum)
                results.append({"tenant": tenant, "stratum": stratum, "first_cache": first_cache,
                                "warm_cache": warm_headers.get("x-reify-cache") if "hit" in stratum else None})
            value, _ = rpc.call("tools/list", {}, "missing-auth", token=False)
            require(value.get("http_status") in (401, 403), "missing credential accepted")
            value, _ = rpc.call("tools/list", {}, "wrong-tenant", selector="b" if tenant == "a" else "a")
            require(value.get("http_status") in (401, 403), "wrong tenant token accepted")
            foreign = "b" if tenant == "a" else "a"
            params, foreign_mount = request_spec(state, "document_small_nostore_json", foreign, "foreign-mount")
            value, _ = rpc.call("tools/call", params, "foreign-mount", foreign_mount)
            require(value.get("http_status") == 400 and value.get("error", {}).get("code") == -32602,
                    "foreign tenant mount did not return the exact invalid-mount refusal")
        finally:
            rpc.close()
    return {"useful_checks": results, "first_use": first_use, "auth_policy_refusals": 6,
            "first_use_scope": "untimed first compiled call after discovery, separate from warm mounted batches"}

def arrival_contract(summary):
    scheduled = summary.get("arrival", {}).get("scheduled_latency", {})
    return (summary["useful"] == summary["planned"] and summary["offered"] == summary["planned"] and
            summary["completed"] == summary["planned"] and summary["errors"] == summary["refusals"] ==
            summary["not_offered"] == 0 and not summary["count_errors"] and
            summary["arrival"]["max_dispatch_delay_ms"] <= ARRIVAL_PROTOCOL["maximum_dispatch_delay_ms"] and
            scheduled.get("p95_ms") is not None and scheduled["p95_ms"] <= ARRIVAL_PROTOCOL["scheduled_p95_ms"])

def batch(state, concurrency, pair, count, diagnostic=False, arrival=None, before_measurement=None):
    require(count % 100 == 0, "batch count must be a multiple of 100")
    order = [name for name, weight in WEIGHTS.items() for _ in range(count * weight // 100)]
    random.Random(CONFIG["seed"] + pair * 101 + concurrency).shuffle(order)
    jobs = [(i, name, "a" if i % 2 == 0 else "b") for i, name in enumerate(order)]
    pending, mutex, samples, resources, connection_usage, active_clients = iter(jobs), threading.Lock(), [], [], [], []
    arrivals = Queue(maxsize=concurrency) if arrival else None
    admission = threading.BoundedSemaphore(concurrency) if arrival else None
    if arrival:
        require(arrival["rate_rps"] > 0 and count / arrival["rate_rps"] +
                CONFIG["request_deadline_seconds"] <= CONFIG["batch_deadline_seconds"],
                "arrival schedule exceeds frozen batch deadline")
    expiry_preparation = []
    seed_ledger_before = len(origin_ledger(state["origin_port"]))
    seed_path = state["directory"] / f"expiry-seed-p{pair}-c{concurrency}.json"
    for tenant in ("a", "b"):
        client = Rpc(state["port"], tenant)
        try:
            for index, stratum, job_tenant in jobs:
                if stratum != "api_expired_json" or job_tenant != tenant:
                    continue
                params, mount = request_spec(state, stratum, tenant, f"p{pair}-c{concurrency}-i{index}")
                value, headers = client.call("tools/call", params, f"expire-seed-{index}", mount)
                expiry_preparation.append({"tenant": tenant, "index": index, "cache": headers.get("x-reify-cache"),
                                           "response": value, "headers": headers})
                write_json(seed_path, {"attempts": expiry_preparation})
                useful(value, stratum)
                require(headers.get("x-reify-cache") == "MISS", "expired seed was not a fresh unique request")
        finally:
            client.close()
    before_ledger = origin_ledger(state["origin_port"])
    seed_ledger = before_ledger[seed_ledger_before:]
    seed_targets = Counter(expected_origin_target(name, pair, concurrency, index)
                           for index, name, _ in jobs if name == "api_expired_json")
    write_json(seed_path, {"attempts": expiry_preparation, "origin_ledger": seed_ledger,
                          "expected_targets": dict(seed_targets)})
    require(Counter(row.get("target") for row in seed_ledger) == seed_targets and
            all(row.get("status") == 200 and not row.get("conditional") and not row.get("violation") and
                row.get("body_sha256") == hashlib.sha256(encoded(api_body("expired"))).hexdigest()
                for row in seed_ledger), "expired unique seed origin contract failed")
    if before_measurement is not None:
        before_measurement()
    ledger_before = len(before_ledger)
    host_before = census()
    resources.append(resource_sample(state["gateway"], state["origin"]))
    start, finished = time.monotonic(), threading.Event()
    cancelled, schedule_done = threading.Event(), threading.Event()
    worker_failures = []
    deadline = start + CONFIG["batch_deadline_seconds"]
    def abort_clients():
        with mutex:
            clients = list(active_clients)
        for client in clients:
            client.abort()
    def monitor():
        while not finished.wait(.05):
            if time.monotonic() >= deadline:
                cancelled.set()
                abort_clients()
            sample = resource_sample(state["gateway"], state["origin"])
            if diagnostic:
                sample["gateway_thread_waits"] = dict(Counter(
                    p.read_text().strip() for p in Path(f"/proc/{state['gateway']}/task").glob("*/wchan")))
            resources.append(sample)
    watcher = threading.Thread(target=monitor, daemon=True)
    watcher.start()
    def worker_body():
        clients = {tenant: Rpc(state["port"], tenant) for tenant in ("a", "b")}
        with mutex:
            active_clients.extend(clients.values())
        try:
            while not cancelled.is_set():
                admitted = False
                try:
                    if arrivals is not None:
                        try:
                            queued = arrivals.get(timeout=.05)
                        except Empty:
                            if schedule_done.is_set():
                                return
                            continue
                        admitted = True
                        job, offered_at = queued
                    else:
                        with mutex:
                            job = next(pending, None)
                        offered_at = None
                    if job is None:
                        return
                    execute_job(job, offered_at, clients)
                finally:
                    if admitted:
                        admission.release()
        finally:
            for client in clients.values():
                with mutex:
                    connection_usage.append({"tenant": client.tenant, "connections_opened": client.connections,
                                             "rpc_requests": client.requests})
                client.close()
    def execute_job(job, offered_at, clients):
        index, stratum, tenant = job
        before = time.monotonic()
        record = {"index": index, "stratum": stratum, "tenant": tenant, "offered": bool(arrival), "completed": False,
                  "start_offset_ms": (before - start) * 1000}
        if arrival:
            scheduled = start + index / arrival["rate_rps"]
            record.update(scheduled_offset_ms=(scheduled - start) * 1000,
                          offered_offset_ms=(offered_at - start) * 1000,
                          scheduling_lag_ms=max(0.0, (offered_at - scheduled) * 1000),
                          dispatch_delay_ms=max(0.0, (before - scheduled) * 1000))
        value, headers = None, {}
        try:
            require(before < deadline, "batch deadline before offering request")
            params, mount = request_spec(state, stratum, tenant, f"p{pair}-c{concurrency}-i{index}")
            record["offered"] = True
            rpc_started = time.monotonic()
            record["dispatched"] = True
            record["dispatch_offset_ms"] = (rpc_started - start) * 1000
            value, headers = clients[tenant].call("tools/call", params, f"sample-{index}", mount,
                                                  stratum.endswith("sse"), absolute_deadline=deadline)
            rpc_finished = time.monotonic()
            record["completed"] = True
            record["http_status"] = value.get("http_status", 200)
            record["refused"] = 400 <= record["http_status"] < 500 or bool(value.get("error"))
            record["tool_error"] = bool(value.get("result", {}).get("isError"))
            record["latency_ms"] = (rpc_finished - rpc_started) * 1000
            if arrival:
                record["scheduled_latency_ms"] = (rpc_finished - scheduled) * 1000
                record["dispatch_latency_ms"] = record["latency_ms"]
                record["latency_ms"] = record["scheduled_latency_ms"]
            validation_started = time.monotonic()
            record["body_sha256"] = useful(value, stratum)
            cache = headers.get("x-reify-cache")
            if "expired" in stratum:
                require(cache in ("MISS", "HIT"), f"unexpected expired cache status {cache}")
            else:
                expected = "HIT" if "hit" in stratum else "MISS"
                require(cache == expected, f"cache status {cache}, expected {expected}")
            record.update({"useful": True, "cache": cache})
            record["validation_ms"] = (time.monotonic() - validation_started) * 1000
        except BaseException as exc:
            record.update({"useful": False, "error": str(exc), "error_class": type(exc).__name__})
            if value is not None:
                record.update({"failed_response": value, "failed_headers": headers})
            if "latency_ms" not in record:
                record["latency_ms"] = (time.monotonic() - before) * 1000
            if arrival and "scheduled_latency_ms" not in record:
                record["scheduled_latency_ms"] = (time.monotonic() - scheduled) * 1000
                record["dispatch_latency_ms"] = record["latency_ms"]
                record["latency_ms"] = record["scheduled_latency_ms"]
            if record["completed"] and "validation_ms" not in record:
                record["validation_ms"] = max(0.0, (time.monotonic() - before) * 1000 - record["latency_ms"])
            if not isinstance(exc, Exception):
                raise
        finally:
            with mutex:
                samples.append(record)

    def worker():
        try:
            worker_body()
        except BaseException as exc:
            with mutex:
                worker_failures.append({"type": type(exc).__name__, "error": str(exc),
                                        "traceback": traceback.format_exc()})
            cancelled.set()
            abort_clients()

    workers = [threading.Thread(target=worker, daemon=True, name=f"mixed-batch-{index}")
               for index in range(concurrency)]
    def wait_for_workers():
        while any(worker.is_alive() for worker in workers):
            with mutex:
                failure = worker_failures[0] if worker_failures else None
            if failure:
                raise RuntimeError("batch worker failed: " + failure["error"])
            now = time.monotonic()
            require(now < deadline and not cancelled.is_set(), "batch reached its deadline or worker failed")
            finished.wait(min(.01, deadline - now))
        with mutex:
            require(not worker_failures, "batch worker failed")

    try:
        for worker_thread in workers:
            worker_thread.start()
        if arrival:
            for job in jobs:
                require(not cancelled.is_set(), "batch cancelled after worker failure or deadline")
                index, stratum, tenant = job
                scheduled = start + index / arrival["rate_rps"]
                delay = scheduled - time.monotonic()
                if delay > 0:
                    cancelled.wait(delay)
                require(not cancelled.is_set(), "batch cancelled before scheduled arrival")
                now = time.monotonic()
                require(now < deadline, "batch deadline before scheduled arrival")
                if admission.acquire(blocking=False):
                    try:
                        arrivals.put_nowait((job, now))
                    except Full:
                        admission.release()
                        raise RuntimeError("arrival queue full after admission")
                else:
                    with mutex:
                        samples.append({"index": index, "stratum": stratum, "tenant": tenant,
                            "offered": True, "dispatched": False, "completed": False, "useful": False,
                            "start_offset_ms": (now - start) * 1000,
                            "offered_offset_ms": (now - start) * 1000,
                            "scheduled_offset_ms": (scheduled - start) * 1000,
                            "scheduling_lag_ms": max(0.0, (now - scheduled) * 1000),
                            "dispatch_delay_ms": max(0.0, (now - scheduled) * 1000),
                            "latency_ms": max(0.0, (now - scheduled) * 1000),
                            "client_rejected_inflight": True, "error": "inflight budget full at scheduled arrival",
                            "error_class": "ArrivalInflightBound"})
            schedule_done.set()
            remaining = start + count / arrival["rate_rps"] - time.monotonic()
            if remaining > 0:
                cancelled.wait(remaining)
        wait_for_workers()
        require(not cancelled.is_set(), "batch reached its deadline")
    except BaseException as exc:
        cancelled.set()
        schedule_done.set()
        abort_clients()
        with mutex:
            partial = {"status": "failed", "type": type(exc).__name__, "error": str(exc),
                "traceback": traceback.format_exc(), "worker_failures": list(worker_failures),
                "samples": sorted(samples, key=lambda sample: sample["index"]),
                "planned_jobs": jobs, "elapsed_seconds": time.monotonic() - start,
                "resource_samples": list(resources), "connection_usage": list(connection_usage),
                "untimed_expiry_seed": expiry_preparation, "untimed_expiry_seed_origin_ledger": seed_ledger}
        write_json(state["directory"] / f"batch-c{concurrency}-partial-failure.json", partial)
        raise
    finally:
        elapsed = time.monotonic() - start
        finished.set()
        schedule_done.set()
        cancelled.set()
        abort_clients()
        cleanup_deadline = time.monotonic() + WORKER_CANCELLATION_GRACE_SECONDS
        for worker_thread in workers:
            if worker_thread.ident is not None:
                worker_thread.join(timeout=max(0, cleanup_deadline - time.monotonic()))
        if arrivals is not None:
            while True:
                try:
                    job, offered_at = arrivals.get_nowait()
                except Empty:
                    break
                try:
                    index, stratum, tenant = job
                    scheduled = start + index / arrival["rate_rps"]
                    now = time.monotonic()
                    with mutex:
                        samples.append({"index": index, "stratum": stratum, "tenant": tenant,
                            "offered": True, "dispatched": False, "completed": False, "useful": False,
                            "scheduled_offset_ms": (scheduled - start) * 1000,
                            "offered_offset_ms": (offered_at - start) * 1000,
                            "scheduling_lag_ms": max(0.0, (offered_at - scheduled) * 1000),
                            "latency_ms": max(0.0, (now - scheduled) * 1000),
                            "cancelled_before_dispatch": True, "error": "batch cancelled before dispatch",
                            "error_class": "BatchCancelled"})
                finally:
                    admission.release()
        watcher.join(timeout=2)
        partial_path = state["directory"] / f"batch-c{concurrency}-partial-failure.json"
        if partial_path.exists():
            partial = json.loads(partial_path.read_text())
            with mutex:
                partial.update(samples=sorted(samples, key=lambda sample: sample["index"]),
                               worker_failures=list(worker_failures), connection_usage=list(connection_usage))
            partial["worker_cleanup"] = {"grace_seconds": WORKER_CANCELLATION_GRACE_SECONDS,
                "still_alive": [worker.name for worker in workers if worker.is_alive()],
                "resource_monitor_alive": watcher.is_alive()}
            write_json(partial_path, partial)
    resources.append(resource_sample(state["gateway"], state["origin"]))
    count_errors = []
    try:
        ledger = origin_ledger(state["origin_port"])[ledger_before:]
    except Exception as exc:
        ledger = []
        count_errors.append("origin ledger read failed: " + str(exc))
    try:
        host_after = census()
    except Exception as exc:
        host_after = {"loadavg": "unavailable", "cpu_count": None, "processes": []}
        count_errors.append("host census read failed: " + str(exc))
    expected_counts, expected_targets = Counter(), Counter()
    for sample in samples:
        name = sample["stratum"]
        target = expected_origin_target(name, pair, concurrency, sample["index"])
        if target:
            expected_counts[urlsplit(target).path] += 1
            expected_targets[target] += 1
    counts = Counter(urlsplit(row.get("target", "")).path for row in ledger)
    observed_targets = Counter(row.get("target") for row in ledger)
    if observed_targets != expected_targets:
        count_errors.append("exact origin targets/counts mismatch: " + repr({
            "extra": dict(observed_targets - expected_targets), "missing": dict(expected_targets - observed_targets)}))
    count_errors.extend(f"{path}: observed {counts[path]}, expected {expected}" for path, expected in expected_counts.items()
                        if counts[path] != expected)
    if any(row.get("violation") for row in ledger):
        count_errors.append("origin authority/resource violation")
    if process_descendants(host_after, [state["gateway"]]):
        count_errors.append("gateway spawned a process during browser-free mounted calls")
    expired = [row for row in ledger if row.get("target", "").startswith("/api/expired")]
    if not expired or any(row["status"] != 304 or not row["conditional"] for row in expired):
        count_errors.append("expired conditional validation mismatch")
    if counts["/api/small-hit"] or counts["/docs/large-hit"]:
        count_errors.append("HIT repeated upstream work")
    for row in ledger:
        path = urlsplit(row.get("target", "")).path
        if path == "/api/expired":
            expected_body = b""
        elif path.startswith("/api/"):
            expected_body = encoded(api_body(path.removeprefix("/api/")))
        elif path == "/docs/small-nostore":
            expected_body = document_body(False)
        elif path == "/docs/large-nostore":
            expected_body = document_body(True)
        else:
            continue
        if row.get("body_sha256") != hashlib.sha256(expected_body).hexdigest():
            count_errors.append("origin full-body hash mismatch: " + path)
    if len(samples) != count:
        count_errors.append("offered/completed sample count mismatch")
    accepted = [s for s in samples if s["useful"]]
    completed = [s for s in samples if s["completed"]]
    offered = sum(s["offered"] for s in samples)
    summary = {"planned": len(order), "offered": offered, "completed": len(completed), "useful": len(accepted),
        "errors": offered - len(accepted), "transport_errors": offered - len(completed),
        "refusals": sum(s.get("refused", False) for s in samples),
        "tool_errors": sum(s.get("tool_error", False) for s in samples),
        "not_offered": len(samples) - offered, "dispatched": sum(s.get("dispatched", False) for s in samples),
        "client_rejections": sum(s.get("client_rejected_inflight", False) for s in samples), "elapsed_seconds": elapsed,
        "offered_rate": offered / elapsed, "completed_rate": len(completed) / elapsed, "useful_rate": len(accepted) / elapsed,
        "latency": quantiles([s["latency_ms"] for s in accepted]), "origin_counts": dict(counts), "count_errors": count_errors,
        "latency_population": "Useful replies only; conditional on success when any calls fail. Tail minima count useful observations.",
        "completed_latency": quantiles([s["latency_ms"] for s in completed]),
        "all_attempt_latency": quantiles([s["latency_ms"] for s in samples if s["offered"]]),
        "failed_latency": quantiles([s["latency_ms"] for s in samples if s["completed"] and not s["useful"]]),
        "uncompleted_latency": quantiles([s["latency_ms"] for s in samples if s["offered"] and not s["completed"]]),
        "load_model": "closed loop; no sustainable arrival-rate test", "client_concurrency_limit": concurrency,
        "host_noise_review_required": True, "host_loadavg_before": host_before["loadavg"],
        "host_loadavg_after": host_after["loadavg"],
        "host_census_boundary": "comm, cumulative CPU seconds, RSS, PID and parent PID only; no arguments or environment"}
    if arrival:
        late = [s["dispatch_delay_ms"] for s in samples]
        summary.update({"load_model": "independent fixed-rate arrivals with bounded inflight",
            "arrival": {**arrival, "duration_seconds": count / arrival["rate_rps"],
                "max_inflight": concurrency, "client_rejected_inflight": summary["client_rejections"],
                "dispatch_delay": quantiles(late), "max_dispatch_delay_ms": max(late),
                "late_over_50ms": sum(value > 50 for value in late),
                "scheduling_lag": quantiles([s["scheduling_lag_ms"] for s in samples]),
                "scheduled_latency": quantiles([s["scheduled_latency_ms"] for s in accepted]),
                "dispatch_latency": quantiles([s["dispatch_latency_ms"] for s in accepted]),
                "per_tenant_origin_demand": {tenant: {
                    "scheduled_windows": [request_windows([s["scheduled_offset_ms"] / 1000 for s in samples
                        if s["tenant"] == tenant and "hit" not in s["stratum"]], width) for width in (1, 3)],
                    "dispatch_windows": [request_windows([s["dispatch_offset_ms"] / 1000 for s in samples
                        if s["tenant"] == tenant and "hit" not in s["stratum"] and s.get("dispatched")], width)
                        for width in (1, 3)]} for tenant in ("a", "b")},
                "observed_origin_windows": [request_windows([row["received_monotonic"] - start for row in ledger
                    if "received_monotonic" in row], width) for width in (1, 3)],
                "tenant_origin_attribution": "per-tenant demand uses gateway dispatch; aggregate observed upstream timestamps have no tenant header",
                "schedule": "start + index/rate_rps; independent of completions; elapsed includes schedule and drain",
                "omission_rule": "all 400 offered arrivals retained; inflight client rejections are errors and fail quality"}})
    old_processes = {item["pid"]: item for item in host_before["processes"]}
    observation_seconds = host_after.get("monotonic", time.monotonic()) - host_before["monotonic"]
    host_deltas = [{"pid": item["pid"], "comm": item["comm"],
        "one_cpu_percent": max(0.0, item["cpu_seconds"] - old_processes[item["pid"]]["cpu_seconds"]) * 100 / observation_seconds}
        for item in host_after["processes"] if item["pid"] in old_processes and
        item["comm"] == old_processes[item["pid"]]["comm"]]
    summary["host_top_observed_process_cpu"] = sorted(host_deltas, key=lambda item: item["one_cpu_percent"], reverse=True)[:16]
    summary["host_cpu_census_limit"] = "Deltas cover processes present in both censuses, short-lived/exited workers may be missed. One CPU is 100%."
    opened = sum(item["connections_opened"] for item in connection_usage)
    requests = sum(item["rpc_requests"] for item in connection_usage)
    summary["connection_reuse"] = {"connections_opened": opened, "rpc_requests": requests,
        "rpc_requests_per_connection": requests / opened if opened else None,
        "per_worker_tenant_connections": connection_usage, "client_concurrency_limit": concurrency}
    summary["strata"] = {name: {"offered": sum(s["stratum"] == name and s["offered"] for s in samples),
        "completed": sum(s["stratum"] == name and s["completed"] for s in samples),
        "useful": sum(s["stratum"] == name and s["useful"] for s in samples),
        "errors": sum(s["stratum"] == name and s["offered"] and not s["useful"] for s in samples),
        "latency": quantiles([s["latency_ms"] for s in accepted if s["stratum"] == name])} for name in WEIGHTS}
    summary["stratum_cache_statuses"] = {name: dict(Counter(s.get("cache") for s in samples
        if s["stratum"] == name and s.get("cache"))) for name in WEIGHTS}
    summary["descriptive_weighted_stratum_median_ms"] = sum(WEIGHTS[name] / 100 *
        summary["strata"][name]["latency"]["p50_ms"] for name in WEIGHTS) if len(accepted) == count else None
    summary["resources"] = {}
    for role in ("gateway", "origin", "client"):
        observed = [r[role] for r in resources if r[role]]
        if observed:
            cpu = observed[-1]["cpu_seconds"] - observed[0]["cpu_seconds"]
            summary["resources"][role] = {"cpu_seconds": cpu, "cpu_ms_per_useful_request": cpu * 1000 / len(accepted) if accepted else None,
                "observed_peak_rss_bytes": max(r["rss_bytes"] for r in observed),
                "steady_rss_bytes": statistics.median(r["rss_bytes"] for r in observed), "samples": len(observed),
                "limitation": "50ms RSS samples may miss peaks, 10ms CPU tick quantization, shared host"}
        else:
            summary["resources"][role] = {"cpu_seconds": None, "cpu_ms_per_useful_request": None,
                "observed_peak_rss_bytes": None, "steady_rss_bytes": None, "samples": 0,
                "limitation": "process exited or could not be sampled"}
    return {"summary": summary, "samples": sorted(samples, key=lambda s: s["index"]), "resource_samples": resources,
            "origin_ledger": ledger, "host_before": host_before, "host_after": host_after,
            "untimed_expiry_seed": expiry_preparation, "untimed_expiry_seed_origin_ledger": seed_ledger}

def read_receipt(path, binary, identity):
    receipt = json.loads(Path(path).read_text())
    require(Path(binary).stat().st_mode & 0o222 == 0, "release binary snapshot must be read-only")
    require(receipt.get("binary_sha256") == sha(binary), "build receipt does not match binary")
    require(receipt.get("version") == identity, "build receipt version mismatch")
    expected_commit = BASELINE_COMMIT if identity == "reify 0.2.8" else CANDIDATE_COMMIT
    require(receipt.get("source_commit") == expected_commit, "build receipt source commit mismatch")
    require(receipt.get("build_command") and receipt.get("rustc_version"), "build receipt lacks command/toolchain")
    command = receipt["build_command"]
    require(all(flag in command for flag in ("--release", "--locked", "--offline", "CARGO_BUILD_JOBS=2")),
            "build receipt does not record the frozen offline release command")
    current = current_source_identity(receipt["source_identity"])
    require(current == receipt["source_identity"], "sealed source/archive inputs changed")
    evidence_path = Path(receipt["build_evidence_path"])
    require(sha(evidence_path) == receipt["build_evidence_sha256"], "Cargo build evidence changed")
    evidence = json.loads(evidence_path.read_text())
    verify_build_evidence(evidence, binary, current)
    require(sha(evidence["cargo_log_path"]) == evidence["cargo_log_sha256"], "Cargo artifact log changed")
    require(build_tools() == evidence["tools_after"], "build tools changed")
    require(receipt["immutable_snapshot_sha256"] == hashlib.sha256(encoded({
        "source": current, "binary_sha256": sha(binary), "build_evidence_sha256": sha(evidence_path)})).hexdigest(),
        "immutable snapshot checksum mismatch")
    return receipt

def verify_build_evidence(evidence, binary, source):
    require(evidence["cargo_exit"] == 0 and evidence["source_before"] == evidence["source_after"] == source,
            "Cargo build/source before-after verification failed")
    require(evidence["tools_before"] == evidence["tools_after"], "Cargo toolchain changed during build")
    require(evidence["runner_sha256_before"] == evidence["runner_sha256_after"], "build driver runner changed")
    command = evidence["cargo_argv"]
    require(command == ["cargo", "build", "--manifest-path", str(Path(source["source_path"]) / "Cargo.toml"),
        "--package", "reify-cli", "--bin", "reify", "--release", "--locked", "--offline",
        "--message-format=json-render-diagnostics"], "unexpected Cargo build command")
    require(evidence["build_environment"]["CARGO_BUILD_JOBS"] == "2", "Cargo jobs differ from frozen build")
    artifacts = [json.loads(line) for line in Path(evidence["cargo_log_path"]).read_text().splitlines() if line.startswith("{")]
    artifacts = [item for item in artifacts if item.get("reason") == "compiler-artifact" and item.get("executable")]
    exact = [item for item in artifacts if item.get("manifest_path") == str(Path(source["source_path"]) / "crates/reify-cli/Cargo.toml")
             and item.get("target", {}).get("src_path") == str(Path(source["source_path"]) / "crates/reify-cli/src/main.rs")
             and item.get("target", {}).get("name") == "reify" and item.get("target", {}).get("kind") == ["bin"]]
    require(len(exact) == 1 and exact[0] == evidence["cargo_artifact"], "Cargo artifact manifest/source mismatch")
    require(exact[0]["profile"]["opt_level"] == "3" and not exact[0]["profile"]["test"], "artifact is not an optimized CLI")
    require(evidence["artifact_sha256"] == sha(binary), "Cargo artifact does not match immutable binary")
    if source.get("kind") == "reify-composite-source-v1":
        profile = tomllib.loads((Path(source["source_path"]) / "Cargo.toml").read_text())["profile"]["release"]
        require(profile == {"opt-level": 3, "lto": "fat", "codegen-units": 1, "panic": "abort", "strip": True},
                "composite candidate does not use the actual production release profile")
        require(not any(key.startswith("CARGO_PROFILE_") or key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")
                        for key in evidence["build_environment"]), "composite release profile overridden")

def seal(args):
    binary, source = Path(args.binary).resolve(strict=True), Path(args.source).resolve(strict=True)
    identity = subprocess.check_output([str(binary), "--version"], text=True).strip()
    require(identity in ("reify 0.2.8", "reify 0.2.9"), "unsupported release version")
    expected_commit = BASELINE_COMMIT if identity == "reify 0.2.8" else CANDIDATE_COMMIT
    require(args.source_commit == expected_commit, "release source commit mismatch")
    require(binary.stat().st_mode & 0o222 == 0, "copy release binary then chmod 0555 before sealing")
    require(all(flag in args.build_command for flag in ("--release", "--locked", "--offline", "CARGO_BUILD_JOBS=2")),
            "build command must record offline locked release build with two jobs")
    evidence_path = Path(args.build_evidence).resolve(strict=True)
    evidence = json.loads(evidence_path.read_text())
    current = (composite_source_identity(source, args.composite_archive, args.composite_sidecar)
               if args.composite_sidecar else source_identity(source, evidence["source_before"]["archive_path"], expected_commit))
    verify_build_evidence(evidence, binary, current)
    require(sha(evidence["cargo_log_path"]) == evidence["cargo_log_sha256"], "Cargo log hash mismatch")
    write_json(args.output, {"source_commit": args.source_commit, "source_identity": current,
        "build_evidence_path": str(evidence_path), "build_evidence_sha256": sha(evidence_path),
        "immutable_snapshot_sha256": hashlib.sha256(encoded({"source": current,
            "binary_sha256": sha(binary), "build_evidence_sha256": sha(evidence_path)})).hexdigest(),
        "binary_path": str(binary), "binary_sha256": sha(binary), "version": identity,
        "build_command": args.build_command, "rustc_version": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "cargo_version": subprocess.check_output(["cargo", "--version"], text=True).strip(),
        "profile": {"release": True, "lto": "fat", "codegen_units": 1, "locked": True,
                    "offline": True, "cargo_build_jobs": 2}})

def aggregate(output, batches, concurrencies=None):
    report = {"status": "complete", "concurrency": {},
        "claim": "Synthetic loopback observations only. No production-wide or capacity claim.",
        "formula": CONFIG["aggregate_formula"], "percentile_rule": "Pool raw request samples per arm, concurrency and stratum; never average percentiles or speedups."}
    cells = {}
    for concurrency in CONFIG["concurrency"] if concurrencies is None else concurrencies:
        pooled = {}
        for arm in ("baseline", "candidate"):
            runs = [json.loads(Path(b["path"]).read_text()) for b in batches
                    if b["arm"] == arm and b["concurrency"] == concurrency]
            samples = [s for run in runs for s in run["samples"] if s["useful"]]
            pooled[arm] = {"latency": quantiles([s["latency_ms"] for s in samples]),
                "latency_population": "Useful replies only; conditional on success when any calls fail. Tail minima count useful observations.",
                "useful": len(samples), "offered": sum(r["summary"]["offered"] for r in runs),
                "completed": sum(r["summary"]["completed"] for r in runs),
                "errors": sum(r["summary"]["errors"] for r in runs),
                "not_offered": sum(r["summary"]["not_offered"] for r in runs),
                "elapsed_seconds": sum(r["summary"]["elapsed_seconds"] for r in runs),
                "observed_closed_loop_useful_rate": len(samples) / sum(r["summary"]["elapsed_seconds"] for r in runs),
                "strata": {name: quantiles([s["latency_ms"] for s in samples if s["stratum"] == name]) for name in WEIGHTS},
                "gateway_cpu_ms_per_useful": statistics.median(r["summary"]["resources"]["gateway"]["cpu_ms_per_useful_request"] for r in runs),
                "client_cpu_ms_per_useful": statistics.median(r["summary"]["resources"]["client"]["cpu_ms_per_useful_request"] for r in runs),
                "gateway_max_observed_peak_rss_bytes": max(r["summary"]["resources"]["gateway"]["observed_peak_rss_bytes"] for r in runs),
                "gateway_median_steady_rss_bytes": statistics.median(r["summary"]["resources"]["gateway"]["steady_rss_bytes"] for r in runs),
                "client_max_observed_peak_rss_bytes": max(r["summary"]["resources"]["client"]["observed_peak_rss_bytes"] for r in runs),
                "client_median_steady_rss_bytes": statistics.median(r["summary"]["resources"]["client"]["steady_rss_bytes"] for r in runs)}
        baseline, candidate = pooled["baseline"], pooled["candidate"]
        pairs = []
        for pair in range(1, CONFIG["pairs"] + 1):
            arms = {b["arm"]: b for b in batches if b["pair"] == pair and b["concurrency"] == concurrency}
            pairs.append({"pair": pair, "baseline_p50_ms": arms["baseline"]["latency"]["p50_ms"],
                          "candidate_p50_ms": arms["candidate"]["latency"]["p50_ms"],
                          "candidate_gain_ms": arms["baseline"]["latency"]["p50_ms"] - arms["candidate"]["latency"]["p50_ms"]})
        gains = [p["candidate_gain_ms"] for p in pairs]
        gain_range = max(gains) - min(gains)
        gain_percent = ((baseline["latency"]["p50_ms"] - candidate["latency"]["p50_ms"]) * 100 /
                        baseline["latency"]["p50_ms"]) if baseline["latency"]["p50_ms"] else None
        regressions = {}
        for name in WEIGHTS:
            old, new = baseline["strata"][name]["p50_ms"], candidate["strata"][name]["p50_ms"]
            delta = new - old
            if delta > 1 and delta * 100 / old > 10:
                regressions[name] = {"baseline_p50_ms": old, "candidate_p50_ms": new, "increase_ms": delta,
                                     "increase_percent": delta * 100 / old}
        def relative_regression(old, new, percent):
            return None if old is None or new is None or old <= 0 else new > old * (1 + percent / 100)
        rss_regression = None if baseline["gateway_max_observed_peak_rss_bytes"] is None or \
            candidate["gateway_max_observed_peak_rss_bytes"] is None else (
                candidate["gateway_max_observed_peak_rss_bytes"] > baseline["gateway_max_observed_peak_rss_bytes"] * 1.15 and
                candidate["gateway_max_observed_peak_rss_bytes"] - baseline["gateway_max_observed_peak_rss_bytes"] > 16 * MIB)
        resource_regressions = {
            "gateway_cpu": relative_regression(baseline["gateway_cpu_ms_per_useful"], candidate["gateway_cpu_ms_per_useful"], 15),
            "client_cpu": relative_regression(baseline["client_cpu_ms_per_useful"], candidate["client_cpu_ms_per_useful"], 15),
            "gateway_rss": rss_regression,
        }
        tail_regressions = {tail: (candidate["latency"][tail] > baseline["latency"][tail] * 1.15 and
                                  candidate["latency"][tail] - baseline["latency"][tail] > 1)
                            if baseline["latency"][tail] is not None and candidate["latency"][tail] is not None
                            else None for tail in ("p95_ms", "p99_ms")}
        throughput_regression = candidate["observed_closed_loop_useful_rate"] < \
            baseline["observed_closed_loop_useful_rate"] * .95
        all_clean = all(cell["errors"] == 0 and cell["refusals"] == 0 and cell["not_offered"] == 0 and
                        cell["useful"] == cell["planned"] and not cell.get("count_errors") and
                        cell.get("contract_ok") is True
                        for cell in batches if cell["concurrency"] == concurrency)
        resource_measured = all(value is not None for value in resource_regressions.values())
        strict = all_clean and all(gain > 0 for gain in gains) and gain_percent is not None and gain_percent >= 5 and \
            statistics.median(gains) > gain_range and not regressions and resource_measured and \
            not any(resource_regressions.values()) and not throughput_regression
        strict = strict and all(value is False for value in tail_regressions.values())
        cells[str(concurrency)] = {"pooled_arms": pooled, "paired_mixed_batch_p50": pairs,
            "quality_gate": "passed" if all_clean else "failed",
            "scoped_improvement_eligible": strict,
            "candidate_pooled_p50_gain_percent": gain_percent, "paired_gain_range_ms": gain_range,
            "per_stratum_regressions": regressions, "resource_regressions": resource_regressions,
            "tail_regressions": tail_regressions,
            "useful_throughput_regression_over_5_percent": throughput_regression,
            "fixture_decision": "scoped synthetic improvement criteria met" if strict else
                "no improvement or inconclusive; inspect paired variation, errors, controls and shared-host census"}
    report["concurrency"] = cells
    write_json(output / "aggregate.json", report)
    return report

def run(args):
    output = Path(args.output).resolve()
    output.mkdir(parents=True, exist_ok=False)
    write_json(output / "frozen-config.json", CONFIG)
    is_arrival = args.mode in ("arrival-acceptance", "arrival-measure")
    if is_arrival:
        require(args.arrival_rate in ARRIVAL_PROTOCOL["diagnostic_rates_rps"], "rate outside frozen arrival protocol")
        write_json(output / "frozen-arrival-protocol.json", {**ARRIVAL_PROTOCOL, "selected_rate_rps": args.arrival_rate})
    chromium = Path(args.chromium).resolve(strict=True)
    if not chromium.is_file() or not os.access(chromium, os.X_OK):
        raise UnsupportedCapability("compatible local Chromium executable unavailable; API strata were not removed")
    binaries = {"baseline": Path(args.baseline).resolve(strict=True), "candidate": Path(args.candidate).resolve(strict=True)}
    identities = {arm: {"path": str(path), "sha256": sha(path),
        "version": subprocess.check_output([str(path), "--version"], text=True).strip()} for arm, path in binaries.items()}
    require(identities["baseline"]["version"] == args.baseline_version, "baseline release version mismatch")
    require(identities["candidate"]["version"] == "reify 0.2.9", "candidate CLI version mismatch")
    receipts = {"baseline": read_receipt(args.baseline_receipt, binaries["baseline"], identities["baseline"]["version"]),
                "candidate": read_receipt(args.candidate_receipt, binaries["candidate"], identities["candidate"]["version"])}
    write_json(output / "metadata.json", {"argv": sys.argv, "binaries": identities, "build_receipts": receipts,
        "chromium": {"path": str(chromium), "sha256": sha(chromium)}, "script_sha256": sha(__file__),
        "python": sys.version, "platform": dict(zip(("sysname", "nodename", "release", "version", "machine"), os.uname())),
        "environment": {k: os.environ[k] for k in ("CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "CARGO_HOME", "RUSTUP_TOOLCHAIN",
            "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_PROFILE_RELEASE_LTO") if k in os.environ},
        "comparison": args.comparison, "baseline_version": args.baseline_version,
        "shared_host": "unrelated workload and desktop present, no exclusive workstation reservation"})
    batches, invalid_batches = [], []
    pairs = CONFIG["pairs"] if args.mode in ("measure", "arrival-measure") else 1
    for pair in range(pairs):
        order = (("candidate",) if args.mode in ("diagnosis", "preflight") else
                 ("baseline", "candidate") if pair % 2 == 0 else ("candidate", "baseline"))
        for arm in order:
            directory = output / f"pair{pair + 1}-{arm}"
            try:
                with session(binaries[arm], chromium, directory) as state:
                    write_json(directory / "controls.json", controls(state))
                    concurrencies = ([ARRIVAL_PROTOCOL["max_inflight"]] if is_arrival else
                                     CONFIG["concurrency"] if args.mode in ("measure", "preflight") else [8])
                    for concurrency in concurrencies:
                        result = batch(state, concurrency, pair, CONFIG["requests_per_batch"], args.mode == "diagnosis",
                                       {"rate_rps": args.arrival_rate} if is_arrival else None)
                        result["scoring"] = args.mode in ("measure", "arrival-measure")
                        result["mode"] = args.mode
                        valid = (result["summary"]["errors"] == 0 and
                                 result["summary"]["useful"] == result["summary"]["planned"] and
                                 not result["summary"]["count_errors"])
                        if is_arrival:
                            valid = arrival_contract(result["summary"])
                        result["contract_ok"] = valid
                        result["summary"]["contract_ok"] = valid
                        batch_path = directory / f"batch-c{concurrency}.json"
                        write_json(batch_path, result)
                        batches.append({"arm": arm, "pair": pair + 1, "concurrency": concurrency,
                                        "path": str(batch_path), "contract_ok": valid, **result["summary"]})
                        if not valid:
                            invalid_batches.append({"arm": arm, "pair": pair + 1, "concurrency": concurrency,
                                "path": str(batch_path), "errors": result["summary"]["errors"],
                                "count_errors": result["summary"]["count_errors"]})
                        print(json.dumps({"arm": arm, "pair": pair + 1, "concurrency": concurrency,
                            "status": "complete" if valid else "failed_contract",
                            "useful": result["summary"]["useful"], "errors": result["summary"]["errors"]}), flush=True)
                        if arm == "candidate" and args.mode in ("preflight", "measure") and not valid:
                            raise RuntimeError("candidate preflight contract failed at concurrency " + str(concurrency))
                lifecycle = json.loads((directory / "lifecycle.json").read_text())
                require(lifecycle.get("cleanup_ok") and lifecycle.get("synthetic_token_file_removed"),
                        "session cleanup failed")
            except Exception as exc:
                failure = {"type": type(exc).__name__, "error": str(exc),
                    "traceback": traceback.format_exc()}
                if isinstance(exc, UnsupportedCapability):
                    failure.update({"unsupported_capability": str(exc), "unrun_strata": list(WEIGHTS),
                                    "substituted_or_dropped": False})
                write_json(directory / "failure.json", failure)
                write_json(output / "summary.json", {"batches": batches, "status": "failed", "failure": str(exc)})
                raise
    decision = (aggregate(output, batches) if args.mode == "measure" else
                aggregate(output, batches, [ARRIVAL_PROTOCOL["max_inflight"]]) if args.mode == "arrival-measure" else None)
    if args.mode == "arrival-measure":
        decision["claim"] = "Fixed independent offered rate, matched arms, bounded synthetic envelope only."
        cell = decision["concurrency"][str(ARRIVAL_PROTOCOL["max_inflight"])]
        cell["arrival_protocol"] = {**ARRIVAL_PROTOCOL, "selected_rate_rps": args.arrival_rate}
        cell["absolute_tail_budget_met"] = all(
            cell["pooled_arms"][arm]["latency"]["p95_ms"] is not None and
            cell["pooled_arms"][arm]["latency"]["p99_ms"] is not None and
            cell["pooled_arms"][arm]["latency"]["p95_ms"] <= ARRIVAL_PROTOCOL["scheduled_p95_ms"] and
            cell["pooled_arms"][arm]["latency"]["p99_ms"] <= ARRIVAL_PROTOCOL["scheduled_p99_ms"]
            for arm in ("baseline", "candidate"))
        if not cell["absolute_tail_budget_met"]:
            cell["quality_gate"] = "failed"
            cell["scoped_improvement_eligible"] = False
            cell["fixture_decision"] = "arrival tail budget failed; no healthy capacity or scoped improvement claim"
            invalid_batches.append({"scope": "pooled-arrival-tail", "error": "absolute tail budget failed"})
        write_json(output / "aggregate.json", decision)
    write_json(output / "summary.json", {"batches": batches, "status": "failed" if invalid_batches else "complete",
        "invalid_batches": invalid_batches, "aggregate": decision,
        "claim": "No automated production-wide claim. Compare paired raw deltas and all declared controls.",
        "tail_rule": "No averaging percentiles or percentage speedups, pooled tails require 200/1000 observations."})
    require(not invalid_batches, "useful/count contracts failed; all scheduled batches retained and quality gate rejected")

def run_verified(args):
    def identity():
        receipts = {arm: read_receipt(getattr(args, arm + "_receipt"), getattr(args, arm), version)
                    for arm, version in (("baseline", args.baseline_version), ("candidate", "reify 0.2.9"))}
        return {"runner_sha256": sha(__file__), "chromium_sha256": sha(args.chromium),
                "binaries": {arm: sha(getattr(args, arm)) for arm in receipts},
                "receipt_sha256": {arm: sha(getattr(args, arm + "_receipt")) for arm in receipts},
                "immutable_snapshots": {arm: receipt["immutable_snapshot_sha256"] for arm, receipt in receipts.items()}}
    before = identity()
    try:
        run(args)
    finally:
        try:
            after = identity()
            write_json(Path(args.output) / "integrity-final.json", {"before": before, "after": after, "verified": before == after})
            require(before == after, "runner/browser/binary/source hashes changed during execution")
        except Exception as exc:
            write_json(Path(args.output) / "integrity-failure.json", {"before": before, "error": str(exc)})
            raise

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("origin", "seal", "acceptance", "diagnosis", "preflight", "measure",
                                       "arrival-acceptance", "arrival-measure"))
    parser.add_argument("--output", required=True)
    parser.add_argument("--binary")
    parser.add_argument("--source")
    parser.add_argument("--source-commit")
    parser.add_argument("--build-command")
    parser.add_argument("--build-evidence")
    parser.add_argument("--composite-sidecar")
    parser.add_argument("--composite-archive")
    parser.add_argument("--baseline")
    parser.add_argument("--candidate")
    parser.add_argument("--baseline-receipt")
    parser.add_argument("--baseline-version", choices=("reify 0.2.8", "reify 0.2.9"), default="reify 0.2.8")
    parser.add_argument("--comparison", default="whole-release-v0.2.8")
    parser.add_argument("--arrival-rate", type=int)
    parser.add_argument("--candidate-receipt")
    parser.add_argument("--chromium")
    args = parser.parse_args()
    if args.mode == "origin":
        serve_origin(args.output)
    elif args.mode == "seal":
        require(args.binary and args.source and args.source_commit and args.build_command and args.build_evidence,
                "seal needs binary, source snapshot, source commit, exact build command and Cargo evidence")
        if args.composite_sidecar:
            require(args.composite_archive, "composite sealing needs the final archive")
        seal(args)
    else:
        require(args.baseline and args.candidate and args.baseline_receipt and args.candidate_receipt and args.chromium,
                "explicit release binaries, build receipts and Chromium path required")
        require(not Path(args.output).exists(), "preserve existing evidence; choose a new output directory")
        try:
            run_verified(args)
        except Exception as exc:
            output = Path(args.output)
            output.mkdir(parents=True, exist_ok=True)
            failure = {"type": type(exc).__name__, "error": str(exc), "traceback": traceback.format_exc()}
            if isinstance(exc, UnsupportedCapability):
                failure.update({"unsupported_capability": str(exc), "unrun_strata": list(WEIGHTS),
                                "substituted_or_dropped": False})
            write_json(output / "runner-failure.json", failure)
            raise

if __name__ == "__main__":
    main()
