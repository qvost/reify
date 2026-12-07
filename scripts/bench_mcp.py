#!/usr/bin/env python3
"""Bounded Linux actual-MCP comparison. Functional validation precedes frozen trials."""

import argparse
from collections import Counter
import errno
import json
import math
import os
from pathlib import Path
import re
import resource
import selectors
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import time
from urllib.parse import unquote, urlsplit

from mcp_benchmark_fixture import (COLUMNS, CONNECTION_POLICY, FACTS, POSITIVE, RECORDS, WORKLOADS, Fixture,
                                   check_requests)
from prepare_mcp_comparator import (ARCHIVE_LIMITS, MIB, PINS, Failure, canonical, digest,
                                    file_identity, isolated_env, json_load, read_regular,
                                    require, run_bounded, tree, verify_setup, process_identity,
                                    wait_unreaped, kill_owned_group)

VERSION = 1
METHOD_VERSION = 2
PROTOCOL = "2025-11-25"
OWNED = ("scripts/bench_mcp.py", "scripts/mcp_benchmark_fixture.py",
         "scripts/prepare_mcp_comparator.py", "scripts/test_bench_mcp.py",
         "tests/fixtures/mcp_comparator.json", "crates/reify-cli/examples/tokenize_context.rs",
         "BENCHMARKS.md", ".github/workflows/ci.yml")
BOUNDS = {"rpc_seconds": 20, "positive_task_seconds": 45, "negative_task_seconds": 15,
          "positive_session_seconds": 660, "negative_session_seconds": 30,
          "message_bytes": 4 * MIB, "json_depth": 32, "json_nodes": 65536,
          "collection_items": 4096, "stream_bytes": 12 * MIB, "rpcs": 64,
          "notifications": 128, "outstanding_ids": 1, "phase_requests": 32,
          "session_requests": 256, "request_target_bytes": 8192, "fixture_body_bytes": 2 * MIB,
          "output_entries": 128, "output_depth": 8, "output_bytes": 32 * MIB,
          "artifact_bytes": 2 * MIB, "consumed_bytes": 8 * MIB,
          "context_bytes": 32 * MIB, "helper_seconds": 20, "live_processes": 64,
          "process_guard_ms": 100, "cleanup_seconds": 8, "mcp_close_seconds": 2,
          "profile_sample_ms": 20, **ARCHIVE_LIMITS}
THRESHOLDS = {"latency_fraction": 0.20, "latency_absolute_ns": 5_000_000,
              "all_five_same_direction": True, "nonoverlapping_block_ranges": True,
              "sanitized_session_context_fraction": 0.20}
NORMALIZATION = {"capabilities": "<MOUNT_1>, <MOUNT_2>, in bootstrap order",
                 "roots": "<TRIAL>, <SETUP>, <REIFY>, <CHROMIUM>, <TOKENIZER>",
                 "origins": "http://<FIXTURE>, http://<REIFY_HTTP>",
                 "temp_alias": "<TMP_ALIAS>", "unicode": "unescaped UTF-8",
                 "framing": "sorted keys, compact separators, schema_version 1 events document"}
LIMITS = ["Network and PID namespaces do not provide filesystem isolation or equal launch security.",
          "Playwright keeps core unsafe tools advertised. Only client calls are restricted.",
          "Both products explicitly request Chromium sandboxing. Effective OS sandbox protections are unverified.",
          "The process guard samples at 100 ms, can miss bursts and can overshoot; it is not an OS quota.",
          "Reify warm server search calls include each product-created fresh renderer browser.",
          "Sampled PID observations do not establish exact browser launch totals or readiness.",
          "OS and filesystem caches may stay warm. This is deterministic system work, not agent reasoning.",
          "Raw context counts and hashes cannot be replayed after capabilities are discarded.",
          "Sanitized counts are reproducible for the retained chosen framing, not model bills."]


class Sanitizer:
    """No untrusted durable write bypasses this capability registry."""
    def __init__(self, replacements=()):
        self.capabilities, self.replacements, self.locations = [], list(replacements), []
        self.quarantined = False

    def bootstrap(self, envelope):
        data = envelope.get("result", {}).get("structuredContent")
        if not isinstance(data, dict) or not isinstance(data.get("mount"), str) or not data["mount"]:
            self.quarantined = True
            raise Failure("protocol_error", "malformed bootstrap; untrusted evidence quarantined")
        if data["mount"] not in self.capabilities:
            self.capabilities.append(data["mount"])
        return data

    def clean(self, value, path="$", normalize=True):
        if self.quarantined:
            return {"quarantined": True, "reason": "potential capability without valid bootstrap"}
        if isinstance(value, dict):
            result = {}
            for key, item in value.items():
                safe_key = self.clean(key, path + ".<key>", normalize)
                result[safe_key] = self.clean(item, path + "." + safe_key, normalize)
            return result
        if isinstance(value, (list, tuple)):
            return [self.clean(v, path + f"[{i}]", normalize) for i, v in enumerate(value)]
        if not isinstance(value, str):
            return value
        for index, secret in enumerate(self.capabilities, 1):
            # Cover literal and JSON-escaped occurrences inside strings and diagnostics.
            for spelling in dict.fromkeys((secret, json.dumps(secret, ensure_ascii=True)[1:-1],
                                            json.dumps(secret, ensure_ascii=False)[1:-1])):
                count = value.count(spelling)
                if count:
                    self.locations.append({"path": path, "placeholder": f"<MOUNT_{index}>", "count": count})
                    value = value.replace(spelling, f"<MOUNT_{index}>")
        if normalize:
            for original, replacement in sorted(self.replacements, key=lambda pair: -len(pair[0])):
                value = value.replace(original, replacement)
        return value

    def write(self, path, value):
        safe = self.clean(value)
        data = canonical(safe)
        require(len(data) <= 32 * MIB, "resource_limit", "durable JSON bound")
        Path(path).write_bytes(data)


def census(profile=False):
    records = {}
    with os.scandir("/proc") as entries:
        for entry in entries:
            if not entry.name.isdecimal():
                continue
            try:
                raw = read_regular(Path(entry.path) / "stat", 16384).decode()
            except Failure:
                # proc files have size zero, unlike regular disk files.
                try:
                    with open(Path(entry.path) / "stat", encoding="utf-8") as stream:
                        raw = stream.read(16384)
                except OSError:
                    continue
            except OSError:
                continue
            tail = raw[raw.rfind(")") + 2:].split()
            record = {"pid": int(entry.name), "ppid": int(tail[1]), "start_ticks": int(tail[19]),
                      "state": tail[0], "comm": raw[raw.find("(") + 1:raw.rfind(")")]}
            if profile:
                record["cpu_ticks"] = int(tail[11]) + int(tail[12])
                record["rss_bytes"] = int(tail[21]) * os.sysconf("SC_PAGE_SIZE")
                for name, key in (("smaps_rollup", "pss_bytes"), ("io", "io")):
                    try:
                        with open(Path(entry.path) / name, encoding="utf-8") as stream:
                            text = stream.read(65536)
                        values = {k: v.strip() for line in text.splitlines() if ":" in line
                                  for k, v in [line.split(":", 1)]}
                        record[key] = int(values["Pss"].split()[0]) * 1024 if name == "smaps_rollup" else {
                            k: int(values[k]) for k in ("read_bytes", "write_bytes", "rchar", "wchar")}
                    except (OSError, KeyError, ValueError):
                        record[key] = None
            records[record["pid"]] = record
    return records


class Owner:
    """Observe product work and teardown; helper group waits must not overlap observation."""
    def __init__(self, profile=False, namespace=True):
        self.profile, self.namespace = profile, namespace
        self.known, self.samples, self.last = {}, [], 0
        self.proc, self.enforce = None, True

    def observe(self, force=False):
        now = time.monotonic()
        if not force and now - self.last < (0.02 if self.profile else 0.1):
            return
        self.last = now
        current = self.reap_adopted(census(self.profile))
        if not self.namespace:
            owners = {os.getpid()}
            for _ in range(64):
                more = {pid for pid, rec in current.items() if rec["ppid"] in owners}
                if more <= owners:
                    break
                owners |= more
            current = {pid: rec for pid, rec in current.items() if pid in owners}
        if self.enforce:
            require(len(current) <= 64, "resource_limit", "live process guard")
        self.remember(current.values())
        if self.profile and self.enforce:
            require(len(self.samples) < 33001, "resource_limit", "profile sample bound")
            self.samples.append({"monotonic_seconds": now,
                                 "processes": [self.known[f'{r["pid"]}:{r["start_ticks"]}'] for r in current.values()]})

    def remember(self, records):
        for rec in records:
            identity = f'{rec["pid"]}:{rec["start_ticks"]}'
            if identity not in self.known and len(self.known) >= 4096:
                if self.enforce:
                    raise Failure("resource_limit", "process identity history")
                continue
            role = "driver_fixture" if rec["pid"] == os.getpid() else \
                "product" if self.proc and rec["pid"] == self.proc.pid else \
                "browser" if "chrome" in rec["comm"].lower() else "product_child"
            self.known[identity] = {**rec, "role": role}

    def reap_adopted(self, current):
        if not self.namespace or os.getpid() != 1:
            return current
        reaped = False
        # The product Popen owns its status. Helpers reserve their group leaders
        # until final signaling and must not overlap observation.
        for rec in list(current.values())[:4096]:
            pid = rec["pid"]
            if rec["ppid"] != 1 or rec["state"] != "Z" or self.proc and pid == self.proc.pid:
                continue
            identity = process_identity(pid)
            if identity is None or any(identity[k] != rec[k] for k in ("pid", "ppid", "start_ticks", "state")):
                continue
            self.remember([rec])
            try:
                waited, _ = os.waitpid(pid, os.WNOHANG)
                reaped |= waited == pid
            except ChildProcessError:
                pass
        return census(self.profile) if reaped else current

    def signal_owned(self, number):
        self.observe(True)
        current = census()
        for rec in current.values():
            pid = rec["pid"]
            known = self.known.get(f'{pid}:{rec["start_ticks"]}')
            if pid != os.getpid() and (self.namespace or known is not None):
                try:
                    fd = os.pidfd_open(pid)
                    try:
                        signal.pidfd_send_signal(fd, number)
                    finally:
                        os.close(fd)
                except ProcessLookupError:
                    pass

    def reap(self):
        while True:
            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
                if not pid:
                    break
                if self.proc and pid == self.proc.pid:
                    self.proc.returncode = os.waitstatus_to_exitcode(status)
            except ChildProcessError:
                break


class Transport:
    """One outstanding RPC with nonblocking writes and continuous bounded drains."""
    def __init__(self, proc, owner, trial_end, stdio=True):
        self.proc, self.owner, self.trial_end, self.stdio = proc, owner, trial_end, stdio
        self.selector = selectors.DefaultSelector()
        self.streams = {"stdout": bytearray(), "stderr": bytearray()}
        self.buffer, self.response, self.outstanding = bytearray(), None, None
        self.sequence, self.notifications = 0, 0
        self.events, self.protocol = [], []
        self.phase, self.endpoint, self.alive = "setup", None, True
        self.output_root, self.last_output_check = None, 0
        self.task_end = trial_end
        for name in self.streams:
            stream = getattr(proc, name)
            os.set_blocking(stream.fileno(), False)
            self.selector.register(stream, selectors.EVENT_READ, name)
        if proc.stdin:
            os.set_blocking(proc.stdin.fileno(), False)

    def deadline(self, seconds=20):
        return min(time.monotonic() + seconds, self.task_end, self.trial_end)

    def received(self, message):
        require(isinstance(message, dict) and message.get("jsonrpc") == "2.0", "protocol_error", "invalid RPC envelope")
        if "method" in message:
            require("id" not in message and isinstance(message["method"], str),
                    "protocol_error", "unsupported server request")
            self.notifications += 1
            require(self.notifications <= 128, "resource_limit", "notification bound")
            self.events.append({"phase": self.phase, "kind": "server_notification", "envelope": message})
        else:
            require(type(message.get("id")) is int and message["id"] == self.outstanding and
                    self.response is None and (("result" in message) != ("error" in message)),
                    "protocol_error", "unknown or duplicate response ID")
            require("result" not in message or isinstance(message["result"], dict),
                    "protocol_error", "unsupported MCP result type")
            require("error" not in message or isinstance(message["error"], dict) and
                    type(message["error"].get("code")) is int and isinstance(message["error"].get("message"), str),
                    "protocol_error", "invalid RPC error")
            self.response = message

    def feed(self, chunk):
        self.buffer.extend(chunk)
        while b"\n" in self.buffer:
            line, _, rest = self.buffer.partition(b"\n")
            self.buffer = bytearray(rest)
            require(bool(line), "protocol_error", "empty stdio frame")
            self.received(json_load(bytes(line)))
        require(len(self.buffer) <= 4 * MIB, "resource_limit", "partial message bound")

    def pump(self, deadline, extra=None, *, pacing=False):
        now = time.monotonic()
        # Between completed tasks, only the trial deadline is active.
        hard_end = self.trial_end if pacing else min(self.task_end, self.trial_end)
        require(now < hard_end, "harness_deadline", "task/trial deadline")
        require(not pacing or self.outstanding is None, "protocol_error", "pacing during an RPC")
        remaining = min(deadline, hard_end) - now
        if pacing and remaining <= 0:
            return
        require(remaining > 0, "harness_deadline", "RPC/task/trial deadline")
        self.owner.observe()
        if self.output_root is not None and time.monotonic() - self.last_output_check >= 0.1:
            guard_output(self.output_root)
            self.last_output_check = time.monotonic()
        for key, mask in self.selector.select(min(remaining, 0.02 if self.owner.profile else 0.1)):
            if key.data not in self.streams:
                if extra:
                    extra(key, mask)
                continue
            chunk = os.read(key.fd, 65536)
            if not chunk:
                self.selector.unregister(key.fileobj)
                if key.data == "stdout":
                    self.alive = False
                    require(not self.buffer, "protocol_error", "partial stdout at EOF")
                continue
            data = self.streams[key.data]
            require(len(data) + len(chunk) <= 12 * MIB, "resource_limit", "stdio stream bound")
            data.extend(chunk)
            if self.stdio and key.data == "stdout":
                self.feed(chunk)

    def exchange_stdio(self, message, deadline):
        data = canonical(message) + b"\n"
        offset = 0
        self.selector.register(self.proc.stdin, selectors.EVENT_WRITE, "stdin")

        def write(key, _):
            nonlocal offset
            if key.data == "stdin":
                try:
                    offset += os.write(key.fd, data[offset:offset + 65536])
                except BrokenPipeError:
                    raise Failure("protocol_error", "MCP stdin closed") from None
                if offset == len(data):
                    self.selector.unregister(key.fileobj)
        try:
            while offset < len(data) or ("id" in message and self.response is None):
                self.pump(deadline, write)
                require(self.alive, "protocol_error", "MCP stdout closed")
        finally:
            try:
                self.selector.unregister(self.proc.stdin)
            except KeyError:
                pass

    def exchange_http(self, message, deadline):
        url = urlsplit(self.endpoint)
        body = canonical(message)
        headers = (f"POST /mcp HTTP/1.1\r\nHost: {url.netloc}\r\nContent-Type: application/json\r\n"
                   f"Accept: application/json\r\nMCP-Protocol-Version: {PROTOCOL}\r\n"
                   f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n").encode()
        request = headers + body
        conn = socket.socket()
        conn.setblocking(False)
        status = conn.connect_ex(("127.0.0.1", url.port))
        require(status in (0, errno.EINPROGRESS), "protocol_error", "HTTP connect failed")
        self.selector.register(conn, selectors.EVENT_READ | selectors.EVENT_WRITE, "http")
        received, offset, eof = bytearray(), 0, False

        def io(key, mask):
            nonlocal offset, eof
            if key.data != "http":
                return
            require(not conn.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), "protocol_error", "HTTP socket error")
            if mask & selectors.EVENT_WRITE and offset < len(request):
                offset += conn.send(request[offset:offset + 65536])
                if offset == len(request):
                    self.selector.modify(conn, selectors.EVENT_READ, "http")
            if mask & selectors.EVENT_READ:
                block = conn.recv(65536)
                if not block:
                    eof = True
                    self.selector.unregister(conn)
                require(len(received) + len(block) <= 4 * MIB + 16384,
                        "resource_limit", "HTTP response bound")
                received.extend(block)
        try:
            while not eof:
                self.pump(deadline, io)
        finally:
            try:
                self.selector.unregister(conn)
            except KeyError:
                pass
            conn.close()
        head, separator, payload = bytes(received).partition(b"\r\n\r\n")
        require(separator and len(head) <= 16384, "protocol_error", "HTTP headers missing or oversized")
        lines = head.decode("ascii").split("\r\n")
        status = int(lines[0].split()[1])
        fields = dict(line.lower().split(":", 1) for line in lines[1:])
        # Response headers are deliberately not retained.
        require(not any(k in fields for k in ("set-cookie", "authorization", "proxy-authenticate")),
                "client_policy_violation", "unexpected credential response header")
        self.protocol.append({"phase": self.phase, "kind": "http_status", "status": status,
                              "response_bytes": len(payload)})
        if "id" not in message:
            require(status in (200, 202, 204) and not payload, "protocol_error", "notification HTTP response")
            return
        require(status == 200 and fields.get("content-type", "").strip().startswith("application/json") and
                "transfer-encoding" not in fields and int(fields.get("content-length", "-1")) == len(payload),
                "protocol_error", "unexpected HTTP framing/status")
        self.received(json_load(payload))

    def notify(self):
        message = {"jsonrpc": "2.0", "method": "notifications/initialized"}
        self.protocol.append({"phase": self.phase, "kind": "client_notification", "envelope": message})
        (self.exchange_stdio if self.stdio else self.exchange_http)(message, self.deadline())

    def request(self, method, params, seconds=20):
        require(self.outstanding is None, "protocol_error", "concurrent RPC")
        self.sequence += 1
        require(self.sequence <= 64, "resource_limit", "RPC count bound")
        self.outstanding, self.response = self.sequence, None
        request = {"jsonrpc": "2.0", "id": self.sequence, "method": method, "params": params}
        require(len(canonical(request)) <= 4 * MIB, "resource_limit", "request message bound")
        ledger = self.protocol if method == "initialize" else self.events
        event = {"phase": self.phase, "kind": "rpc", "request": request}
        ledger.append(event)
        try:
            (self.exchange_stdio if self.stdio else self.exchange_http)(request, self.deadline(seconds))
            require(self.response is not None, "protocol_error", "missing RPC response")
            event["response"] = self.response
            return self.response
        finally:
            self.outstanding = None

    def initialize(self):
        response = self.request("initialize", {"protocolVersion": PROTOCOL, "capabilities": {},
                                "clientInfo": {"name": "reify-actual-mcp-comparison", "version": "1"}})
        require(response.get("result", {}).get("protocolVersion") == PROTOCOL,
                "protocol_error", "incompatible protocol version")
        self.notify()
        catalog = self.request("tools/list", {})
        tools = catalog.get("result", {}).get("tools")
        require(isinstance(tools, list) and bool(tools) and "nextCursor" not in catalog.get("result", {}),
                "protocol_error", "incomplete catalog")
        require(all(isinstance(t, dict) and isinstance(t.get("name"), str) for t in tools) and
                len({t["name"] for t in tools}) == len(tools), "protocol_error", "ambiguous catalog")
        return {t["name"]: t for t in tools}


def guard_output(root):
    count, total = 0, 0

    def walk(directory, depth):
        nonlocal count, total
        require(depth <= 8, "resource_limit", "produced output depth")
        with os.scandir(directory) as entries:
            for entry in entries:
                require(depth + 1 <= 8, "resource_limit", "produced output entry depth")
                count += 1
                require(count <= 128, "resource_limit", "produced output entries")
                if entry.is_symlink():
                    raise Failure("client_policy_violation", "produced output link")
                if entry.is_dir(follow_symlinks=False):
                    child = os.open(entry.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
                    try:
                        walk(child, depth + 1)
                    finally:
                        os.close(child)
                elif entry.is_file(follow_symlinks=False):
                    total += entry.stat(follow_symlinks=False).st_size
                    require(total <= 32 * MIB, "resource_limit", "produced output bytes")
                else:
                    raise Failure("client_policy_violation", "produced output special file")
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        walk(directory, 0)
    finally:
        os.close(directory)


def result_text(envelope):
    result = envelope.get("result", {})
    require(isinstance(result, dict), "protocol_error", "unexpected result type")
    blocks = result.get("content", [])
    require(isinstance(blocks, list), "protocol_error", "unexpected content type")
    texts, links = [], []
    for block in blocks:
        require(isinstance(block, dict), "protocol_error", "invalid content block")
        if block.get("type") == "text" and isinstance(block.get("text"), str):
            texts.append(block["text"])
        elif block.get("type") == "resource_link" and isinstance(block.get("uri"), str):
            links.append(block["uri"])
        else:
            raise Failure("protocol_error", "unsupported image/resource/content block", envelope)
    return "\n".join(texts), links


def schema_arguments(schema, args):
    require(isinstance(schema, dict) and schema.get("type") == "object" and
            isinstance(schema.get("properties", {}), dict), "protocol_error", "unsupported input schema")
    props = schema.get("properties", {})
    require(set(schema.get("required", [])) <= set(args) and set(args) <= set(props),
            "client_policy_violation", "arguments do not match advertised schema")
    for key, value in args.items():
        kind = props[key].get("type")
        allowed = kind if isinstance(kind, list) else [kind]
        actual = "boolean" if type(value) is bool else "string" if isinstance(value, str) else \
            "object" if isinstance(value, dict) else "null" if value is None else "unsupported"
        require(actual in allowed and ("enum" not in props[key] or value in props[key]["enum"]),
                "client_policy_violation", "argument type differs from advertised schema")
        if isinstance(value, str):
            require(len(value) >= props[key].get("minLength", 0) and
                    len(value) <= props[key].get("maxLength", 8192),
                    "client_policy_violation", "argument length differs from schema")


class Artifacts:
    def __init__(self, root, transport):
        self.root, self.transport, self.consumed = root, transport, []
        self.total = 0

    def inventory(self):
        listing = tree(self.root, 128, 8, 32 * MIB)
        for path, value in listing.items():
            if value["type"] == "file":
                value["consumed"] = any(item["relative_path"] == path and item["sha256"] == value["sha256"]
                                        for item in self.consumed)
        return listing

    def read(self, link):
        require(time.monotonic() < min(self.transport.task_end, self.transport.trial_end),
                "harness_deadline", "artifact deadline")
        url = urlsplit(link)
        require(url.scheme in ("", "file") and not url.netloc and not url.query and not url.fragment,
                "client_policy_violation", "unsupported artifact link")
        raw = unquote(url.path)
        require(".." not in Path(raw).parts and "\x00" not in raw,
                "client_policy_violation", "artifact traversal")
        candidate = Path(raw) if Path(raw).is_absolute() else self.root / raw
        try:
            relative = candidate.relative_to(self.root)
        except ValueError:
            raise Failure("client_policy_violation", "artifact outside owned output") from None
        data = read_regular(candidate, 2 * MIB)
        require(time.monotonic() < min(self.transport.task_end, self.transport.trial_end),
                "harness_deadline", "artifact read exceeded deadline")
        require(self.total + len(data) <= 8 * MIB, "resource_limit", "consumed artifact bound")
        try:
            text = data.decode("utf-8")
        except UnicodeError:
            raise Failure("protocol_error", "nontext artifact") from None
        self.total += len(data)
        entry = {"relative_path": str(relative), "bytes": len(data), "sha256": digest(data), "content": text}
        self.consumed.append(entry)
        self.transport.events.append({"phase": self.transport.phase, "kind": "artifact_read", **entry})
        return text

    def consume(self, envelope):
        text, links = result_text(envelope)
        # A complete inline snapshot takes precedence. Links are followed only for this step's snapshot.
        snapshots = re.findall(r"```ya?ml\n(.*?)\n```", text, re.S)
        require(len(snapshots) <= 1, "protocol_error", "ambiguous inline snapshots")
        if snapshots:
            return text, snapshots[0]
        candidates = links + re.findall(r"\[(?:Page snapshot|Snapshot)\]\(([^)]+)\)", text)
        candidates = list(dict.fromkeys(candidates))
        require(len(candidates) <= 1, "protocol_error", "ambiguous snapshot links")
        return text, self.read(candidates[0]) if candidates else None


def yaml_string(value):
    """The scalar grammar emitted by the pinned accessibility serializer."""
    if value.startswith('"'):
        try:
            parsed = json.loads(value)
        except ValueError:
            raise Failure("protocol_error", "unsupported snapshot quoting") from None
        require(isinstance(parsed, str), "protocol_error", "snapshot scalar type")
        return parsed
    if value.startswith("'"):
        require(value.endswith("'"), "protocol_error", "partial snapshot scalar")
        return value[1:-1].replace("''", "'")
    require(not any(c in value for c in "\n\r"), "protocol_error", "multiline snapshot scalar")
    return value


def snapshot_rows(snapshot):
    rows, row, indent = [], None, -1
    for line in snapshot.splitlines():
        match = re.match(r"^(\s*)- (row|cell|columnheader)(?: (.*))?$", line)
        if not match:
            continue
        depth, kind, payload = len(match[1]), match[2], match[3] or ""
        if kind == "row":
            if row is not None:
                rows.append(row)
            row, indent = [], depth
        else:
            require(row is not None and depth > indent, "protocol_error", "cell outside snapshot row")
            # ref and state annotations are outside the quoted accessible name.
            scalar = re.sub(r"(?: \[[^\]]+\])*:?$", "", payload)
            row.append((kind, yaml_string(scalar)))
    if row is not None:
        rows.append(row)
    require(rows and rows[0] == [("columnheader", c) for c in COLUMNS],
            "protocol_error", "unsupported snapshot table headers")
    require(all(len(row) == 5 and all(kind == "cell" for kind, _ in row) for row in rows[1:]),
            "protocol_error", "unsupported snapshot row layout")
    return normalize_rows([[value for _, value in row] for row in rows[1:]])


def normalize_rows(rows):
    result = []
    for row in rows:
        require(isinstance(row, (list, tuple)) and len(row) == 5 and
                all(isinstance(v, str) for v in row[:4]), "protocol_error", "unsupported record layout")
        stock = row[4]
        require(type(stock) is int and stock >= 0 or isinstance(stock, str) and
                re.fullmatch(r"0|[1-9][0-9]*", stock), "protocol_error", "invalid stock")
        result.append([*row[:4], int(stock)])
    return result


def markdown_rows(text):
    rows = []
    for line in text.splitlines():
        if line.startswith("|") and line.endswith("|"):
            cells = [cell.strip() for cell in line[1:-1].split("|")]
            if cells == list(COLUMNS) or all(re.fullmatch(r":?-+:?", c) for c in cells):
                continue
            require(len(cells) == 5, "protocol_error", "unsupported Markdown table")
            rows.append(cells)
    require(bool(rows), "incomplete_answer", "complete record table absent")
    return normalize_rows(rows)


def public_values(text, snapshot=False):
    if not snapshot:
        return [line.lstrip("#").strip() for line in text.splitlines() if line.strip()]
    values = []
    for line in text.splitlines():
        heading = re.match(r'^\s*- heading ("(?:[^"\\]|\\.)*") \[', line)
        paragraph = re.match(r'^\s*- (?:paragraph|text)(?: \[[^\]]+\])*: (.+)$', line)
        if heading:
            values.append(yaml_string(heading[1]))
        elif paragraph:
            values.append(yaml_string(paragraph[1]))
    return values


def check_answer(workload, envelope, snapshot, oracle, side):
    text, _ = result_text(envelope)
    require(not envelope.get("error") and not envelope.get("result", {}).get("isError"),
            "product_error", "product returned error", envelope)
    if side == "playwright":
        require(snapshot is not None, "incomplete_answer", "full snapshot absent")
        text = snapshot
        rows = snapshot_rows(snapshot)
    elif workload == "records":
        data = envelope.get("result", {}).get("structuredContent")
        require(isinstance(data, dict) and set(data) == {"category", "generation", "records"} and
                data["category"] == "Stationery" and isinstance(data["records"], list),
                "incomplete_answer", "complete structured records absent")
        require(all(isinstance(row, dict) and set(row) == set(COLUMNS) for row in data["records"]),
                "oracle_mismatch", "record field mismatch")
        rows = normalize_rows([[row[c] for c in COLUMNS] for row in data["records"]])
        text = canonical(data).decode()
    else:
        rows = markdown_rows(text)
    require(oracle["generation"] in text, "freshness_failure", "useful generation absent")
    require(len(rows) == len({row[0] for row in rows}) and
            sorted(rows) == sorted(oracle["records"]), "oracle_mismatch", "exact rows/cardinality/fields differ")
    values = public_values(text, side == "playwright")
    if workload == "document":
        require(oracle["title"] in values and all(fact in values for fact in FACTS),
                "oracle_mismatch", "document facts/title differ")
    elif side == "playwright" or workload == "search":
        complete = "Search complete" if workload == "search" else "Records complete"
        label = "Query: kitchen" if workload == "search" else "Category: Stationery"
        require(complete in values and label in values and "Count: " + str(oracle["count"]) in values and
                sum(v.startswith("Count:") for v in values) == 1,
                "incomplete_answer", "public completion/input/count absent")
    return {"rows": rows, "generation": oracle["generation"], "complete": True}


class Playwright:
    allowed = {"browser_navigate", "browser_type", "browser_wait_for", "browser_snapshot", "browser_close"}

    def __init__(self, transport, catalog, artifacts, fixture):
        self.transport, self.catalog, self.artifacts, self.fixture = transport, catalog, artifacts, fixture
        self.snapshot = None
        require(self.allowed <= set(catalog) and "browser_get_config" not in catalog and
                "browser_run_code_unsafe" in catalog, "setup_error", "incompatible no-extra-capabilities catalog")
        for name, args in (("browser_navigate", {"url": fixture.origin + "/document"}),
                           ("browser_type", {"target": "e1", "text": "kitchen", "submit": True}),
                           ("browser_wait_for", {"text": "Search complete"}),
                           ("browser_snapshot", {}), ("browser_close", {})):
            schema_arguments(catalog[name]["inputSchema"], args)

    def call(self, name, args, seconds=20):
        require(name in self.allowed, "client_policy_violation", "unsafe or unapproved tool")
        schema_arguments(self.catalog[name]["inputSchema"], args)
        if name == "browser_navigate":
            require(args == {"url": self.fixture.origin + WORKLOADS[self.fixture.workload]["path"]},
                    "client_policy_violation", "unapproved navigation")
        elif name == "browser_type":
            require(self.snapshot is not None and args == {"target": self.control(),
                    "text": WORKLOADS[self.fixture.workload]["input"], "submit": True},
                    "client_policy_violation", "unobserved control or changed semantic input")
        elif name == "browser_wait_for":
            require(args == {"text": "Records complete" if self.fixture.workload == "records" else "Search complete"},
                    "client_policy_violation", "unapproved wait")
        else:
            require(args == {}, "client_policy_violation", "unapproved snapshot/close arguments")
        envelope = self.transport.request("tools/call", {"name": name, "arguments": args}, seconds)
        _, snapshot = self.artifacts.consume(envelope)
        if snapshot is not None:
            self.snapshot = snapshot
        return envelope, snapshot

    def control(self):
        label = "Category" if self.fixture.workload == "records" else "Search inventory"
        matches = re.findall(r'^\s*- (?:textbox|searchbox) "' + re.escape(label) +
                             r'"(?: \[(?!ref=)[^\]]+\])* \[ref=([^\]]+)\](?:[^\n]*)$', self.snapshot or "", re.M)
        require(len(matches) == 1 and re.fullmatch(r"(?:f[0-9]+)?e[0-9]+", matches[0]),
                "client_policy_violation", "missing or ambiguous observed textbox")
        return matches[0]

    def setup(self):
        if self.fixture.workload != "document":
            envelope, _ = self.call("browser_navigate", {"url": self.fixture.origin + WORKLOADS[self.fixture.workload]["path"]})
            require(not envelope.get("error") and not envelope.get("result", {}).get("isError"),
                    "product_error", "form navigation failed", envelope)
            self.control()

    def solve(self):
        if self.fixture.workload == "document":
            return self.call("browser_navigate", {"url": self.fixture.origin + "/document"})
        envelope, snapshot = self.call("browser_type", {"target": self.control(),
            "text": WORKLOADS[self.fixture.workload]["input"], "submit": True})
        text, _ = result_text(envelope)
        complete = "Records complete" if self.fixture.workload == "records" else "Search complete"
        if envelope.get("error") or envelope.get("result", {}).get("isError"):
            return envelope, snapshot
        if complete not in (snapshot or text):
            envelope, snapshot = self.call("browser_wait_for", {"text": complete})
            text, _ = result_text(envelope)
        if not envelope.get("error") and not envelope.get("result", {}).get("isError") and \
                complete in (snapshot or text) and snapshot is None:
            envelope, snapshot = self.call("browser_snapshot", {})
        return envelope, snapshot


class Reify:
    def __init__(self, transport, catalog, sanitizer, fixture):
        self.transport, self.catalog, self.sanitizer, self.fixture = transport, catalog, sanitizer, fixture
        self.mount, self.tool, self.arguments = None, None, None
        require(set(catalog) == {"reify", "reify_call"}, "setup_error", "unexpected unmounted Reify catalog")

    def setup(self):
        work = WORKLOADS[self.fixture.workload]
        args = {"url": self.fixture.origin + work["path"], "goal": work["goal"], "fresh": True}
        schema_arguments(self.catalog["reify"]["inputSchema"], args)
        response = self.transport.request("tools/call", {"name": "reify", "arguments": args})
        if response.get("error") or response.get("result", {}).get("isError"):
            raise Failure("product_error", "bootstrap discovery rejected", response)
        data = self.sanitizer.bootstrap(response)
        tools = data.get("tools")
        require(isinstance(tools, list) and bool(tools), "protocol_error", "bootstrap definitions absent")
        candidates = []
        for tool in tools:
            if not isinstance(tool, dict):
                continue
            schema = tool.get("inputSchema", {})
            props = schema.get("properties", {})
            provenance = tool.get("_meta", {}).get("reify/provenance", {})
            tags = provenance.get("tags", [])
            source = provenance.get("sourceEndpoint")
            safe = (tool.get("annotations", {}).get("readOnlyHint") is True and
                    tool.get("_meta", {}).get("reify/isMutation") is False and "get" in tags and "mutation" not in tags)
            if self.fixture.workload == "document":
                # Document fallbacks have no provenance. Select the returned Markdown contract, not a name.
                selected = "section" in props and set(props) == {"section"} and \
                    "Markdown" in tool.get("description", "") and not schema.get("required")
                args = {}
            elif self.fixture.workload == "records":
                selected = safe and "openapi" in tags and source == self.fixture.origin + "/api/records" and \
                    props.get("category", {}).get("type") == "string" and bool(tool.get("outputSchema"))
                args = {"category": "Stationery"}
            else:
                selected = safe and "observed" in tags and "speculative_form" not in tags and \
                    source == self.fixture.origin + "/search/results" and props.get("q", {}).get("type") == "string"
                args = {"q": "kitchen"}
            if selected:
                schema_arguments(schema, args)
                candidates.append((tool, args))
        require(len(candidates) == 1, "client_policy_violation", "missing or ambiguous compiled read-only contract")
        self.mount, (self.tool, self.arguments) = data["mount"], candidates[0]

    def solve(self):
        args = {"mount": self.mount, "tool": self.tool["name"], "arguments": self.arguments}
        schema_arguments(self.catalog["reify_call"]["inputSchema"], args)
        schema_arguments(self.tool["inputSchema"], self.arguments)
        return self.transport.request("tools/call", {"name": "reify_call", "arguments": args}), None


def comparator_config(chromium, root, origin):
    return {"browser": {"browserName": "chromium", "isolated": True,
            "launchOptions": {"executablePath": chromium, "headless": True, "chromiumSandbox": True,
                              "timeout": 15000, "downloadsPath": str(root / "tmp/downloads")},
            "contextOptions": {"viewport": {"width": 1280, "height": 720}, "acceptDownloads": False,
                               "serviceWorkers": "block", "permissions": [], "ignoreHTTPSErrors": False}},
            "timeouts": {"action": 5000, "navigation": 15000, "expect": 5000, "settle": 500, "idle": 60000},
            "outputDir": str(root / "output"), "outputMaxSize": 8 * MIB,
            "snapshot": {"mode": "full", "boxes": False}, "imageResponses": "allow",
            "filePaths": "absolute", "network": {"allowedOrigins": [origin], "blockedOrigins": []}}


def tokenize(binary, data, trial_end):
    require(len(data) <= 32 * MIB, "resource_limit", "tokenizer stdin bound")
    deadline = min(time.monotonic() + 20, trial_end)
    proc = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}, start_new_session=True)
    identity = process_identity(proc.pid)
    buffers, offset = {"stdout": bytearray(), "stderr": bytearray()}, 0
    try:
        with selectors.DefaultSelector() as selector:
            for name in ("stdin", "stdout", "stderr"):
                stream = getattr(proc, name)
                os.set_blocking(stream.fileno(), False)
                selector.register(stream, selectors.EVENT_WRITE if name == "stdin" else selectors.EVENT_READ, name)
            while selector.get_map():
                remaining = deadline - time.monotonic()
                require(remaining > 0, "harness_deadline", "tokenizer deadline")
                for key, _ in selector.select(min(remaining, 0.1)):
                    if key.data == "stdin":
                        offset += os.write(key.fd, data[offset:offset + 65536])
                        if offset == len(data):
                            selector.unregister(key.fileobj)
                            proc.stdin.close()
                    else:
                        block = os.read(key.fd, 4096)
                        if not block:
                            selector.unregister(key.fileobj)
                        require(len(buffers[key.data]) + len(block) <= 4096,
                                "resource_limit", "tokenizer output bound")
                        buffers[key.data].extend(block)
            code = wait_unreaped(proc, deadline)
        require(code == 0 and not buffers["stderr"], "setup_error", "tokenizer failed without retained input")
        result = json_load(bytes(buffers["stdout"]))
        require(set(result) == {"encoder", "utf8_bytes", "tokens"} and
                result["encoder"] == "tiktoken-rs=0.12.1/cl100k_base/ordinary" and
                result["utf8_bytes"] == len(data) and type(result["tokens"]) is int and result["tokens"] >= 0,
                "protocol_error", "tokenizer identity/output mismatch")
        return {**result, "sha256": digest(data)}
    finally:
        try:
            kill_owned_group(proc, identity, 1)
        finally:
            for name in ("stdin", "stdout", "stderr"):
                getattr(proc, name).close()


def account_context(transport, sanitizer, binary, root, trial_end):
    phases = list(dict.fromkeys(event["phase"] for event in transport.events))
    records = []
    for phase in [*phases, "session"]:
        events = transport.events if phase == "session" else [e for e in transport.events if e["phase"] == phase]
        representation = {"schema_version": 1, "events": events}
        raw = canonical(representation)
        raw_counts = tokenize(binary, raw, trial_end)
        safe = sanitizer.clean(representation)
        sanitized = canonical(safe)
        safe_counts = tokenize(binary, sanitized, trial_end)
        (root / ("context-" + phase + ".json")).write_bytes(sanitized)
        records.append({"phase": phase, "raw_nonreplayable": raw_counts,
                        "sanitized_reproducible": safe_counts,
                        "path": "context-" + phase + ".json"})
    return {"schema_version": 1, "records": records, "warmup_in_session": True,
            "fragments_are_not_summed": True, "normalization": NORMALIZATION}


def namespace_setup(root, env):
    require(os.getpid() == 1 and os.getuid() != 0, "setup_error", "worker must be namespace PID 1 at original nonroot UID")
    deadline = time.monotonic() + 5
    records = []
    for argv in (["/usr/bin/ip", "link", "set", "lo", "up"],
                 ["/usr/bin/ip", "-j", "link", "show"],
                 ["/usr/bin/ip", "-j", "route", "show", "table", "all"]):
        record = run_bounded(argv, root, env, deadline, 65536)
        require(record["exit_code"] == 0 and "failure_class" not in record,
                record.get("failure_class", "setup_error"), "namespace netlink inspection failed")
        records.append(record)
    links, routes = json_load(records[1]["stdout"].encode()), json_load(records[2]["stdout"].encode())
    require([link["ifname"] for link in links] == ["lo"] and
            all(route.get("dev") == "lo" for route in routes), "setup_error", "unexpected namespace interface/route")
    return {"pid": os.getpid(), "uid": os.getuid(), "commands": records,
            "namespaces": {name: os.readlink("/proc/self/ns/" + name) for name in ("user", "net", "pid", "mnt")},
            "filesystem_isolation": "unverified"}


def network_bytes():
    try:
        with open("/proc/net/dev", encoding="ascii") as stream:
            for line in stream:
                if line.strip().startswith("lo:"):
                    values = line.split(":", 1)[1].split()
                    return {"loopback_rx_bytes": int(values[0]), "loopback_tx_bytes": int(values[8])}
    except (OSError, ValueError, IndexError):
        pass
    return None


def profile_summary(owner, fixture, network_start):
    by_identity = {}
    for sample in owner.samples:
        for process in sample["processes"]:
            key = (process["pid"], process["start_ticks"])
            by_identity.setdefault(key, []).append(process)
    # Final counters retained before reaping contribute to totals, never to
    # simultaneous process counts or sampled memory peaks.
    for process in getattr(owner, "known", {}).values():
        key = (process["pid"], process["start_ticks"])
        by_identity.setdefault(key, []).append(process)
    roles = {}
    ticks = os.sysconf("SC_CLK_TCK")
    for samples in by_identity.values():
        role = samples[-1]["role"]
        totals = roles.setdefault(role, {"observed_cpu_seconds": 0, "identities": 0,
                                         "io": {key: 0 for key in ("read_bytes", "write_bytes", "rchar", "wchar")},
                                         "io_unsupported_identities": 0})
        totals["identities"] += 1
        start = samples[0]["cpu_ticks"] if role == "driver_fixture" else 0
        totals["observed_cpu_seconds"] += (max(s["cpu_ticks"] for s in samples) - start) / ticks
        io_samples = [s["io"] for s in samples if s.get("io") is not None]
        if io_samples:
            for key in totals["io"]:
                totals["io"][key] += max(s[key] for s in io_samples) - (io_samples[0][key] if role == "driver_fixture" else 0)
        else:
            totals["io_unsupported_identities"] += 1
    rss, pss, pss_complete = [], [], True
    for sample in owner.samples:
        rss.append(sum(p["rss_bytes"] for p in sample["processes"]))
        pss_complete &= all(p.get("pss_bytes") is not None for p in sample["processes"])
        pss.append(sum(p.get("pss_bytes") or 0 for p in sample["processes"]))
    network_end = network_bytes()
    network = {k: network_end[k] - network_start[k] for k in network_start} if network_start and network_end else None
    return {"roles": roles, "sampled_aggregate_rss_peak_bytes": max(rss, default=0),
            "sampled_observed_pss_peak_bytes": max(pss, default=0), "pss_complete": pss_complete,
            "sampled_max_live_processes": max((len(s["processes"]) for s in owner.samples), default=0),
            "namespace_network_delta": network, "namespace_network_supported": network is not None,
            "fixture_requests": len(fixture.ledger) if fixture else 0,
            "fixture_response_body_bytes": sum(r["body_bytes"] for r in fixture.ledger) if fixture else 0,
            "cpu_boundary": "Observed product/browser ticks since birth, including retained exit counters; driver/fixture delta through the last observation. No child-CPU rollup is added.",
            "memory_boundary": "Periodic product-work samples. Teardown can update final CPU/I/O without adding memory samples. Sampled peaks are lower bounds; summed RSS counts shared pages more than once.",
            "unsupported": ["Exact exited-between-samples CPU/I/O and exact process-tree memory peaks"]}


def failure_record(exc, phase):
    return {"phase": phase, "failure_class": getattr(exc, "kind", "setup_error"),
            "detail": getattr(exc, "detail", type(exc).__name__),
            "envelope": getattr(exc, "envelope", None)}


def negative_outcome(report, fixture, adapter, envelope, snapshot, baseline, oracle, failure=None):
    requests = fixture.requests(baseline)
    work = check_requests("pending-search", report["side"], requests, oracle["generation"])
    text, _ = result_text(envelope) if envelope else ("", [])
    shell = fixture.render("/search/results?q=kitchen")[2]
    pending = b'aria-busy="true"' in shell and any(
        r["target"] == "/search/results?q=kitchen" and r["status"] == 200 and
        r.get("body_sha256") == digest(shell) for r in requests)
    exercised = adapter is not None and work["fresh_work"] and pending
    # Wait errors quote their requested text. Those diagnostics are not page completion.
    answer_text = snapshot or ("" if envelope and (envelope.get("error") or
                               envelope.get("result", {}).get("isError")) else text)
    false_completion = "Search complete" in answer_text or \
        any(row[0] in answer_text for row in RECORDS) or oracle["generation"] in answer_text
    # An expected product refusal requires actual execution, not a driver/setup timeout.
    kind = getattr(failure, "kind", None)
    refused = exercised and not false_completion and (kind is None or kind in ("product_error", "incomplete_answer"))
    report["negative"] = {"discovery_exercised": adapter is not None, "execution_exercised": exercised,
                          "pending_shell_requested": pending, "request_check": work,
                          "false_completion": false_completion, "expected_refusal": refused,
                          "outcome_class": "oracle_mismatch" if false_completion else kind or
                          ("incomplete_answer" if exercised else "product_error")}
    if false_completion:
        raise Failure("oracle_mismatch", "negative falsely completed", envelope)
    require(work["authority_ok"] and not fixture.violations,
            "client_policy_violation", "negative fixture authority violation")
    return refused


def close_trial(owner, transport, adapter, fixture, root, trial_end):
    end = min(time.monotonic() + 8, trial_end)
    owner.enforce = False
    record = {"mcp_close": "not_applicable", "escalations": []}
    if transport:
        transport.phase, transport.task_end = "cleanup", end
        if isinstance(adapter, Playwright) and transport.alive and transport.outstanding is None:
            try:
                envelope, _ = adapter.call("browser_close", {}, min(2, max(0, end - time.monotonic())))
                record["mcp_close"] = "passed" if not envelope.get("error") and not envelope.get("result", {}).get("isError") else "product_error"
            except (Failure, OSError) as exc:
                record["mcp_close"] = failure_record(exc, "cleanup")
        if owner.proc and owner.proc.stdin and not owner.proc.stdin.closed:
            owner.proc.stdin.close()
    normal_end = min(end, time.monotonic() + 1)
    if owner.proc and not isinstance(adapter, Playwright):
        current = census()
        if current.get(owner.proc.pid, {}).get("start_ticks") == next(
                (r["start_ticks"] for r in owner.known.values() if r["pid"] == owner.proc.pid), None):
            os.kill(owner.proc.pid, signal.SIGTERM)
        record["graceful_signal"] = "SIGTERM"
    while time.monotonic() < normal_end and owner.proc and owner.proc.poll() is None:
        if transport:
            try:
                transport.pump(normal_end)
            except Failure:
                break
        owner.reap()
    if owner.proc and owner.proc.poll() is None:
        owner.signal_owned(signal.SIGTERM)
        record["escalations"].append("SIGTERM")
    graceful_end = min(end, time.monotonic() + 1)
    while time.monotonic() < graceful_end:
        owner.reap()
        current = census()
        if set(current) <= {os.getpid()}:
            break
        if transport:
            try:
                transport.pump(graceful_end)
            except Failure:
                break
    current = census()
    if set(current) - {os.getpid()}:
        owner.signal_owned(signal.SIGKILL)
        record["escalations"].append("SIGKILL")
    while time.monotonic() < end:
        owner.reap()
        current = census()
        if set(current) <= {os.getpid()}:
            break
        with selectors.DefaultSelector() as selector:
            selector.select(min(0.02, max(0, end - time.monotonic())))
    if transport:
        # Drain already closed pipes before retaining the complete safe stderr/stdout.
        drain_end = min(end, time.monotonic() + 0.2)
        while transport.selector.get_map() and time.monotonic() < drain_end:
            try:
                transport.pump(drain_end)
            except Failure as exc:
                record["drain_failure"] = failure_record(exc, "cleanup")
                break
        transport.selector.close()
        for name in ("stdin", "stdout", "stderr"):
            stream = getattr(transport.proc, name)
            if stream:
                stream.close()
    record["survivors"] = [r for pid, r in census().items() if pid != os.getpid()]
    record["product_exit_code"] = owner.proc.returncode if owner.proc else None
    record["fixture"] = fixture.close(deadline=end) if fixture else {"not_started": True}
    for directory in ("tmp", "home"):
        shutil.rmtree(root / directory)
        (root / directory).mkdir(mode=0o700)
    record["private_roots_empty"] = all(not any((root / p).iterdir()) for p in ("tmp", "home"))
    record["normal_cleanup"] = not record["survivors"] and record["private_roots_empty"] and \
        not record.get("drain_failure") and (record["mcp_close"] in ("passed", "not_applicable")) and \
        record["fixture"].get("listener_closed", True) and record["fixture"].get("thread_stopped", True) and \
        not any(record["fixture"].get(key, 0) for key in
                ("active_connections", "worker_threads", "worker_failures", "accept_failures"))
    return record


def run_worker(spec):
    root = Path(spec["root"])
    for directory in ("home/config", "home/cache", "home/data", "home/run", "tmp", "output"):
        (root / directory).mkdir(mode=0o700, parents=True, exist_ok=True)
    sanitizer = Sanitizer([(str(root), "<TRIAL>"), (spec["setup_root"], "<SETUP>"),
                           (spec["reify"], "<REIFY>"), (spec["chromium"], "<CHROMIUM>"),
                           (spec["tokenizer"], "<TOKENIZER>")])
    report = {"schema_version": 1, "method_version": METHOD_VERSION,
              "side": spec["side"], "workload": spec["workload"], "block": spec["block"],
              "mode": spec["mode"], "calls": [], "status": "failed", "limits": LIMITS}
    negative = spec["workload"] == "pending-search"
    phases = ["negative"] if negative else ["cold", "warmup"] + [f"warm-{i:02}" for i in range(spec["warm_calls"])]
    report["calls"] = [{"phase": name, "outcome": "not_run"} for name in phases]
    trial_end = time.monotonic() + (30 if negative else 660)
    owner, transport, fixture, adapter, artifacts, temp_fd = Owner(spec["mode"] == "profile"), None, None, None, None, None
    env = isolated_env(root, spec["setup"]["node"]["path"])
    baseline, oracle, phase = 0, None, "namespace_setup"
    fatal, network_start, cold_start, active_call, start = None, None, None, None, None
    try:
        report["namespace"] = namespace_setup(root, env)
        if owner.profile:
            network_start = network_bytes()
        fixture = Fixture(spec["workload"])
        sanitizer.replacements.append((fixture.origin, "http://<FIXTURE>"))
        report["discovery_generation"] = fixture.marker
        temp_fd = os.open(root / "tmp", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        alias = f"/proc/{os.getpid()}/fd/{temp_fd}"
        st, real = os.stat(alias), os.stat(root / "tmp")
        require((st.st_dev, st.st_ino) == (real.st_dev, real.st_ino) and
                Path(alias).resolve() == root / "tmp", "setup_error", "temporary descriptor alias mismatch")
        report["temp_alias"] = {"same_device_inode": True, "resolved_equal": True, "alias": alias}
        sanitizer.replacements.append((alias, "<TMP_ALIAS>"))
        env.update({"TMPDIR": alias, "TMP": alias, "TEMP": alias, "PWTEST_SOCKETS_DIR": alias + "/s"})
        if spec["side"] == "playwright":
            config = comparator_config(spec["chromium"], root, fixture.origin)
            (root / "config.json").write_bytes(canonical(config))
            argv = [spec["setup"]["node"]["path"], str(Path(spec["setup_root"]) / "install/node_modules/@playwright/mcp/cli.js"),
                    "--config", str(root / "config.json")]
            report["overrides"] = config
        else:
            argv = [spec["reify"], "--chromium", spec["chromium"], "--chromium-sandbox", "enabled",
                    "--fresh", "--render-search", "--color", "never",
                    "serve", "--port", "0", "--warm-browser=true"]
            report["overrides"] = {"private_store": True, "fresh_discovery": True, "render_search": True,
                                   "warm_probe_pool": True, "renderer_browser": "fresh per search execution",
                                   "chromium_sandbox_requested": "enabled",
                                   "chromium_sandbox_attestation": "unverified"}
        report["launch"] = {"argv": argv, "env": env, "cwd": str(root / "output")}
        phase = "setup"
        report["host_load_start"] = list(os.getloadavg())
        if owner.profile:
            owner.observe(True)
        cold_start = time.monotonic_ns()
        active_call, start = report["calls"][0], cold_start
        active_call["outcome"] = "failed"
        task_end = min(trial_end - 8, time.monotonic() + (15 if negative else 45))
        owner.proc = subprocess.Popen(argv, cwd=root / "output", env=env, stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        transport = Transport(owner.proc, owner, trial_end, spec["side"] == "playwright")
        transport.task_end = task_end
        transport.output_root = root / "output"
        report["product_identity"] = {"pid": owner.proc.pid, "start_ticks": census()[owner.proc.pid]["start_ticks"]}
        if spec["side"] == "reify":
            while transport.endpoint is None:
                transport.pump(transport.deadline())
                matches = re.findall(rb"http://127\.0\.0\.1:([0-9]+)/mcp", transport.streams["stdout"])
                if matches:
                    require(len(set(matches)) == 1, "protocol_error", "ambiguous Reify endpoint")
                    transport.endpoint = "http://127.0.0.1:" + matches[0].decode() + "/mcp"
                    sanitizer.replacements.append((transport.endpoint.removesuffix("/mcp"), "http://<REIFY_HTTP>"))
                require(transport.alive, "setup_error", "Reify exited before readiness")
        catalog = transport.initialize()
        artifacts = Artifacts(root / "output", transport)
        adapter = Playwright(transport, catalog, artifacts, fixture) if spec["side"] == "playwright" else \
            Reify(transport, catalog, sanitizer, fixture)
        adapter.setup()
        report["catalog"] = {"count": len(catalog), "tools": list(catalog.values()),
                             "optional_capabilities": [], "server_tools_disabled": False}
        if isinstance(adapter, Reify):
            report["selected_definition"] = adapter.tool
        report["setup_elapsed_ns"] = time.monotonic_ns() - cold_start
        can_continue = True
        for index, call in enumerate(report["calls"]):
            phase = call["phase"]
            if not can_continue:
                continue
            # Pacing is outside arming and every warm useful-call timer.
            if phase.startswith("warm-"):
                pause_end = min(time.monotonic() + 0.1, trial_end)
                while time.monotonic() < pause_end:
                    transport.pump(pause_end, pacing=True)
            transport.phase = phase
            if index:
                transport.task_end = min(trial_end - 8, time.monotonic() + 45)
            oracle, baseline = fixture.arm(phase)
            start = cold_start if index == 0 else time.monotonic_ns()
            active_call = call
            call.update(outcome="failed", generation=oracle["generation"], request_baseline=baseline)
            envelope, snapshot = None, None
            try:
                envelope, snapshot = adapter.solve()
                if negative:
                    if envelope.get("error") or envelope.get("result", {}).get("isError"):
                        failure = Failure("product_error", "pending execution did not complete", envelope)
                    else:
                        failure = Failure("incomplete_answer", "pending execution did not complete", envelope)
                    accepted = negative_outcome(report, fixture, adapter, envelope, snapshot, baseline, oracle, failure)
                    require(accepted, report["negative"]["outcome_class"], "negative execution unverified", envelope)
                    call["outcome"] = "expected_refusal"
                else:
                    call["answer"] = check_answer(spec["workload"], envelope, snapshot, oracle, spec["side"])
                    work = check_requests(spec["workload"], spec["side"], fixture.requests(baseline), oracle["generation"])
                    call["request_check"] = work
                    require(work["authority_ok"] and not fixture.violations, "client_policy_violation", "fixture authority violation")
                    require(work["fresh_work"], "freshness_failure", "fresh phase-specific requests absent")
                    call["outcome"] = "passed"
                require(time.monotonic() < min(transport.task_end, transport.trial_end),
                        "harness_deadline", "verification exceeded task/trial deadline")
                call["elapsed_ns"] = time.monotonic_ns() - start
            except (Failure, OSError, ValueError, KeyError) as exc:
                call["outcome"] = "failed"
                call["elapsed_ns"] = time.monotonic_ns() - start
                call["failure"] = failure_record(exc, phase)
                transport.events.append({"phase": phase, "kind": "client_error", **call["failure"]})
                if negative:
                    negative_outcome(report, fixture, adapter, envelope, snapshot, baseline, oracle, exc)
                can_continue = phase.startswith("warm-") and isinstance(exc, Failure) and exc.kind in (
                    "product_error", "incomplete_answer", "oracle_mismatch", "freshness_failure") and transport.alive
            call["requests"] = fixture.requests(baseline)
            active_call = None
        report["continuity"] = {"same_product_process": owner.proc.poll() is None,
                                "mounts": 1 if isinstance(adapter, Reify) else 0,
                                "driver_restarts": 0, "driver_remounts": 0,
                                "browser_launch_total": "unknown; sampled identities are observations"}
        report["status"] = "passed" if all(c["outcome"] in ("passed", "expected_refusal") for c in report["calls"]) else "failed"
    except Exception as exc:
        fatal = failure_record(exc, phase)
        if transport:
            transport.events.append({"phase": phase, "kind": "client_error", **fatal})
        report["failure"] = fatal
        if active_call is not None:
            active_call.update(outcome="failed", elapsed_ns=time.monotonic_ns() - start, failure=fatal)
        if negative and "negative" not in report:
            report["negative"] = {"discovery_exercised": adapter is not None,
                                  "execution_exercised": False, "expected_refusal": False,
                                  "outcome_class": fatal["failure_class"]}
    finally:
        if spec["side"] == "reify" and transport and not sanitizer.capabilities:
            sanitizer.quarantined = True
        report["cleanup"] = close_trial(owner, transport, adapter, fixture, root, trial_end)
        report["host_load_end"] = list(os.getloadavg())
        if temp_fd is not None:
            os.close(temp_fd)
        if not report["cleanup"]["normal_cleanup"]:
            report["status"] = "failed"
            report["cleanup"]["failure_class"] = "cleanup_failure"
        if fixture:
            report["fixture_requests"], report["fixture_violations"] = fixture.requests(), fixture.violations
            if report["cleanup"].get("fixture", {}).get("capacity_rejections", 0):
                report["status"] = "failed"
                report["fixture_failure"] = {"phase": "fixture", "failure_class": "resource_limit",
                                             "detail": "fixture connection admission bound"}
        if transport:
            report["protocol_ledger"] = transport.protocol
            report["events"] = transport.events
            report["streams"] = {name: bytes(data).decode("utf-8", "replace") for name, data in transport.streams.items()}
            report["stream_bytes"] = {name: len(data) for name, data in transport.streams.items()}
        report["observed_processes"] = list(owner.known.values())
        try:
            report["artifacts"] = artifacts.inventory() if artifacts else {}
            if transport and not sanitizer.quarantined:
                report["context"] = account_context(transport, sanitizer, spec["tokenizer"], root, trial_end)
            if owner.profile:
                sanitizer.write(root / "profile.json", {"samples": owner.samples,
                    "clock_ticks_per_second": os.sysconf("SC_CLK_TCK"), "interval_ms": 20,
                    "summary": profile_summary(owner, fixture, network_start),
                    "limits": ["Sampled peaks are lower bounds. Summed RSS double-counts shared pages.",
                               "CPU and I/O cover observed identities and retained exit counters; processes never observed can be missed.",
                               "Driver and fixture share one process. Child CPU is not added twice."]})
        except (Failure, OSError) as exc:
            report["accounting_failure"] = failure_record(exc, "accounting")
            report["status"] = "failed"
        safe = sanitizer.clean(report) if not sanitizer.quarantined else {
            "schema_version": 1, "method_version": METHOD_VERSION,
            "side": spec["side"], "workload": spec["workload"], "block": spec["block"],
            "mode": spec["mode"], "status": "failed", "calls": [
                {"phase": call["phase"], "outcome": call["outcome"],
                 **({"elapsed_ns": call["elapsed_ns"]} if "elapsed_ns" in call else {})}
                for call in report["calls"]],
            "failure": {"phase": phase, "failure_class": "protocol_error",
                        "detail": "potential capability without valid bootstrap; untrusted evidence quarantined"},
            "cleanup": report["cleanup"]}
        safe["redactions"] = {"capability_count": len(sanitizer.capabilities), "locations": sanitizer.locations,
                              "raw_values_retained": False, "quarantined": sanitizer.quarantined}
        (root / "report.json").write_bytes(canonical(safe))
    return 0 if report["status"] == "passed" else 1


def block_order(block):
    workloads = list(POSITIVE[block % 3:] + POSITIVE[:block % 3])
    result = []
    for index, workload in enumerate(workloads):
        sides = ("reify", "playwright") if (block + index) % 2 == 0 else ("playwright", "reify")
        result.extend((workload, side) for side in sides)
    result.extend(("pending-search", side) for side in (("reify", "playwright") if block % 2 == 0 else ("playwright", "reify")))
    return result


def stats(values):
    if not values:
        return None
    ordered = sorted(values)
    return {"count": len(values), "mean": statistics.mean(values), "median": statistics.median(values),
            "min": ordered[0], "max": ordered[-1], "p95_nearest_rank": ordered[math.ceil(0.95 * len(values)) - 1]}


def summarize(reports, mode):
    summary = {}
    blocks, warm = (5, 10) if mode == "measure" else (1, 1)
    for workload in WORKLOADS:
        lanes = {}
        for side in ("reify", "playwright"):
            sessions = [r for r in reports if r["workload"] == workload and r["side"] == side]
            phases = {"negative": blocks} if workload == "pending-search" else {
                "cold": blocks, "warmup": blocks, "warm": blocks * warm}
            counts = {}
            for phase, planned in phases.items():
                calls = [c for r in sessions for c in r["calls"] if c["phase"] == phase or
                         phase == "warm" and c["phase"].startswith("warm-")]
                attempted = [c for c in calls if c["outcome"] != "not_run"]
                passed = [c for c in attempted if c["outcome"] in ("passed", "expected_refusal")]
                counts[phase] = {"planned": planned, "attempted": len(attempted), "passed": len(passed),
                                 "failed": len(attempted) - len(passed), "not_run": planned - len(attempted)}
                if mode == "measure" and phase in ("cold", "warm"):
                    counts[phase]["successful_latency_ns"] = stats([c["elapsed_ns"] for c in passed])
            lanes[side] = {"counts": counts, "session_failures": sum(r["status"] != "passed" for r in sessions)}
        if workload != "pending-search" and mode == "measure":
            pairs = []
            for block in range(5):
                pair = {}
                for side in ("reify", "playwright"):
                    match = [r for r in reports if r["block"] == block and r["side"] == side and r["workload"] == workload]
                    if len(match) == 1 and match[0]["status"] == "passed":
                        values = [c["elapsed_ns"] for c in match[0]["calls"] if c["phase"].startswith("warm-") and c["outcome"] == "passed"]
                        if len(values) == 10:
                            pair[side] = {"warm_median_ns": statistics.median(values),
                                          "session_tokens": next(r["sanitized_reproducible"]["tokens"] for r in
                                              match[0]["context"]["records"] if r["phase"] == "session")}
                pairs.append(pair)
            complete = all(set(p) == {"reify", "playwright"} for p in pairs)
            decision = {"complete_pairs": sum(set(p) == {"reify", "playwright"} for p in pairs),
                        "pairs": pairs, "latency": "inconclusive", "context": "inconclusive",
                        "recommend_reify": False}
            if complete:
                a = [p["reify"]["warm_median_ns"] for p in pairs]
                b = [p["playwright"]["warm_median_ns"] for p in pairs]
                def benefit(x, y):
                    return statistics.median(y) - statistics.median(x) >= 5_000_000 and \
                        statistics.median(x) <= 0.8 * statistics.median(y) and \
                        all(u < v for u, v in zip(x, y)) and max(x) < min(y)
                decision["latency"] = "reify_benefit" if benefit(a, b) else "playwright_benefit" if benefit(b, a) else "inconclusive"
                ratios = [p["reify"]["session_tokens"] / p["playwright"]["session_tokens"] for p in pairs]
                decision["context_ratios"] = ratios
                decision["context"] = "reify_benefit" if all(r <= 0.8 for r in ratios) else "inconclusive"
                decision["recommend_reify"] = decision["latency"] == "reify_benefit" or \
                    decision["context"] == "reify_benefit" and decision["latency"] != "playwright_benefit"
            lanes["decision"] = decision
        summary[workload] = lanes
    return summary


def source_identity():
    root = Path(__file__).resolve().parents[1]
    paths = (*OWNED, "Cargo.toml", "Cargo.lock", "crates/reify-cli/Cargo.toml")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    production = subprocess.check_output(["git", "ls-files", "-z", "crates", "bindings", "test-support"], cwd=root).split(b"\0")
    hashes = {os.fsdecode(p): digest(read_regular(root / os.fsdecode(p), 32 * MIB)) for p in production if p}
    return {"head": head, "worktree": str(root), "files": {p: digest(read_regular(root / p, 32 * MIB)) for p in paths},
            "production_tree_sha256": digest(canonical(hashes))}


def cpu_identity():
    try:
        with open("/proc/cpuinfo", encoding="utf-8") as stream:
            text = stream.read(MIB + 1)
        require(len(text.encode()) <= MIB, "resource_limit", "CPU description bound")
        processors = [dict(line.split(":", 1) for line in group.splitlines() if ":" in line)
                      for group in text.split("\n\n") if group.strip()]
        processors = [{k.strip(): v.strip() for k, v in processor.items()} for processor in processors]
        cores = {(p["physical id"], p["core id"]) for p in processors if "physical id" in p and "core id" in p}
        return {"supported": True, "models": sorted({p["model name"] for p in processors if "model name" in p}),
                "physical_cores": len(cores) if cores else None,
                "affinity_logical_cpus": len(os.sched_getaffinity(0)), "clock_ticks_per_second": os.sysconf("SC_CLK_TCK")}
    except OSError:
        return {"supported": False}


def frozen_contract(args, setup):
    root = Path(args.comparator_setup).resolve()
    return {"schema_version": 1, "method_version": METHOD_VERSION,
            "source": source_identity(), "bounds": BOUNDS, "thresholds": THRESHOLDS,
            "normalization": NORMALIZATION, "protocol": PROTOCOL, "seed": 20261207,
            "order": [block_order(block) for block in range(5)], "blocks": 5,
            "calls_per_positive_session": {"cold": 1, "warmup": 1, "timed_warm": 10, "pace_ms": 100},
            "fixture": {"records": RECORDS, "workloads": WORKLOADS, "connection_policy": CONNECTION_POLICY,
                        "sha256": digest(read_regular(Path(__file__).with_name("mcp_benchmark_fixture.py"), MIB))},
            "binaries": {role: file_identity(getattr(args, role)) for role in ("reify", "chromium", "tokenizer")},
            "setup": {"sha256": digest(read_regular(root / "setup.json", 2 * MIB)), "identity": setup},
            "comparator_overrides": comparator_config("<CHROMIUM>", Path("<TRIAL>"), "http://<FIXTURE>"),
            "action_policy": {"playwright": ["consume full catalog", "navigate fixed page", "consume automatic output",
                              "resolve unique returned target", "type fixed semantic input and submit",
                              "consume automatic output", "one public text wait if absent",
                              "one empty snapshot only if completion lacks snapshot", "full oracle", "MCP close"],
                              "reify": ["initialize and full unmounted catalog", "bootstrap fixed URL and goal",
                              "select unique schema and provenance", "ordinary reify_call", "full oracle"]},
            "oracles": {"fields": COLUMNS, "document_facts": FACTS, "row_equality": "exact with duplicates rejected",
                        "stock": "nonnegative integer or exact decimal cell text",
                        "freshness": "new generation in output and phase-specific request deltas",
                        "pending_search": "observed execution and pending shell, no completion, rows or generation"},
            "host": {"os": os.uname().sysname, "machine": os.uname().machine, "kernel": os.uname().release,
                     "logical_cpus": os.cpu_count(), "cpu": cpu_identity()},
            "reify_launch": {"fresh": True, "render_search": True, "warm_browser": True,
                             "chromium_sandbox_requested": "enabled",
                             "chromium_sandbox_attestation": "unverified", "transport": "HTTP"},
            "tokenizer": "tiktoken-rs=0.12.1/cl100k_base/ordinary",
            "framing": {"schema_version": 1, "events": "ordered complete list/call pairs, notifications, errors and necessary artifact text"},
            "prerequisites": {"linux_namespaces": True, "filesystem_isolation": "unverified"}}


def validate_manifest(manifest, contract):
    require(set(manifest) == {"schema_version", "contract", "validation"} and manifest["schema_version"] == 1 and
            canonical(manifest["contract"]) == canonical(contract), "setup_error", "frozen manifest input/contract drift")
    validation = manifest["validation"]
    require(set(validation) == {"accepted", "outcomes"} and validation["accepted"] is True and
            len(validation["outcomes"]) == 8 and
            {(r["side"], r["workload"]) for r in validation["outcomes"]} ==
            {(side, workload) for side in ("reify", "playwright") for workload in WORKLOADS} and
            all(r["status"] == "passed" and (r["workload"] != "pending-search" or
                r["execution_exercised"] and r["expected_refusal"]) for r in validation["outcomes"]),
            "setup_error", "manifest lacks complete functional acceptance")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--validate-only", action="store_true")
    mode.add_argument("--profile-only", action="store_true")
    parser.add_argument("--experiment-id")
    parser.add_argument("--frozen-manifest", type=Path)
    parser.add_argument("--manifest-sha256")
    for name in ("reify", "comparator-setup", "chromium", "tokenizer", "output-dir"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    require(sys.platform == "linux", "setup_error", "Linux namespaces are required")
    mode_name = "validate" if args.validate_only else "profile" if args.profile_only else "measure"
    require(mode_name != "measure" or args.experiment_id and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", args.experiment_id),
            "setup_error", "measurement requires an explicit experiment ID")
    root = args.output_dir.absolute()
    root.mkdir(mode=0o700)
    reports, result, code = [], {"schema_version": 1, "method_version": METHOD_VERSION,
                                "mode": mode_name, "experiment_id": args.experiment_id}, 1
    safe = Sanitizer()
    try:
        setup = verify_setup(args.comparator_setup.resolve())
        contract = frozen_contract(args, setup)
        pins = json_load(read_regular(PINS, MIB))
        require(contract["binaries"]["chromium"]["sha256"] == pins["browser_sha256"],
                "setup_error", "browser bytes differ from validated pin")
        if mode_name != "validate":
            require(args.frozen_manifest and args.manifest_sha256, "setup_error", "frozen manifest and SHA-256 required")
            data = read_regular(args.frozen_manifest, 32 * MIB)
            require(digest(data) == args.manifest_sha256, "setup_error", "frozen manifest hash mismatch")
            validate_manifest(json_load(data, 32 * MIB), contract)
        result["contract"] = contract
        blocks = range(5) if mode_name == "measure" else range(1)
        for block in blocks:
            for workload, side in block_order(block):
                trial = root / f"block-{block}-{workload}-{side}"
                trial.mkdir(mode=0o700)
                spec = {"root": str(trial), "mode": mode_name, "side": side, "workload": workload,
                        "block": block, "setup_root": str(args.comparator_setup.resolve()), "setup": setup,
                        "warm_calls": 10 if mode_name == "measure" else 1,
                        **{role: str(getattr(args, role).resolve()) for role in ("reify", "chromium", "tokenizer")}}
                spec_path = trial / "worker-input.json"
                safe.write(spec_path, spec)
                argv = ["/usr/bin/unshare", "--user", "--map-current-user", "--keep-caps", "--net", "--pid",
                        "--fork", "--kill-child=SIGKILL", "--mount-proc", "--", sys.executable, "-B",
                        str(Path(__file__).resolve()), "--_worker", str(spec_path)]
                env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "TZ": "UTC"}
                invocation = run_bounded(argv, trial, env, time.monotonic() + (38 if workload == "pending-search" else 668), 65536)
                safe.write(trial / "namespace-invocation.json", invocation)
                path = trial / "report.json"
                if path.exists():
                    report = json_load(read_regular(path, 32 * MIB), 32 * MIB)
                else:
                    report = {"side": side, "workload": workload, "block": block, "calls": [], "status": "failed",
                              "failure": {"phase": "namespace", "failure_class": invocation.get("failure_class", "setup_error"),
                                          "detail": "worker did not retain report"}}
                report["namespace_exit_code"] = invocation["exit_code"]
                if invocation["exit_code"] != 0 or "failure_class" in invocation:
                    report["status"] = "failed"
                    report["namespace_failure"] = {"phase": "namespace", "failure_class":
                        invocation.get("failure_class", "protocol_error"), "detail": "worker invocation failed"}
                reports.append(report)
                # Every independent side stays in the denominator, even when its partner failed.
                safe.write(root / "progress.json", {"mode": mode_name, "completed": len(reports),
                                                   "outcomes": [{k: r[k] for k in ("side", "workload", "block", "status")} for r in reports]})
        outcomes = [{"side": r["side"], "workload": r["workload"], "status": r["status"],
                     **({"execution_exercised": r.get("negative", {}).get("execution_exercised", False),
                         "expected_refusal": r.get("negative", {}).get("expected_refusal", False)}
                        if r["workload"] == "pending-search" else {})} for r in reports]
        accepted = all(r["status"] == "passed" for r in reports) and len(reports) == (40 if mode_name == "measure" else 8)
        result.update(status="passed" if accepted else "failed", outcomes=outcomes,
                      summary=summarize(reports, mode_name), session_reports=[str(p.relative_to(root)) for p in root.glob("block-*/report.json")])
        if mode_name == "validate":
            safe.write(root / "candidate-manifest.json", {"schema_version": 1, "contract": contract,
                                                       "validation": {"accepted": accepted, "outcomes": outcomes}})
        code = 0 if accepted else 1
    except (Failure, OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        result.update(status="failed", failure=failure_record(exc, "orchestration"))
    safe.write(root / "report.json", result)
    print(json.dumps({"status": result["status"], "mode": mode_name, "output_dir": str(root),
                      "measured_blocks": 5 if mode_name == "measure" and code == 0 else 0}))
    return code


if __name__ == "__main__":
    try:
        if len(sys.argv) == 3 and sys.argv[1] == "--_worker":
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
            worker_spec = json_load(read_regular(Path(sys.argv[2]), 2 * MIB))
            sys.exit(run_worker(worker_spec))
        sys.exit(main())
    except Exception as error:
        # Never let an exception repr or raw product envelope reach stderr.
        print(json.dumps({"status": "failed", "failure_class": getattr(error, "kind", "setup_error"),
                          "detail": type(error).__name__}), file=sys.stderr)
        sys.exit(1)
