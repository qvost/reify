#!/usr/bin/env python3
"""Check named public read-only tasks through an explicit Reify executable.

Each task lists its tools, verifies the selected operation and provenance, then
executes it in a separate process. Reports retain checks and output digests, not
raw upstream content. These are completion checks, not performance benchmarks.
"""

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = ROOT / "tests/fixtures/sites.json"
MAX_OUTPUT = 2 * 1024 * 1024
DOCUMENT_TOOLS = {"read_document", "list_links", "get_contact_points", "inspect_page"}
KNOWN_TAGS = {
    "prewarmed", "observed", "openapi", "get", "head", "post", "mutation",
    "read_only", "speculative_form", "community", "local_cache", "local_profile",
}
IDENTIFIER = re.compile(r"[a-zA-Z][a-zA-Z0-9_-]{0,95}\Z")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def public_url(value):
    require(isinstance(value, str) and len(value) <= 2048, "invalid public URL")
    parts = urlsplit(value)
    require(
        parts.scheme == "https" and parts.hostname and not parts.username
        and not parts.password and not parts.fragment and not parts.query
        and parts.port in (None, 443),
        "tasks require public HTTPS URLs without credentials, queries or fragments",
    )
    host = parts.hostname.rstrip(".").lower()
    require(
        "." in host and not host.endswith((".localhost", ".local", ".internal")),
        "tasks require a public hostname",
    )
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        require(re.fullmatch(r"[a-z0-9.-]+", host), "invalid public hostname")
    else:
        require(address.is_global, "private task addresses are not allowed")


def load_manifest(path):
    with Path(path).open("rb") as stream:
        raw = stream.read(256 * 1024 + 1)
    require(len(raw) <= 256 * 1024, "manifest exceeds 256 KiB")
    manifest = json.loads(raw)
    require(isinstance(manifest, dict) and manifest.get("schema_version") == 1,
            "unsupported manifest schema")
    tasks = manifest.get("tasks")
    require(isinstance(tasks, list) and 1 <= len(tasks) <= 50, "expected 1 to 50 tasks")
    gaps = manifest.get("diagnostic_gaps", [])
    require(isinstance(gaps, list) and len(gaps) <= 16, "invalid diagnostic gaps")
    for gap in gaps:
        require(isinstance(gap, dict) and set(gap) == {"id", "reason"}
                and isinstance(gap["id"], str) and IDENTIFIER.fullmatch(gap["id"])
                and isinstance(gap["reason"], str) and len(gap["reason"]) <= 512,
                "invalid diagnostic gap")
    ids = set()
    allowed = {
        "id", "mode", "url", "goal", "tool", "endpoint", "arguments", "select",
        "render_search", "deep", "allowed_api_hosts", "assertions", "contract",
    }
    for task in tasks:
        require(isinstance(task, dict) and set(task) <= allowed, "invalid task fields")
        name = task.get("id")
        require(isinstance(name, str) and IDENTIFIER.fullmatch(name) and name not in ids,
                "invalid or duplicate task ID")
        ids.add(name)
        require(task.get("mode") in ("profile", "fresh"), "invalid task mode")
        public_url(task.get("url"))
        require(isinstance(task.get("goal"), str) and 0 < len(task["goal"]) <= 256,
                "expected a bounded task goal")
        require(("tool" in task) != ("endpoint" in task), "select one tool or endpoint")
        if "tool" in task:
            require(isinstance(task["tool"], str) and IDENTIFIER.fullmatch(task["tool"])
                    and task["tool"] != "reify", "invalid tool selector")
        else:
            public_url(task["endpoint"])
            require(not urlsplit(task["endpoint"]).query, "endpoint selector excludes queries")
        arguments = task.get("arguments")
        require(isinstance(arguments, dict) and not any(k.startswith("_") for k in arguments),
                "expected ordinary named arguments")
        require(len(json.dumps(arguments)) <= 4096, "task arguments exceed 4 KiB")
        for flag in ("render_search", "deep"):
            require(type(task.get(flag, False)) is bool, "invalid discovery flag")
        for flag in ("select", "allowed_api_hosts"):
            values = task.get(flag, [])
            require(isinstance(values, list) and len(values) <= 16
                    and all(isinstance(v, str) and 0 < len(v) <= 128 for v in values),
                    "invalid bounded task options")
        for host in task.get("allowed_api_hosts", []):
            require(re.fullmatch(r"(?:\*\.)?[a-zA-Z0-9.-]+", host), "invalid API host rule")
            public_url("https://" + host.removeprefix("*.") + "/")
        for selector in task.get("select", []):
            require(re.fullmatch(r"[a-zA-Z0-9_.-]+", selector), "invalid field projection")
        checks = task.get("assertions")
        require(isinstance(checks, list) and 1 <= len(checks) <= 16, "expected task assertions")
        for check in checks:
            require(isinstance(check, dict), "invalid assertion")
            kind = check.get("kind")
            require(kind in ("json_equals", "json_nonempty", "json_min_length", "json_contains", "json_contains_any",
                             "text_contains", "links"), "unknown assertion kind")
            if kind == "json_contains_any":
                require(set(check) == {"kind", "paths", "value"}, "invalid containment assertion fields")
                paths = check.get("paths")
                require(isinstance(paths, list) and 1 <= len(paths) <= 16
                        and all(isinstance(path, str) and len(path) <= 256
                                and (path == "" or path.startswith("/"))
                                and re.fullmatch(r"(?:[^~]|~[01])*", path) for path in paths)
                        and len(set(paths)) == len(paths), "expected bounded unique JSON pointers")
            elif kind.startswith("json_"):
                require(isinstance(check.get("path"), str)
                        and (check["path"] == "" or check["path"].startswith("/"))
                        and len(check["path"]) <= 256, "expected JSON pointer")
            if kind in ("json_equals", "json_contains", "json_contains_any", "text_contains"):
                require("value" in check, "assertion value missing")
            if kind in ("text_contains", "json_contains", "json_contains_any"):
                require(isinstance(check["value"], str) and 0 < len(check["value"]) <= 256,
                        "expected bounded text assertion")
            if kind == "json_contains_any":
                require(bool(check["value"].strip()), "expected nonblank containment text")
            if kind in ("json_min_length", "links"):
                require(type(check.get("minimum")) is int and 1 <= check["minimum"] <= 100,
                        "expected a positive minimum")
            if kind == "links":
                public_url(check.get("prefix"))
            if "heading" in check:
                require(kind in ("text_contains", "links")
                        and isinstance(check["heading"], str)
                        and 0 < len(check["heading"]) <= 128, "invalid result heading")
    return manifest, hashlib.sha256(raw).hexdigest()


def select_tasks(manifest, names, mode):
    known = {task["id"] for task in manifest["tasks"]}
    require(not set(names) - known, "unknown task ID")
    selected = [task for task in manifest["tasks"]
                if (not names or task["id"] in names) and (mode is None or task["mode"] == mode)]
    require(selected, "no tasks selected")
    return selected, [task["id"] for task in manifest["tasks"] if task not in selected]


def isolated_environment(directory):
    environment = {
        key: value for key, value in os.environ.items()
        if not key.upper().startswith(("REIFY_", "OTEL_", "RUST_LOG"))
        and key.upper() not in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY")
    }
    environment.update({
        "NO_COLOR": "1", "RUST_LOG": "error", "XDG_CACHE_HOME": str(directory / "cache"),
        "XDG_DATA_HOME": str(directory / "data"),
        "REIFY_PROFILE_DIR": str(directory / "profiles"),
        "REIFY_PROFILE_TRUST": str(directory / "profiles/trust.json"),
    })
    return environment


@dataclass
class Capture:
    returncode: int
    stdout: bytes
    stderr: bytes
    reason: str | None
    evidence: dict


def capture(command, environment, directory, timeout, limit=MAX_OUTPUT):
    """Bound output and clean up the owned POSIX process group.

    Descendants that start another session or process group are outside this
    boundary. Windows cleanup is limited to the direct process.
    """
    buffers = {"stdout": bytearray(), "stderr": bytearray()}
    hashes = {name: hashlib.sha256() for name in buffers}
    counts = dict.fromkeys(buffers, 0)
    lock = threading.Lock()
    overflow = threading.Event()
    stop = threading.Event()
    started = time.monotonic()
    owned_group = os.name == "posix"
    try:
        process = subprocess.Popen(command, cwd=directory, env=environment,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   start_new_session=owned_group)
    except OSError:
        return Capture(-1, b"", b"", "process_unavailable", {})

    pipe_failure = threading.Event()

    def drain(name, pipe):
        try:
            # Cancel readers even if a descendant keeps a pipe open after Reify
            # exits. Nonblocking Windows pipes require Python 3.12 or later.
            os.set_blocking(pipe.fileno(), False)
            while not stop.is_set():
                try:
                    chunk = os.read(pipe.fileno(), 8192)
                except BlockingIOError:
                    stop.wait(0.02)
                    continue
                if not chunk:
                    break
                with lock:
                    counts[name] += len(chunk)
                    hashes[name].update(chunk)
                    remaining = max(0, limit - sum(map(len, buffers.values())))
                    buffers[name].extend(chunk[:remaining])
                    if len(chunk) > remaining:
                        overflow.set()
        except OSError:
            pipe_failure.set()
        finally:
            pipe.close()

    readers = [threading.Thread(target=drain, args=(name, getattr(process, name)),
                                name=f"reify-evaluation-{process.pid}-{name}", daemon=True)
               for name in buffers]
    for reader in readers:
        reader.start()
    reason = None
    try:
        while process.poll() is None or any(reader.is_alive() for reader in readers):
            remaining = timeout - (time.monotonic() - started)
            if remaining <= 0:
                reason = "process_deadline" if process.poll() is None else "inherited_pipe_deadline"
                break
            if pipe_failure.is_set():
                reason = "pipe_capture_unavailable"
                break
            if overflow.wait(min(remaining, 0.05)):
                reason = "output_limit"
                break
    finally:
        if process.poll() is None:
            # Reify handles Ctrl+C by canceling work and waiting for browser cleanup.
            try:
                if os.name == "nt":
                    process.terminate()
                else:
                    process.send_signal(signal.SIGINT)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=6)
            except subprocess.TimeoutExpired:
                pass
        if owned_group:
            # The session leader may already have exited while descendants still
            # hold its pipes. Only signal the group created for this invocation.
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + 1
            while True:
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
                stop.wait(min(remaining, 0.05))
        elif process.poll() is None:
            process.kill()
        process.wait(timeout=2)
        stop.set()
        for reader in readers:
            reader.join(timeout=1)
    if any(reader.is_alive() for reader in readers):
        reason = reason or "pipe_cleanup_incomplete"
    if pipe_failure.is_set():
        reason = reason or "pipe_capture_unavailable"
    if overflow.is_set():
        reason = "output_limit"
    with lock:
        evidence = {
            "exit_code": process.returncode,
            "elapsed_seconds": round(time.monotonic() - started, 3),
            **{name: {"bytes": counts[name], "sha256": hashes[name].hexdigest()}
               for name in buffers},
        }
        return Capture(process.returncode, bytes(buffers["stdout"]), bytes(buffers["stderr"]),
                       reason, evidence)


def blocked_reason(text):
    lower = text.lower()
    if "chromium" in lower and any(marker in lower for marker in (
        "not executable", "not found", "spawn chromium", "not installed", "no chromium",
    )):
        return "chromium_unavailable"
    if re.search(r"\bhttp(?: status)?[ :=]*(401|403)\b", lower):
        return "upstream_access_denied"
    if re.search(r"\bhttp(?: status)?[ :=]*429\b", lower):
        return "upstream_rate_limited"
    if "upstream authentication or browser verification is required" in lower:
        return "upstream_verification_required"
    if "deadline exceeded" in lower or "timed out" in lower:
        return "upstream_deadline"
    return None


def upstream_http_status(value):
    meta = value.get("_meta")
    if not isinstance(meta, dict):
        return None
    diagnostic = meta.get("reify/upstream")
    if not isinstance(diagnostic, dict):
        return None
    status = diagnostic.get("httpStatus")
    if type(status) is not int or not 100 <= status <= 599 or 200 <= status < 300:
        return None
    category = {
        401: "authentication", 403: "authentication", 429: "rate_limited",
        404: "not_found", 410: "not_found",
    }.get(status, "http_error")
    return status if diagnostic.get("category") == category else None


def decoded(captured):
    if captured.reason:
        return None, "BLOCKED", captured.reason
    try:
        value = json.loads(captured.stdout)
    except (ValueError, UnicodeError, RecursionError):
        reason = blocked_reason(captured.stderr.decode("utf-8", errors="replace"))
        return None, "BLOCKED" if reason else "FAIL", reason or "invalid_cli_json"
    if not isinstance(value, dict):
        return None, "FAIL", "invalid_mcp_result"
    if "isError" in value and type(value["isError"]) is not bool:
        return None, "FAIL", "invalid_mcp_result"
    if value.get("isError") is True or "error" in value or captured.returncode != 0:
        status = upstream_http_status(value)
        if status is not None:
            reason = {
                401: "upstream_access_denied", 403: "upstream_access_denied",
                429: "upstream_rate_limited",
            }.get(status)
        else:
            # Metadata is not legacy diagnostic text, including malformed values.
            legacy = {key: item for key, item in value.items() if key != "_meta"}
            reason = blocked_reason(json.dumps(legacy) + captured.stderr.decode("utf-8", errors="replace"))
        return value, "BLOCKED" if reason else "FAIL", reason or "tool_error"
    return value, None, None


def choose_tool(task, listing):
    tools = listing.get("tools")
    require(isinstance(tools, list), "invalid_catalog")
    matches = []
    for tool in tools:
        require(isinstance(tool, dict), "invalid_catalog")
        provenance = tool.get("_meta", {}).get("reify/provenance", {})
        if (task.get("tool") == tool.get("name") if "tool" in task else
                task["endpoint"] == provenance.get("sourceEndpoint")):
            matches.append(tool)
    require(len(matches) == 1, "expected_tool_missing_or_ambiguous")
    tool = matches[0]
    name = tool.get("name")
    require(isinstance(name, str) and IDENTIFIER.fullmatch(name), "invalid_tool_name")
    provenance = tool.get("_meta", {}).get("reify/provenance", {})
    tags = provenance.get("tags", [])
    require(isinstance(tags, list) and all(isinstance(tag, str) for tag in tags),
            "invalid_provenance")
    if task["mode"] == "profile":
        require("prewarmed" in tags, "profile_provenance_missing")
    else:
        require(not set(tags) & {"prewarmed", "community", "local_cache", "local_profile"},
                "fresh_provenance_mismatch")
    document = name in DOCUMENT_TOOLS and task.get("tool") == name
    if not document:
        require("get" in tags and not set(tags) & {"mutation", "post", "speculative_form"}
                and tool.get("_meta", {}).get("reify/isMutation") is False
                and tool.get("annotations", {}).get("readOnlyHint") is True,
                "operation_not_verified_read_only_get")
    return name, sorted(set(tags) & KNOWN_TAGS)


def json_pointer(value, pointer):
    for part in pointer.split("/")[1:]:
        part = part.replace("~1", "/").replace("~0", "~")
        if isinstance(value, dict):
            value = value[part]
        elif isinstance(value, list) and part.isdigit():
            value = value[int(part)]
        else:
            raise KeyError(part)
    return value


def markdown_section(text, heading):
    lines = []
    level = None
    for line in text.splitlines():
        match = re.fullmatch(r"(#{1,6})\s+(.+?)\s*", line)
        if match:
            if level is not None and len(match[1]) <= level:
                break
            if level is None and match[2].casefold() == heading.casefold():
                level = len(match[1])
        if level is not None:
            lines.append(line)
    return "\n".join(lines)


def assert_result(task, result):
    blocks = result.get("content", [])
    require(isinstance(blocks, list) and all(isinstance(block, dict) for block in blocks),
            "invalid_content")
    text = "\n".join(block["text"] for block in blocks
                     if block.get("type") == "text" and isinstance(block.get("text"), str))
    require(not text.startswith("Reify compacted "), "compacted_result")
    payload = result.get("structuredContent")
    if payload is None:
        json_blocks = []
        for block in blocks:
            if block.get("type") == "text" and isinstance(block.get("text"), str):
                candidate = block["text"].strip()
                if candidate.startswith(("{", "[")):
                    try:
                        json_blocks.append(json.loads(candidate))
                    except (ValueError, RecursionError):
                        pass
        payload = json_blocks[0] if len(json_blocks) == 1 else None
    checks = []
    for index, check in enumerate(task["assertions"]):
        kind = check["kind"]
        passed = False
        try:
            if kind == "json_contains_any":
                for pointer in check["paths"]:
                    try:
                        value = json_pointer(payload, pointer)
                    except (KeyError, IndexError, TypeError):
                        continue
                    if isinstance(value, str) and check["value"].casefold() in value.casefold():
                        passed = True
                        break
            elif kind.startswith("json_"):
                value = json_pointer(payload, check["path"])
                if kind == "json_equals":
                    passed = type(value) is type(check["value"]) and value == check["value"]
                elif kind == "json_nonempty":
                    passed = isinstance(value, str) and bool(value.strip())
                elif kind == "json_contains":
                    passed = isinstance(value, str) and check["value"].casefold() in value.casefold()
                else:
                    passed = isinstance(value, list) and len(value) >= check["minimum"]
            elif kind == "text_contains":
                scope = markdown_section(text, check["heading"]) if "heading" in check else text
                passed = check["value"].casefold() in scope.casefold()
            elif kind == "links":
                scope = markdown_section(text, check["heading"]) if "heading" in check else text
                links = set(re.findall(r"\]\((https://[^\s)]+)\)", scope))
                passed = sum(link.startswith(check["prefix"]) for link in links) >= check["minimum"]
        except (KeyError, IndexError, TypeError):
            pass
        checks.append({"index": index, "passed": passed})
    return checks


def command_for(binary, task, timeout, chromium, tool=None):
    command = [str(binary), "--color", "never", "--timeout", str(max(1, int(timeout) - 5))]
    if task["mode"] == "fresh":
        command.append("--fresh")
        if chromium:
            command.extend(["--chromium", str(chromium)])
    else:
        command.extend(["--chromium", "/missing/reify-evaluation-profile-browser"])
    for flag, option in (("deep", "--deep"), ("render_search", "--render-search")):
        if task.get(flag):
            command.append(option)
    for host in task.get("allowed_api_hosts", []):
        command.extend(["--allow-api-host", host])
    command.extend(["call", task["url"], "--goal", task["goal"]])
    if tool is None:
        command.append("--list")
    else:
        command.extend([tool, json.dumps(task["arguments"], separators=(",", ":"))])
        if task.get("select"):
            command.extend(["--select", ",".join(task["select"])])
    return command


def evaluate_task(binary, task, timeout, chromium=None):
    record = {"id": task["id"], "mode": task["mode"], "status": "FAIL", "phases": {}}
    with tempfile.TemporaryDirectory(prefix="reify-sites-") as temporary:
        directory = Path(temporary)
        for phase in ("listing", "execution"):
            # Reset private caches between the two independent CLI invocations.
            phase_dir = directory / phase
            phase_dir.mkdir(mode=0o700)
            phase_environment = isolated_environment(phase_dir)
            command = command_for(binary, task, timeout, chromium,
                                  record.get("tool") if phase == "execution" else None)
            captured = capture(command, phase_environment, phase_dir, timeout)
            record["phases"][phase] = captured.evidence
            result, status, reason = decoded(captured)
            if status:
                record.update(status=status, reason=reason)
                return record
            try:
                if phase == "listing":
                    record["tool"], record["provenance_tags"] = choose_tool(task, result)
                else:
                    record["assertions"] = assert_result(task, result)
                    record.update(status="PASS" if all(c["passed"] for c in record["assertions"])
                                  else "FAIL", reason="assertions_passed" if all(
                                      c["passed"] for c in record["assertions"]) else "assertion_failed")
            except (ValueError, TypeError, AttributeError) as error:
                fixed = str(error)
                record["reason"] = fixed if re.fullmatch(r"[a-z_]+", fixed) else "invalid_mcp_result"
                return record
    return record


def digest_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def source_identity():
    revision = subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True,
                              text=True, timeout=5, check=False)
    dirty = subprocess.run(["git", "status", "--porcelain", "--untracked-files=all"],
                           cwd=ROOT, capture_output=True, timeout=5, check=False)
    return {"revision": revision.stdout.strip() if revision.returncode == 0 else None,
            "dirty": bool(dirty.stdout) if dirty.returncode == 0 else None,
            "binary_source_match": "unverified; checkout revision is not binary build provenance"}


def totals(records, omitted, tasks):
    by_id = {task["id"]: task for task in tasks}
    return {
        mode: {"selected": sum(r["mode"] == mode for r in records),
               **{status.lower(): sum(r["mode"] == mode and r["status"] == status for r in records)
                  for status in ("PASS", "FAIL", "BLOCKED")},
               "omitted": sum(by_id[name]["mode"] == mode for name in omitted)}
        for mode in ("profile", "fresh")
    }


def markdown_report(report):
    lines = ["# Reify public-site task checks", "",
             f"Binary SHA-256: `{report['binary']['sha256']}`.", "",
             "One sample is one named task. Listing and execution use separate CLI processes.",
             "Each selected task runs once in manifest order. No hidden retries.",
             "Durations are diagnostics, not performance comparisons.", "",
             "| Mode | Selected | Passed | Failed | Blocked | Omitted |",
             "| --- | ---: | ---: | ---: | ---: | ---: |"]
    for mode, counts in report["totals"].items():
        lines.append(f"| {mode} | {counts['selected']} | {counts['pass']} | {counts['fail']} | "
                     f"{counts['blocked']} | {counts['omitted']} |")
    lines.extend(["", "| Task | Mode | Result | Reason |", "| --- | --- | --- | --- |"])
    for result in report["results"]:
        lines.append(f"| {result['id']} | {result['mode']} | {result['status']} | {result['reason']} |")
    lines.extend(["", "Omitted tasks: " + (", ".join(report["omitted"]) or "none") + ".", "",
                  "Raw upstream bodies and diagnostic output are not retained.",
                  "Checkout revision and binary digest identify separate artifacts.", ""])
    if report.get("diagnostic_gaps"):
        lines.extend(["Unscored diagnostic gaps:", ""])
        for gap in report["diagnostic_gaps"]:
            reason = gap["reason"].replace("\n", " ")
            lines.append(f"- {gap['id']}. {reason}")
        lines.append("")
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--list", action="store_true", help="validate and list tasks without executing")
    parser.add_argument("--task", action="append", default=[], help="select an ID; repeat as needed")
    parser.add_argument("--mode", choices=("profile", "fresh"))
    parser.add_argument("--allow-network", action="store_true", help="allow public-site task execution")
    parser.add_argument("--output-dir", type=Path, help="new directory for sanitized JSON and Markdown")
    parser.add_argument("--timeout", type=float, default=45, help="seconds per CLI process, 5 to 120")
    parser.add_argument("--chromium", type=Path, help="explicit Chromium executable for fresh tasks")
    args = parser.parse_args(argv)
    try:
        require(5 <= args.timeout <= 120, "timeout must be between 5 and 120 seconds")
        manifest, manifest_digest = load_manifest(args.manifest)
        selected, omitted = select_tasks(manifest, args.task, args.mode)
        if args.list:
            print(json.dumps({"selected": selected, "omitted": omitted,
                              "diagnostic_gaps": manifest.get("diagnostic_gaps", [])}, indent=2))
            return 0
        require(args.allow_network, "public-site execution requires --allow-network")
        require(args.output_dir is not None, "execution requires --output-dir")
        require(not args.output_dir.exists(), "output directory already exists")
        binary = args.binary.resolve(strict=True)
        require(binary.is_file() and os.access(binary, os.X_OK), "binary is not executable")
        binary_digest = digest_file(binary)
        with tempfile.TemporaryDirectory(prefix="reify-sites-version-") as temporary:
            directory = Path(temporary)
            version = capture([str(binary), "--version"], isolated_environment(directory),
                              directory, 5, limit=4096)
        require(not version.reason and version.returncode == 0
                and re.fullmatch(rb"reify [0-9]+\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9.-]+)?\s*",
                                 version.stdout), "could not verify Reify binary version")
        report = {"schema_version": 1, "timestamp": datetime.now(timezone.utc).isoformat(),
                  "source": source_identity(),
                  "binary": {"version": version.stdout.decode().strip(), "sha256": binary_digest},
                  "manifest_sha256": manifest_digest, "timeout_seconds_per_process": args.timeout,
                  "output_limit_bytes_per_process": MAX_OUTPUT,
                  "method": "one task per sample; list then call in separate isolated CLI processes; "
                            "manifest order; one attempt; no performance comparison",
                  "omitted": omitted, "diagnostic_gaps": manifest.get("diagnostic_gaps", []),
                  "results": []}
        args.output_dir.mkdir(mode=0o700, parents=True)
        for task in selected:
            result = evaluate_task(binary, task, args.timeout, args.chromium)
            report["results"].append(result)
            print(f"{result['status']} {task['id']} {result['reason']}", flush=True)
        require(digest_file(binary) == binary_digest, "binary changed during the evaluation")
        report["totals"] = totals(report["results"], omitted, manifest["tasks"])
        (args.output_dir / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        (args.output_dir / "report.md").write_text(markdown_report(report), encoding="utf-8")
        return 0 if all(result["status"] == "PASS" for result in report["results"]) else 1
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        # Only local validation errors are printed. Captured upstream output stays private.
        print(f"Evaluation could not run: {type(error).__name__}: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
