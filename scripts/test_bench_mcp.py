#!/usr/bin/env python3
"""Network-free contracts for the actual-MCP tooling, including hostile streams."""

from contextlib import contextmanager
import errno
import http.client
import io
import json
import os
from pathlib import Path
import selectors
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import bench_mcp as bench
import mcp_benchmark_fixture as fixture
import prepare_mcp_comparator as prep


def envelope(text="", error=False):
    return {"jsonrpc": "2.0", "id": 1,
            "result": {"content": [{"type": "text", "text": text}], "isError": error}}


def snapshot(rows, extra=""):
    text = extra + "\n- table [ref=e1]:\n  - row [ref=e2]:\n"
    for column in fixture.COLUMNS:
        text += "    - columnheader " + json.dumps(column) + " [ref=e3]\n"
    for row in rows:
        text += "  - row [ref=e4]:\n"
        for cell in row:
            text += "    - cell " + json.dumps(str(cell)) + " [ref=e5]\n"
    return text


def bare_fixture(workload):
    obj = fixture.Fixture.__new__(fixture.Fixture)
    obj.workload, obj.lock = workload, threading.Lock()
    obj.ledger, obj.violations = [], []
    obj.phase, obj.marker, obj.baseline = "discovery", "a" * 32, 0
    obj.origin = "http://127.0.0.1:12345"
    return obj


class TestCase(unittest.TestCase):
    def fails(self, kind, function, *args, **kwargs):
        with self.assertRaises(prep.Failure) as caught:
            function(*args, **kwargs)
        self.assertEqual(caught.exception.kind, kind)
        return caught.exception


class Contracts(TestCase):
    def test_six_records_independent_exact_subsets_and_zero(self):
        self.assertEqual(len(fixture.RECORDS), 6)
        self.assertEqual(fixture.RECORDS[2][-1], 0)
        for workload, ids in (("document", ["ALD-101", "ALD-202", "ALD-303"]),
                              ("search", ["ALD-101", "ALD-404", "ALD-505"]),
                              ("records", ["ALD-202", "ALD-606"])):
            answer = fixture.expected_answer(workload, "fresh")
            self.assertEqual([r[0] for r in answer["records"]], ids)
        obj = bare_fixture("search")
        first, baseline = obj.arm("cold")
        second, _ = obj.arm("warmup")
        self.assertNotEqual(first["generation"], second["generation"])
        self.assertRegex(first["generation"], r"^[a-f0-9]{32}$")
        self.assertEqual(baseline, 0)

    def test_fixture_uses_frozen_get_form_html_shell_script_and_openapi(self):
        obj = bare_fixture("search")
        self.assertIn(b'method="get" action="/search/results"', obj.render("/search")[2])
        self.assertIn(b'aria-busy="true"', obj.render("/search/results?q=kitchen")[2])
        self.assertIn("},100)", fixture.SEARCH_SCRIPT)
        html = obj.render("/search/data?q=KiTcHeN")[2].decode()
        for row in fixture.RECORDS:
            self.assertEqual(row[0] in html, row[2] == "Kitchen")
        self.assertIsNone(obj.render("/unexpected"))
        self.assertIsNone(obj.render("/search/data?q=kitchen&q=all"))
        obj = bare_fixture("records")
        payload = json.loads(obj.render("/api/records?category=Stationery")[2])
        self.assertEqual(payload["records"], [dict(zip(fixture.COLUMNS, fixture.RECORDS[i])) for i in (1, 5)])
        schema = fixture.openapi()["paths"]["/api/records"]["get"]
        self.assertEqual(schema["parameters"][0]["schema"], {"type": "string"})
        self.assertEqual(set(schema["responses"]["200"]["content"]["application/json"]["schema"]["required"]),
                         {"category", "generation", "records"})

    def test_pending_is_only_execution_busy_and_never_contains_answer(self):
        obj = bare_fixture("pending-search")
        self.assertIn(b"Search complete", obj.render("/search/data?q=inventory")[2])
        obj.arm("negative")
        body = obj.render("/search/data?q=kitchen")[2].decode()
        self.assertIn("Searching inventory", body)
        self.assertNotIn("Search complete", body)
        self.assertNotIn(obj.marker, body)
        self.assertFalse(any(row[0] in body for row in fixture.RECORDS))

    def test_fixture_refuses_and_records_credential_names_without_values(self):
        from email.message import Message
        obj = bare_fixture("document")
        handler = obj.handler().__new__(obj.handler())
        handler.command, handler.path = "POST", "/document"
        handler.headers = Message()
        handler.headers["Host"] = "unrelated.example"
        handler.headers["Cookie"] = "must-never-be-retained"
        handler.wfile = io.BytesIO()
        handler.send_response = lambda _: None
        handler.send_header = lambda *_: None
        handler.end_headers = lambda: None
        handler.do_GET()
        self.assertEqual(obj.ledger[0]["status"], 403)
        self.assertEqual(obj.ledger[0]["forbidden_header_names"], ["cookie"])
        self.assertNotIn("must-never-be-retained", json.dumps(obj.ledger))
        self.assertIn("mutation", obj.ledger[0]["violations"])

    def test_multiline_escaped_snapshot_grammar_and_exact_oracle(self):
        rows = [list(r) for r in fixture.RECORDS[:3]]
        text = snapshot(rows, '- heading "Alder Supply information" [level=1] [ref=e90]\n' +
                        "\n".join('- paragraph [ref=e91]: ' + fact for fact in fixture.FACTS) +
                        '\n- paragraph [ref=e92]: "Generation: fresh"')
        self.assertEqual(bench.snapshot_rows(text), rows)
        self.assertTrue(bench.check_answer("document", envelope(), text,
                        fixture.expected_answer("document", "fresh"), "playwright")["complete"])
        changed = [list(r) for r in rows]
        changed[0][1] = 'Escaped "mug" \\ café'
        self.assertEqual(bench.snapshot_rows(snapshot(changed)), changed)
        for wrong in (rows[:2], rows + [rows[0]], [list(r) for r in fixture.RECORDS]):
            self.fails("oracle_mismatch", bench.check_answer, "document", envelope(),
                       snapshot(wrong, text.split("- table")[0]), fixture.expected_answer("document", "fresh"), "playwright")
        wrong = [list(r) for r in rows]
        wrong[0][3] = "USD 18.5"
        self.fails("oracle_mismatch", bench.check_answer, "document", envelope(),
                   snapshot(wrong, text.split("- table")[0]), fixture.expected_answer("document", "fresh"), "playwright")
        self.fails("protocol_error", bench.normalize_rows, [["id", "item", "category", "USD 1.00", "00"]])
        self.fails("protocol_error", bench.snapshot_rows, '- cell "unattached"')
        self.fails("freshness_failure", bench.check_answer, "document", envelope(),
                   text.replace("fresh", "stale"), fixture.expected_answer("document", "fresh"), "playwright")

    def test_structured_records_preserve_full_fields_and_exclusions(self):
        data = {"category": "Stationery", "generation": "fresh",
                "records": [dict(zip(fixture.COLUMNS, fixture.RECORDS[i])) for i in (1, 5)]}
        response = envelope()
        response["result"]["structuredContent"] = data
        answer = fixture.expected_answer("records", "fresh")
        self.assertTrue(bench.check_answer("records", response, None, answer, "reify")["complete"])
        data["records"][0]["Stock"] = False
        self.fails("protocol_error", bench.check_answer, "records", response, None, answer, "reify")
        data["records"][0]["Stock"] = 15
        data["records"].append(dict(zip(fixture.COLUMNS, fixture.RECORDS[0])))
        self.fails("oracle_mismatch", bench.check_answer, "records", response, None, answer, "reify")

    def test_phase_request_deltas_do_not_accept_discovery_or_wrong_route(self):
        marker = "fresh"
        def record(target, generation=marker):
            return {"target": target, "generation": generation, "violations": [], "status": 200}
        self.assertFalse(fixture.check_requests("document", "reify", [], marker)["fresh_work"])
        self.assertFalse(fixture.check_requests("document", "reify", [record("/document", "discovery")], marker)["fresh_work"])
        requests = [record(p) for p in ("/search/results?q=kitchen", "/search.js", "/search/data?q=kitchen")]
        self.assertTrue(fixture.check_requests("search", "playwright", requests, marker)["fresh_work"])
        self.assertFalse(fixture.check_requests("search", "playwright", requests[:-1], marker)["fresh_work"])
        self.assertFalse(fixture.check_requests("records", "reify", [record("/records?category=Stationery")], marker)["fresh_work"])

    def test_negative_requires_execution_and_product_outcome(self):
        obj = bare_fixture("pending-search")
        oracle, baseline = obj.arm("negative")
        for target in ("/search/results?q=kitchen", "/search.js", "/search/data?q=kitchen"):
            obj.ledger.append({"target": target, "generation": oracle["generation"], "violations": [],
                               "status": 200, "body_sha256": prep.digest(obj.render(target)[2])})
        report = {"side": "playwright"}
        self.assertTrue(bench.negative_outcome(report, obj, object(), envelope("Wait for Search complete timed out", error=True), None, baseline,
                                             oracle, prep.Failure("product_error", "timeout")))
        self.assertTrue(report["negative"]["execution_exercised"])
        self.assertFalse(bench.negative_outcome(report, obj, object(), None, None, baseline,
                                              oracle, prep.Failure("harness_deadline", "driver expired")))
        self.assertFalse(bench.negative_outcome(report, obj, None, None, None, len(obj.ledger), oracle,
                                              prep.Failure("product_error", "discovery rejection")))
        obj.violations.append({"phase": "discovery", "reasons": ["unexpected_route"]})
        self.fails("client_policy_violation", bench.negative_outcome, report, obj, object(),
                   envelope("still pending"), None, baseline, oracle)
        obj.violations.clear()
        self.fails("oracle_mismatch", bench.negative_outcome, report, obj, object(),
                   envelope("Search complete"), None, baseline, oracle)

    def test_json_bounds_before_parse_duplicate_keys_and_batches(self):
        self.assertEqual(prep.json_load(b'{"text":"[\\\"\\\"]","values":[1,true,null]}')["values"], [1, True, None])
        for data in (b"[" * 33 + b"0" + b"]" * 33,
                     ("[" + ",".join("0" for _ in range(4097)) + "]").encode(),
                     b" " * (4 * prep.MIB + 1)):
            self.fails("resource_limit", prep.json_load, data)
        self.fails("protocol_error", prep.json_load, b'{"id":1,"id":2}')
        self.fails("protocol_error", prep.json_load, b'{"truncated":')
        self.fails("protocol_error", prep.json_load, b'{"bad":NaN}')

    def test_no_follow_regular_artifacts_inventory_and_bounded_traversal(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            transport = SimpleNamespace(task_end=time.monotonic() + 5, trial_end=time.monotonic() + 5,
                                        phase="cold", events=[])
            artifacts = bench.Artifacts(root, transport)
            path = root / "page.yml"
            path.write_text("complete snapshot")
            self.assertEqual(artifacts.read(str(path)), "complete snapshot")
            self.assertTrue(artifacts.inventory()["page.yml"]["consumed"])
            (root / "symlink").symlink_to(path)
            with self.assertRaises(OSError):
                artifacts.read(str(root / "symlink"))
            self.fails("client_policy_violation", artifacts.inventory)
            (root / "symlink").unlink()
            os.mkfifo(root / "fifo")
            start = time.monotonic()
            self.fails("client_policy_violation", artifacts.read, str(root / "fifo"))
            self.assertLess(time.monotonic() - start, 0.5)
            (root / "fifo").unlink()
            for link in (str(root / "../escape"), str(root / "%2e%2e/escape"), "/etc/passwd", "https://example.com/page"):
                self.fails("client_policy_violation", artifacts.read, link)
            for i in range(128):
                (root / str(i)).touch()
            self.fails("resource_limit", artifacts.inventory)
        with tempfile.TemporaryDirectory() as temporary:
            deep = Path(temporary)
            for _ in range(8):
                deep /= "nested"
                deep.mkdir()
            (deep / "too-deep.txt").write_text("ninth path component")
            self.fails("resource_limit", prep.tree, temporary, 128, 8, 32 * prep.MIB)
            self.fails("resource_limit", bench.guard_output, temporary)

    def test_complete_inline_precedes_link_and_necessary_link_is_read(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            transport = SimpleNamespace(task_end=time.monotonic() + 5, trial_end=time.monotonic() + 5,
                                        phase="setup", events=[])
            artifacts = bench.Artifacts(root, transport)
            text = '- textbox "Search inventory" [ref=e12]'
            (root / "snapshot.yml").write_text(text)
            result = envelope("### Snapshot\n- [Snapshot](" + str(root / "snapshot.yml") + ")")
            self.assertEqual(artifacts.consume(result)[1], text)
            self.assertEqual(len(transport.events), 1)
            result = envelope("```yaml\n" + text + "\n```\n[Snapshot](/must/not/read)")
            self.assertEqual(artifacts.consume(result)[1], text)
            self.assertEqual(len(transport.events), 1)
            result["result"]["content"].append({"type": "image", "data": "unexpected"})
            self.fails("protocol_error", artifacts.consume, result)

    def test_tree_accounts_opened_bytes_after_enumeration(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ("first", "second"):
                (root / name).write_bytes(b"x")
            original = prep.read_regular
            def grow_before_open(path, cap):
                Path(path).write_bytes(b"xxxx")
                return original(path, cap)
            with patch.object(prep, "read_regular", side_effect=grow_before_open):
                self.fails("resource_limit", prep.tree, root, max_bytes=5)

    def test_process_guard_failure_does_not_block_owned_teardown(self):
        own = os.getpid()
        records = {pid: {"pid": pid, "ppid": own, "start_ticks": pid + 1,
                         "state": "S", "comm": "owned"} for pid in range(own, own + 65)}
        owner = bench.Owner()
        with patch.object(bench, "census", return_value=records):
            self.fails("resource_limit", owner.observe, True)
            owner.enforce = False
            with patch.object(bench.os, "pidfd_open", side_effect=lambda pid: pid), \
                    patch.object(bench.os, "close"), patch.object(bench.signal, "pidfd_send_signal") as send:
                owner.signal_owned(signal.SIGKILL)
            self.assertEqual({call.args[0] for call in send.call_args_list}, set(records) - {own})

    def test_post_oracle_deadline_and_spawn_failure_remain_failed_attempts(self):
        class Transport:
            def __init__(self, *args):
                self.trial_end = args[2]
                self.events, self.protocol = [], []
                self.streams, self.alive = {"stdout": bytearray(), "stderr": bytearray()}, True
            def initialize(self):
                return {}
        class Adapter:
            def __init__(self, *args):
                pass
            def setup(self):
                pass
            def solve(self):
                return envelope(), None
        for failure in ("deadline", "spawn"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                obj, clock = bare_fixture("document"), [100.0]
                process = SimpleNamespace(pid=123, poll=lambda: None)
                spec = {"root": str(root), "side": "playwright", "mode": "validate", "block": 0,
                        "workload": "document", "warm_calls": 1, "setup_root": "/setup",
                        "setup": {"node": {"path": "/node"}}, "reify": "/reify",
                        "chromium": "/chromium", "tokenizer": "/tokenizer"}
                def expire(*args):
                    clock[0] = 1000.0
                    return {"authority_ok": True, "fresh_work": True}
                with patch.object(bench, "namespace_setup", return_value={}), \
                        patch.object(bench, "Fixture", return_value=obj), \
                        patch.object(bench.subprocess, "Popen", side_effect=OSError() if failure == "spawn" else None,
                                     return_value=process), \
                        patch.object(bench, "Transport", Transport), patch.object(bench, "Playwright", Adapter), \
                        patch.object(bench, "census", return_value={123: {"start_ticks": 1}}), \
                        patch.object(bench, "close_trial", return_value={"normal_cleanup": True}), \
                        patch.object(bench, "account_context", return_value={}), \
                        patch.object(bench, "check_answer", return_value={"complete": True}), \
                        patch.object(bench, "check_requests", side_effect=expire), \
                        patch.object(bench.time, "monotonic", side_effect=lambda: clock[0]):
                    self.assertEqual(bench.run_worker(spec), 1)
                report = json.loads((root / "report.json").read_bytes())
                self.assertEqual([c["outcome"] for c in report["calls"]], ["failed", "not_run", "not_run"])
                if failure == "deadline":
                    self.assertEqual(report["calls"][0]["failure"]["failure_class"], "harness_deadline")

    def test_capability_sanitization_covers_nested_embedded_diagnostics_and_keys(self):
        safe = bench.Sanitizer([("/owned/root", "<TRIAL>"), ("http://127.0.0.1:123", "http://<FIXTURE>")])
        secret = 'generated-capability-"\\é'
        safe.bootstrap({"result": {"structuredContent": {"mount": secret}}})
        raw = {"nested": [{"mount": secret}], "embedded": json.dumps({"mount": secret}),
               "error": "failed at " + secret + " /owned/root http://127.0.0.1:123", secret: {secret: secret}}
        sanitized = safe.clean(raw)
        self.assertNotIn(secret, json.dumps(sanitized, ensure_ascii=False))
        self.assertNotIn(secret, json.dumps(safe.locations, ensure_ascii=False))
        self.assertIn("<MOUNT_1>", str(sanitized))
        self.assertIn("<TRIAL>", str(sanitized))
        self.fails("protocol_error", safe.bootstrap, {"result": {"structuredContent": {"mount": 42}}})
        self.assertEqual(safe.clean(raw)["quarantined"], True)

    def test_context_keeps_repetitions_structured_output_warmup_and_full_session_encoding(self):
        with tempfile.TemporaryDirectory() as temporary:
            safe = bench.Sanitizer()
            safe.bootstrap({"result": {"structuredContent": {"mount": "sensitive-cap"}}})
            response = envelope("text")
            response["result"]["structuredContent"] = {"repeated": "text", "mount": "sensitive-cap"}
            events = [{"phase": phase, "kind": "rpc", "request": {"method": "tools/call"}, "response": response}
                      for phase in ("setup", "cold", "warmup", "warm-00")]
            seen = []
            def fake_tokenize(binary, data, deadline):
                seen.append(data)
                return {"tokens": len(data), "utf8_bytes": len(data), "sha256": prep.digest(data)}
            with patch.object(bench, "tokenize", fake_tokenize):
                result = bench.account_context(SimpleNamespace(events=events), safe, "unused", Path(temporary), time.monotonic() + 5)
            self.assertEqual(len(seen), 10)
            retained = (Path(temporary) / "context-session.json").read_bytes()
            self.assertNotIn(b"sensitive-cap", retained)
            self.assertEqual(len(json.loads(retained)["events"]), 4)
            self.assertIn(b"structuredContent", retained)
            self.assertEqual(result["records"][-1]["sanitized_reproducible"]["tokens"], len(retained))
            self.assertEqual(seen[-2], prep.canonical({"schema_version": 1, "events": events}))
            self.assertTrue(result["warmup_in_session"])

    def test_fixed_action_policy_uses_returned_target_and_one_public_wait(self):
        catalog = {name: {"inputSchema": {"type": "object", "properties": props, "required": required}}
                   for name, props, required in (
                       ("browser_navigate", {"url": {"type": "string"}}, ["url"]),
                       ("browser_type", {"target": {"type": "string"}, "text": {"type": "string"}, "submit": {"type": "boolean"}}, ["target", "text"]),
                       ("browser_wait_for", {"text": {"type": "string"}}, []),
                       ("browser_snapshot", {}, []), ("browser_close", {}, []))}
        catalog["browser_run_code_unsafe"] = {}
        obj = bench.Playwright(SimpleNamespace(), catalog, None, bare_fixture("search"))
        obj.snapshot = '- textbox "Search inventory" [active] [ref=f1e27]: kitchen'
        self.assertEqual(obj.control(), "f1e27")
        self.fails("client_policy_violation", obj.call, "browser_run_code_unsafe", {"code": "arbitrary"})
        self.fails("client_policy_violation", obj.call, "browser_type", {"ref": "e27", "text": "kitchen"})
        self.fails("client_policy_violation", obj.call, "browser_type", {"target": "e99", "text": "kitchen", "submit": True})
        self.fails("client_policy_violation", obj.call, "browser_wait_for", {"text": "Search complete", "textGone": "busy"})
        calls = []
        def call(name, args, seconds=20):
            calls.append((name, args))
            return (envelope("Search complete"), "Search complete") if name == "browser_wait_for" else (envelope("Searching inventory"), "Searching inventory")
        obj.call = call
        obj.solve()
        self.assertEqual(calls, [("browser_type", {"target": "f1e27", "text": "kitchen", "submit": True}),
                                 ("browser_wait_for", {"text": "Search complete"})])
        obj.snapshot += '\n- textbox "Search inventory" [ref=e28]'
        self.fails("client_policy_violation", obj.control)

    def test_five_block_order_counts_and_decision_missing_pairs(self):
        order = [bench.block_order(i) for i in range(5)]
        self.assertEqual([p[0] for p in order[0][::2]], ["document", "search", "records", "pending-search"])
        self.assertEqual([p[0] for p in order[1][::2]], ["search", "records", "document", "pending-search"])
        self.assertEqual(order[0][-2:], [("pending-search", "reify"), ("pending-search", "playwright")])
        result = bench.summarize([], "measure")
        self.assertEqual(result["document"]["reify"]["counts"]["warm"]["not_run"], 50)
        self.assertEqual(result["pending-search"]["reify"]["counts"]["negative"]["planned"], 5)
        self.assertFalse(result["document"]["decision"]["recommend_reify"])
        self.assertEqual(bench.stats([1, 3, 2, 4])["median"], 2.5)
        self.assertEqual(bench.stats([1, 3, 2, 4])["p95_nearest_rank"], 4)
        self.fails("setup_error", bench.validate_manifest, {"schema_version": 1, "contract": {},
                   "validation": {"accepted": True, "outcomes": []}}, {})

    def test_reify_selects_actual_openapi_provenance_and_ordinary_dispatch(self):
        obj = bare_fixture("records")
        selected = {"name": "a_returned_name", "inputSchema": {"type": "object",
                    "properties": {"category": {"type": "string"}}, "required": ["category"]},
                    "outputSchema": {"type": "object"}, "annotations": {"readOnlyHint": True},
                    "_meta": {"reify/isMutation": False, "reify/provenance": {
                        "tags": ["openapi", "get"], "sourceEndpoint": obj.origin + "/api/records"}}}
        builtin = {"reify": {"inputSchema": {"type": "object", "properties": {
            "url": {"type": "string"}, "goal": {"type": "string"}, "fresh": {"type": "boolean"}}, "required": ["url"]}},
            "reify_call": {"inputSchema": {"type": "object", "properties": {"mount": {"type": "string"},
                "tool": {"type": "string"}, "arguments": {"type": "object"}}, "required": ["mount", "tool"]}}}
        response = envelope()
        response["result"]["structuredContent"] = {"mount": "capability", "tools": [selected]}
        calls = []
        def request(method, params):
            calls.append((method, params))
            return response if params["name"] == "reify" else envelope("complete")
        adapter = bench.Reify(SimpleNamespace(request=request), builtin, bench.Sanitizer(), obj)
        adapter.setup()
        adapter.solve()
        self.assertEqual(calls[0][1]["arguments"], {"url": obj.origin + "/records", "goal": "filter inventory by category", "fresh": True})
        self.assertEqual(calls[1], ("tools/call", {"name": "reify_call", "arguments": {
            "mount": "capability", "tool": "a_returned_name", "arguments": {"category": "Stationery"}}}))
        selected["_meta"]["reify/provenance"]["tags"] = ["observed", "get"]
        self.fails("client_policy_violation", adapter.setup)
        selected["_meta"]["reify/provenance"]["tags"] = ["openapi", "post", "mutation"]
        self.fails("client_policy_violation", adapter.setup)
        selected["_meta"]["reify/provenance"]["tags"] = ["openapi", "get"]
        response["result"]["structuredContent"]["tools"].append(selected)
        self.fails("client_policy_violation", adapter.setup)

    def test_public_count_is_exact_and_profile_counters_have_declared_boundaries(self):
        oracle = fixture.expected_answer("search", "fresh")
        extra = '\n'.join('- paragraph [ref=e90]: ' + json.dumps(value) for value in
                          ("Search complete", "Query: kitchen", "Count: 30", "Generation: fresh"))
        self.fails("incomplete_answer", bench.check_answer, "search", envelope(),
                   snapshot(oracle["records"], extra), oracle, "playwright")
        samples = [{"processes": [{"pid": 2, "start_ticks": 1, "role": "product", "cpu_ticks": tick,
                    "rss_bytes": 100, "pss_bytes": 80, "io": None}]} for tick in (3, 8)]
        with patch.object(bench, "network_bytes", return_value=None):
            result = bench.profile_summary(SimpleNamespace(samples=samples), None, None)
        self.assertEqual(result["roles"]["product"]["observed_cpu_seconds"], 8 / os.sysconf("SC_CLK_TCK"))
        self.assertEqual(result["sampled_aggregate_rss_peak_bytes"], 100)
        self.assertFalse(result["namespace_network_supported"])


class Streams(TestCase):
    def transport(self, script, timeout=0.5):
        proc = subprocess.Popen([sys.executable, "-c", script], stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        owner = bench.Owner(namespace=False)
        owner.proc = proc
        transport = bench.Transport(proc, owner, time.monotonic() + timeout)
        self.addCleanup(self.finish, transport)
        return transport

    @staticmethod
    def finish(transport):
        if transport.proc.poll() is None:
            transport.proc.kill()
        transport.proc.wait(timeout=2)
        transport.selector.close()
        for stream in (transport.proc.stdin, transport.proc.stdout, transport.proc.stderr):
            stream.close()

    def test_correlation_unknown_duplicate_batch_and_server_request(self):
        cases = [('[{"jsonrpc":"2.0","id":1,"result":{}}]',),
                 ('{"jsonrpc":"2.0","id":2,"result":{}}',),
                 ('{"jsonrpc":"2.0","id":true,"result":{}}',),
                 ('{"jsonrpc":"2.0","id":1,"method":"ping"}',),
                 ('{"jsonrpc":"2.0","id":1,"result":{}}', '{"jsonrpc":"2.0","id":1,"result":{}}')]
        for lines in cases:
            data = "\n".join(lines) + "\n"
            transport = self.transport("import sys; sys.stdin.readline(); sys.stdout.write(" + repr(data) + "); sys.stdout.flush()")
            self.fails("protocol_error", transport.request, "tools/list", {})

    def test_notification_flood_and_partial_oversized_output(self):
        data = '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}\n'
        transport = self.transport("import sys; sys.stdin.readline(); sys.stdout.write(" + repr(data) + "*129); sys.stdout.flush()")
        self.fails("resource_limit", transport.request, "tools/list", {})
        transport = self.transport("import sys; sys.stdin.readline(); sys.stdout.write('{'); sys.stdout.flush()")
        self.fails("protocol_error", transport.request, "tools/list", {})
        transport = self.transport("import sys; sys.stdin.readline(); sys.stdout.write('x'*(4*1024*1024+1));sys.stdout.flush()", 3)
        self.fails("resource_limit", transport.request, "tools/list", {})

    def test_blocked_stdin_obeys_deadline_and_drains_stderr(self):
        transport = self.transport("import sys,selectors;sys.stderr.write('diagnostic'*20000);sys.stderr.flush();selectors.DefaultSelector().select(5)", 0.3)
        start = time.monotonic()
        self.fails("harness_deadline", transport.request, "tools/call", {"payload": "x" * (2 * prep.MIB)})
        self.assertLess(time.monotonic() - start, 1.5)
        self.assertGreater(len(transport.streams["stderr"]), 100000)

    def test_bounded_helper_retains_identity_exit_and_partial_failure_accounting(self):
        record = prep.run_bounded([sys.executable, "-c",
            "import sys,selectors;print('safe partial',flush=True);selectors.DefaultSelector().select(5)"],
            None, {"PATH": "/usr/bin:/bin"}, time.monotonic() + 0.2)
        self.assertEqual(record["failure_class"], "harness_deadline")
        self.assertEqual(record["exit_code"], -signal.SIGKILL)
        self.assertTrue(record["exit_confirmed"])
        self.assertFalse(record["streams_complete"])
        self.assertGreater(record["start_ticks"], 0)
        self.assertIn("safe partial", record["stdout"])
        record = prep.run_bounded([sys.executable, "-c", "print('x'*1000)"],
            None, {"PATH": "/usr/bin:/bin"}, time.monotonic() + 2, cap=16)
        self.assertEqual(record["failure_class"], "resource_limit")
        self.assertTrue(record["exit_confirmed"])


class RecoveryContracts(TestCase):
    def worker_pacing(self, mode, warm_calls=1, fixture_cleanup=None, side="playwright"):
        actual_pump = bench.Transport.pump
        clock, dispatched, armed, injected = [100.0], [], [], []
        class Transport:
            def __init__(self, proc, owner, trial_end, *args):
                self.trial_end, self.owner = trial_end, SimpleNamespace(profile=False, observe=lambda: None)
                self.events, self.protocol, self.outstanding = [], [], None
                self.streams, self.alive = {"stdout": bytearray(), "stderr": bytearray()}, True
                self.endpoint = "http://127.0.0.1:12346/mcp"
                self.output_root = None
                def select(timeout):
                    clock[0] += timeout
                    return []
                self.selector = SimpleNamespace(select=select)
            def initialize(self):
                return {}
            def pump(self, deadline, extra=None, **kwargs):
                if not injected:
                    injected.append(deadline)
                    clock[0] = self.trial_end if mode == "trial" else clock[0] + 0.101
                    if mode == "stream":
                        self.owner.observe = lambda: (_ for _ in ()).throw(prep.Failure("resource_limit", "stream guard"))
                        clock[0] -= 0.101
                return actual_pump(self, deadline, extra, **kwargs)
        class Adapter:
            def __init__(self, transport, *args):
                self.transport = transport
            def setup(self):
                pass
            def solve(self):
                dispatched.append(self.transport.phase)
                return envelope(), None
        class ReifyAdapter(Adapter):
            def __init__(self, transport, catalog, sanitizer, obj):
                super().__init__(transport)
                self.sanitizer, self.tool = sanitizer, {"name": "test_read_only"}
            def setup(self):
                self.sanitizer.bootstrap({"result": {"structuredContent": {"mount": "test-policy-capability"}}})
        with tempfile.TemporaryDirectory() as temporary:
            obj = bare_fixture("document")
            original_arm = obj.arm
            def arm(phase):
                if mode == "arm" and phase == "warm-00":
                    raise prep.Failure("protocol_error", "arming failed before dispatch")
                armed.append(phase)
                return original_arm(phase)
            obj.arm = arm
            def requests(*args):
                if mode == "finished_task" and armed[-1] == "warmup":
                    clock[0] = 144.999
                return {"authority_ok": True, "fresh_work": True}
            spec = {"root": temporary, "side": side, "mode": "validate", "block": 0,
                    "workload": "document", "warm_calls": warm_calls, "setup_root": "/setup",
                    "setup": {"node": {"path": "/node"}}, "reify": "/reify",
                    "chromium": "/chromium", "tokenizer": "/tokenizer"}
            with patch.object(bench, "namespace_setup", return_value={}), \
                    patch.object(bench, "Fixture", return_value=obj), \
                    patch.object(bench.subprocess, "Popen", return_value=SimpleNamespace(pid=123, poll=lambda: None)), \
                    patch.object(bench, "Transport", Transport), patch.object(bench, "Playwright", Adapter), \
                    patch.object(bench, "Reify", ReifyAdapter), \
                    patch.object(bench, "census", return_value={123: {"start_ticks": 1}}), \
                    patch.object(bench, "close_trial", return_value={"normal_cleanup": True,
                        **({"fixture": fixture_cleanup} if fixture_cleanup is not None else {})}), \
                    patch.object(bench, "account_context", return_value={}), \
                    patch.object(bench, "check_answer", return_value={"complete": True}), \
                    patch.object(bench, "check_requests", side_effect=requests), \
                    patch.object(bench.time, "monotonic", side_effect=lambda: clock[0]), \
                    patch.object(bench.time, "monotonic_ns", side_effect=lambda: int(clock[0] * 1_000_000_000)):
                code = bench.run_worker(spec)
            return code, json.loads((Path(temporary) / "report.json").read_bytes()), dispatched, armed

    def test_worker_requests_enabled_sandbox_without_inheriting_host_opt_out(self):
        for side in ("reify", "playwright"):
            with self.subTest(side=side), patch.dict(os.environ, {"REIFY_CHROMIUM_SANDBOX": "disabled"}):
                code, report, dispatched, _ = self.worker_pacing("normal", side=side)
                self.assertEqual(code, 0)
                self.assertEqual(report["schema_version"], 1)
                self.assertEqual(report["method_version"], 2)
                self.assertEqual(dispatched, ["cold", "warmup", "warm-00"])
                self.assertNotIn("REIFY_CHROMIUM_SANDBOX", report["launch"]["env"])
                if side == "reify":
                    argv = report["launch"]["argv"]
                    self.assertEqual(argv.count("--chromium-sandbox"), 1)
                    self.assertEqual(argv[argv.index("--chromium-sandbox") + 1], "enabled")
                    self.assertEqual(report["overrides"]["chromium_sandbox_requested"], "enabled")
                    self.assertEqual(report["overrides"]["chromium_sandbox_attestation"], "unverified")
                else:
                    self.assertIs(report["overrides"]["browser"]["launchOptions"]["chromiumSandbox"], True)

    def test_frozen_contract_records_requested_policy_and_rejects_prior_launch_claim(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "setup.json").write_text("{}")
            for name in ("reify", "chromium", "tokenizer"):
                (root / name).write_bytes(name.encode())
            args = SimpleNamespace(comparator_setup=root, **{name: root / name for name in
                                   ("reify", "chromium", "tokenizer")})
            with patch.object(bench, "source_identity", return_value={"head": "current-policy"}):
                contract = bench.frozen_contract(args, {})
            self.assertEqual(contract["schema_version"], 1)
            self.assertEqual(contract["method_version"], 2)
            self.assertEqual(contract["reify_launch"]["chromium_sandbox_requested"], "enabled")
            self.assertEqual(contract["reify_launch"]["chromium_sandbox_attestation"], "unverified")
            self.assertIs(contract["comparator_overrides"]["browser"]["launchOptions"]["chromiumSandbox"], True)
            self.assertEqual(contract["fixture"]["connection_policy"], fixture.CONNECTION_POLICY)
            outcomes = [{"side": side, "workload": workload, "status": "passed",
                         "execution_exercised": True, "expected_refusal": True}
                        for side in ("reify", "playwright") for workload in fixture.WORKLOADS]
            manifest = {"schema_version": 1, "contract": contract,
                        "validation": {"accepted": True, "outcomes": outcomes}}
            bench.validate_manifest(manifest, contract)
            prior_contract = json.loads(prep.canonical(contract))
            prior_contract["reify_launch"].pop("chromium_sandbox_requested")
            prior_contract["reify_launch"].pop("chromium_sandbox_attestation")
            prior_contract["reify_launch"]["sandbox"] = "existing no-sandbox policy"
            manifest["contract"] = prior_contract
            self.fails("setup_error", bench.validate_manifest, manifest, contract)

    def test_pacing_scheduling_expiry_is_normal_on_actual_worker_path(self):
        for mode in ("normal", "finished_task"):
            with self.subTest(mode=mode):
                code, report, dispatched, armed = self.worker_pacing(mode)
                self.assertEqual(code, 0)
                self.assertEqual(dispatched, ["cold", "warmup", "warm-00"])
                self.assertEqual(armed, dispatched)
                self.assertEqual([c["outcome"] for c in report["calls"]], ["passed"] * 3)
                self.assertEqual(report["calls"][-1]["elapsed_ns"], 0)

    def test_fixture_admission_rejection_prevents_successful_session_acceptance(self):
        code, report, dispatched, _ = self.worker_pacing("normal", fixture_cleanup={"capacity_rejections": 1})
        self.assertEqual(code, 1)
        self.assertEqual(report["status"], "failed")
        self.assertEqual(dispatched, ["cold", "warmup", "warm-00"])
        self.assertEqual([call["outcome"] for call in report["calls"]], ["passed"] * 3)
        self.assertEqual(report["fixture_failure"]["failure_class"], "resource_limit")

    def test_between_phase_failures_keep_all_planned_calls_without_attempting_warm(self):
        for mode, kind in (("trial", "harness_deadline"), ("stream", "resource_limit"), ("arm", "protocol_error")):
            with self.subTest(mode=mode):
                code, report, dispatched, armed = self.worker_pacing(mode, warm_calls=10)
                self.assertEqual(code, 1)
                self.assertEqual(report["failure"]["failure_class"], kind)
                self.assertEqual(dispatched, ["cold", "warmup"])
                self.assertEqual(armed, dispatched)
                self.assertEqual([c["phase"] for c in report["calls"]], ["cold", "warmup"] + [f"warm-{i:02}" for i in range(10)])
                self.assertEqual([c["outcome"] for c in report["calls"]], ["passed", "passed"] + ["not_run"] * 10)
                counts = bench.summarize([report], "measure")["document"]["playwright"]["counts"]["warm"]
                self.assertEqual((counts["attempted"], counts["failed"], counts["not_run"]), (0, 0, 50))

    def test_pacing_cannot_extend_active_task_or_trial_deadlines(self):
        transport = bench.Transport.__new__(bench.Transport)
        transport.task_end, transport.trial_end, transport.outstanding = 100.0, 200.0, None
        with patch.object(bench.time, "monotonic", return_value=101.0):
            self.fails("harness_deadline", transport.pump, 150.0)
        with patch.object(bench.time, "monotonic", return_value=200.0):
            self.fails("harness_deadline", transport.pump, 100.1, pacing=True)
        transport.outstanding = 1
        with patch.object(bench.time, "monotonic", return_value=101.0):
            self.fails("protocol_error", transport.pump, 100.1, pacing=True)
        transport.outstanding, transport.task_end = None, 150.0
        transport.owner = SimpleNamespace(observe=lambda: None, profile=False)
        transport.output_root = None
        transport.streams = {"stderr": bytearray(12 * prep.MIB)}
        transport.selector = SimpleNamespace(select=lambda _: [(SimpleNamespace(data="stderr", fd=123), 1)])
        with patch.object(bench.time, "monotonic", return_value=101.0), patch.object(bench.os, "read", return_value=b"x"):
            self.fails("resource_limit", transport.pump, 101.1, pacing=True)

    def test_helper_cleanup_rejects_invalid_reaped_or_changed_group_identity(self):
        identity = {"pid": 123, "pgrp": 123, "session": 123, "start_ticks": 45}
        cases = [(pid, {**identity, "pid": pid, "pgrp": pid, "session": pid}, identity, None)
                 for pid in (0, -1, True, os.getpgrp())]
        cases.extend([(123, identity, None, None), (123, identity, {**identity, "start_ticks": 46}, None),
                      (123, {**identity, "pgrp": 124}, identity, None),
                      (123, {**identity, "session": 124}, identity, None),
                      (123, identity, identity, 0), (123, identity, identity, 7)])
        for pid, expected, current, exit_code in cases:
            with self.subTest(pid=pid, expected=expected, current=current, exit_code=exit_code), \
                    patch.object(prep, "process_identity", return_value=current), \
                    patch.object(prep.os, "killpg") as send:
                self.fails("cleanup_failure", prep.kill_owned_group,
                           SimpleNamespace(pid=pid, returncode=exit_code), expected, 2)
                send.assert_not_called()

    @staticmethod
    def process(pid):
        try:
            raw = Path(f"/proc/{pid}/stat").read_text()
        except FileNotFoundError:
            return None
        fields = raw[raw.rfind(")") + 2:].split()
        return {"pid": pid, "state": fields[0], "pgrp": int(fields[2]),
                "session": int(fields[3]), "start_ticks": int(fields[19])}

    def test_helpers_clean_successful_nonzero_and_bounded_exited_leader_groups(self):
        modes = (("success", 0, False, None), ("nonzero", 7, False, None),
                 ("inherited-zero", 0, True, "harness_deadline"),
                 ("inherited-nonzero", 7, True, "harness_deadline"),
                 ("overflow", None, False, "resource_limit"), ("timeout", None, True, "harness_deadline"))
        for mode, code, inherit, failure in modes:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temporary:
                path = Path(temporary) / "child.json"
                child = ("import json,os,pathlib,signal,sys,threading;"
                         "signal.signal(signal.SIGTERM,signal.SIG_IGN);"
                         "raw=pathlib.Path('/proc/self/stat').read_text();f=raw[raw.rfind(')')+2:].split();"
                         "pathlib.Path(sys.argv[1]).write_text(json.dumps({'pid':os.getpid(),'pgrp':os.getpgrp(),"
                         "'session':os.getsid(0),'start_ticks':int(f[19])}));"
                         "os.write(int(sys.argv[2]),b'R');os.close(int(sys.argv[2]));threading.Event().wait(30)")
                program = ("import os,select,subprocess,sys,threading\n"
                           "r,w=os.pipe()\n"
                           f"p=subprocess.Popen([sys.executable,'-c',{child!r},{str(path)!r},str(w)],pass_fds=(w,),"
                           + ("stdout=None,stderr=None)\n" if inherit else "stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)\n") +
                           "os.close(w)\nassert select.select([r],[],[],2)[0]\nassert os.read(r,1)==b'R'\nos.close(r)\n" +
                           ("os.write(1,b'x'*4097)\n" if mode == "overflow" else "") +
                           ("threading.Event().wait(30)\n" if code is None else f"sys.exit({code})\n"))
                result = prep.run_bounded([sys.executable, "-B", "-c", program], None,
                                          {"PATH": "/usr/bin:/bin"}, time.monotonic() + 0.5, cap=4096)
                details = json.loads(path.read_bytes())
                before_safety = self.process(details["pid"])
                result["test_descendant_identity"] = details
                result["test_descendant_before_safety_cleanup"] = before_safety
                try:
                    self.assertEqual(result.get("failure_class"), failure)
                    if code is not None:
                        self.assertEqual(result["exit_code"], code)
                    self.assertTrue(result["exit_confirmed"])
                    self.assertTrue(result["group_cleanup"]["identity_checked"])
                    self.assertEqual(result["group_cleanup"]["survivors"], [])
                    self.assertTrue(before_safety is None or before_safety["state"] == "Z",
                                    "owned descendant survived helper cleanup")
                finally:
                    current = self.process(details["pid"])
                    if current and all(current[k] == details[k] for k in ("pgrp", "session", "start_ticks")):
                        if current["state"] != "Z":
                            os.kill(details["pid"], signal.SIGKILL)
                        try:
                            os.waitpid(details["pid"], 0)
                        except ChildProcessError:
                            pass


class NamespaceOwnership(TestCase):
    def setUp(self):
        self.inside = os.getpid() == 1
        if self.inside:
            self.assertNotEqual(os.getuid(), 0, "namespace tests require the original nonroot UID")
            self.owner, self.evidence = bench.Owner(), {"case": self._testMethodName}
            def expired(*_):
                raise TimeoutError("namespace ownership test deadline")
            signal.signal(signal.SIGALRM, expired)
            signal.alarm(15)
            self.addCleanup(self.close_namespace)

    def run_namespace(self):
        if self.inside:
            return False
        launcher = shutil.which("unshare")
        self.assertIsNotNone(launcher, "unshare is required for namespace ownership tests")
        argv = [launcher, "--user", "--map-current-user", "--keep-caps", "--net", "--pid",
                "--fork", "--kill-child=SIGKILL", "--mount-proc", "--", sys.executable, "-B",
                str(Path(__file__).resolve()), "NamespaceOwnership." + self._testMethodName]
        record = prep.run_bounded(argv, None, {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
                                  time.monotonic() + 20, 65536)
        self.assertEqual(record["exit_code"], 0, "actual namespace prerequisite/test failed: " + json.dumps(record))
        self.assertNotIn("failure_class", record, json.dumps(record))
        self.assertEqual(record["group_cleanup"]["survivors"], [])
        result = prep.json_load(record["stdout"].encode())
        self.assertEqual(result["remaining_non_driver"], [])
        print(json.dumps(result, sort_keys=True))
        return True

    def close_namespace(self):
        signal.alarm(0)
        self.owner.enforce = False
        self.owner.signal_owned(signal.SIGKILL)
        end = time.monotonic() + 3
        while time.monotonic() < end:
            self.owner.reap()
            remaining = [r for pid, r in bench.census().items() if pid != 1]
            if not remaining:
                break
            with selectors.DefaultSelector() as selector:
                selector.select(min(0.02, max(0, end - time.monotonic())))
        self.evidence["remaining_non_driver"] = remaining
        print(json.dumps(self.evidence, sort_keys=True))
        self.assertEqual(remaining, [], "owned namespace children survived cleanup")

    @staticmethod
    def adopted_batch(count, output=None):
        for index in range(count):
            intermediate = os.fork()
            if intermediate == 0:
                child = os.fork()
                if child == 0:
                    if output is not None:
                        os.write(output, b"x" * 4096)
                        if index == 0:
                            end = time.process_time() + 0.03
                            while time.process_time() < end:
                                pass
                    os._exit(0)
                os.waitid(os.P_PID, child, os.WEXITED | os.WNOWAIT)
                os._exit(0)
            assert os.waitpid(intermediate, 0) == (intermediate, 0)

    def test_repeated_adopted_exits_keep_final_counters_without_inflating_samples(self):
        if self.run_namespace():
            return
        self.owner = bench.Owner(profile=True)
        self.owner.observe(True)
        final = {}
        with tempfile.TemporaryFile() as output:
            for _ in range(2):
                self.adopted_batch(66, output.fileno())
                before = bench.census(True)
                exited = {f'{r["pid"]}:{r["start_ticks"]}': r for r in before.values() if r["pid"] != 1}
                self.assertEqual(len(before), 67)
                self.assertTrue(all(r["state"] == "Z" and r["ppid"] == 1 for r in exited.values()))
                final.update(exited)
                self.owner.observe(True)
                self.assertEqual(set(bench.census()), {1})
                for key, record in exited.items():
                    for counter in ("cpu_ticks", "io"):
                        self.assertEqual(self.owner.known[key][counter], record[counter])
        for _ in range(10):
            self.owner.observe(True)
        summary = bench.profile_summary(self.owner, None, None)
        self.assertEqual(len(self.owner.known), 133)
        self.assertEqual(len(self.owner.samples), 13)
        self.assertEqual(summary["sampled_max_live_processes"], 1)
        self.assertTrue(all({r["pid"] for r in sample["processes"]} == {1} for sample in self.owner.samples))
        totals = summary["roles"]["product_child"]
        self.assertEqual(totals["identities"], 132)
        ticks = sum(r["cpu_ticks"] for r in final.values())
        self.assertGreater(ticks, 0)
        self.assertEqual(totals["observed_cpu_seconds"], ticks / os.sysconf("SC_CLK_TCK"))
        available_io = [r["io"] for r in final.values() if r["io"] is not None]
        self.assertEqual(totals["io_unsupported_identities"], len(final) - len(available_io))
        for key in totals["io"]:
            self.assertEqual(totals["io"][key], sum(r[key] for r in available_io))
        if available_io:
            self.assertGreater(totals["io"]["wchar"], 0)
        self.assertEqual(summary["sampled_aggregate_rss_peak_bytes"],
                         max(sum(r["rss_bytes"] for r in sample["processes"]) for sample in self.owner.samples))
        self.evidence.update(batches=2, adopted_exits=132, before_each=67, after_each=1,
                             observed_identities=133, samples=13, simultaneous_sample_max=1,
                             final_cpu_ticks=ticks, final_io=totals["io"],
                             final_io_unsupported_identities=totals["io_unsupported_identities"])

    def test_real_present_processes_and_another_parents_zombies_still_fail_guard(self):
        if self.run_namespace():
            return
        counts = []
        for parent_owned in (False, True):
            ready_r, ready_w = os.pipe()
            release_r, release_w = os.pipe()
            try:
                if parent_owned:
                    parent = os.fork()
                    if parent == 0:
                        os.close(release_w)
                        for _ in range(64):
                            child = os.fork()
                            if child == 0:
                                os._exit(0)
                            os.waitid(os.P_PID, child, os.WEXITED | os.WNOWAIT)
                        os.write(ready_w, b"R" * 64)
                        os.read(release_r, 1)
                        os._exit(0)
                else:
                    for _ in range(64):
                        child = os.fork()
                        if child == 0:
                            os.close(release_w)
                            os.write(ready_w, b"R")
                            os.read(release_r, 1)
                            os._exit(0)
                ready = b""
                while len(ready) < 64:
                    ready += os.read(ready_r, 64 - len(ready))
                before = bench.census()
                self.assertEqual(len(before), 66 if parent_owned else 65)
                zombies = [r for r in before.values() if r["state"] == "Z"]
                self.assertEqual(len(zombies), 64 if parent_owned else 0)
                self.assertTrue(all(r["ppid"] != 1 for r in zombies))
                failure = self.fails("resource_limit", self.owner.observe, True)
                self.assertEqual(failure.detail, "live process guard")
                self.assertEqual(set(bench.census()), set(before))
                counts.append({"parent_owned_zombies": parent_owned, "present": len(before),
                               "zombies": len(zombies), "failure_class": failure.kind, "detail": failure.detail})
            finally:
                for fd in (ready_r, ready_w, release_r, release_w):
                    os.close(fd)
                self.owner.enforce = False
                self.owner.signal_owned(signal.SIGKILL)
                end = time.monotonic() + 3
                while set(bench.census()) != {1} and time.monotonic() < end:
                    self.owner.reap()
                    with selectors.DefaultSelector() as selector:
                        selector.select(0.01)
                self.assertEqual(set(bench.census()), {1})
                self.owner.enforce = True
        self.evidence["guard_cases"] = counts

    def test_transport_observation_preserves_managed_nonzero_exit_status(self):
        if self.run_namespace():
            return
        proc = subprocess.Popen([sys.executable, "-B", "-c", "import os;os._exit(37)"],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.owner.proc = proc
        for stream in (proc.stdin, proc.stdout, proc.stderr):
            self.addCleanup(stream.close)
        transport = bench.Transport(proc, self.owner, time.monotonic() + 5)
        self.addCleanup(transport.selector.close)
        self.assertEqual(prep.wait_unreaped(proc, time.monotonic() + 2), 37)
        transport.pump(time.monotonic() + 1)
        self.assertIsNone(proc.returncode)
        self.assertEqual(bench.census()[proc.pid]["state"], "Z")
        self.assertEqual(proc.wait(timeout=2), 37)
        self.evidence["managed_exit_code"] = proc.returncode

    def test_reaping_requires_matching_exited_direct_child_identity(self):
        if self.run_namespace():
            return
        self.adopted_batch(1)
        record = next(r for pid, r in bench.census().items() if pid != 1)
        actual = prep.process_identity(record["pid"])
        for key, value in (("start_ticks", actual["start_ticks"] + 1), ("ppid", 99), ("state", "S")):
            with self.subTest(key=key), patch.object(bench, "process_identity", return_value={**actual, key: value}), \
                    patch.object(bench.os, "waitpid") as wait:
                self.owner.observe(True)
                wait.assert_not_called()
                self.assertIn(record["pid"], bench.census())
        self.owner.observe(True)
        self.assertEqual(set(bench.census()), {1})
        self.evidence["identity_mismatches_rejected"] = ["start_ticks", "ppid", "state"]

    def test_synchronous_helpers_retain_unreaped_group_leaders(self):
        if self.run_namespace():
            return
        self.owner.observe(True)
        record = prep.run_bounded([sys.executable, "-B", "-c", "import sys;sys.exit(7)"],
                                  None, {"PATH": "/usr/bin:/bin"}, time.monotonic() + 3)
        self.assertNotIn("failure_class", record)
        self.assertEqual(record["exit_code"], 7)
        self.assertTrue(record["group_cleanup"]["identity_checked"])
        checked = []
        cleanup = bench.kill_owned_group
        def check_leader(proc, identity, seconds):
            self.assertIsNone(proc.returncode)
            self.assertEqual(prep.process_identity(proc.pid), {**identity, "state": "Z"})
            result = cleanup(proc, identity, seconds)
            self.assertEqual(result["survivors"], [])
            checked.append(proc.returncode)
            return result
        with tempfile.TemporaryDirectory() as temporary:
            helper = Path(temporary) / "tokenizer"
            helper.write_text("#!" + sys.executable + "\nimport json,sys\n"
                              "data=sys.stdin.buffer.read()\nprint(json.dumps({'encoder':"
                              "'tiktoken-rs=0.12.1/cl100k_base/ordinary','utf8_bytes':len(data),'tokens':1}))\n")
            helper.chmod(0o700)
            with patch.object(bench, "kill_owned_group", side_effect=check_leader):
                result = bench.tokenize(str(helper), b"owned test input", time.monotonic() + 3)
            self.assertEqual(result["utf8_bytes"], len(b"owned test input"))
        self.assertEqual(checked, [0])
        self.owner.observe(True)
        self.assertEqual(set(bench.census()), {1})
        self.evidence.update(helper_exit_code=7, tokenizer_exit_codes=checked)


class ObservationSafety(TestCase):
    def test_final_profile_counters_account_for_mixed_and_unavailable_io(self):
        fields = ("read_bytes", "write_bytes", "rchar", "wchar")
        for available in ((True, False, True), (False, False, False)):
            with self.subTest(available=available):
                owner = bench.Owner(profile=True, namespace=False)
                records = [{"pid": os.getpid() + index + 1, "ppid": os.getpid(),
                            "start_ticks": index + 1, "state": "Z", "comm": "fixture",
                            "cpu_ticks": index + 2, "rss_bytes": 0, "pss_bytes": None,
                            "io": {key: (index + 1) * 4096 for key in fields} if supported else None}
                           for index, supported in enumerate(available)]
                owner.remember(records)
                with patch.object(bench, "network_bytes", return_value=None):
                    summary = bench.profile_summary(owner, None, None)
                totals = summary["roles"]["product_child"]
                self.assertEqual(totals["identities"], 3)
                self.assertEqual(totals["io_unsupported_identities"], available.count(False))
                self.assertEqual(totals["io"], {
                    key: sum(record["io"][key] for record in records if record["io"] is not None)
                    for key in fields})
                self.assertEqual(totals["observed_cpu_seconds"], 9 / os.sysconf("SC_CLK_TCK"))
                self.assertEqual(owner.samples, [])
                self.assertEqual(summary["sampled_max_live_processes"], 0)
                self.assertEqual(summary["sampled_aggregate_rss_peak_bytes"], 0)

    def test_namespace_launcher_uses_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            launcher = Path(temporary) / "unshare"
            shutil.copyfile("/usr/bin/unshare", launcher)
            launcher.chmod(0o700)
            case = NamespaceOwnership("test_transport_observation_preserves_managed_nonzero_exit_status")
            case.inside = False
            record = {"exit_code": 0, "group_cleanup": {"survivors": []},
                      "stdout": '{"remaining_non_driver":[]}'}
            with patch.dict(os.environ, {"PATH": temporary}), \
                    patch.object(prep, "run_bounded", return_value=record) as run:
                self.assertTrue(case.run_namespace())
            self.assertEqual(run.call_args.args[0][0], str(launcher))

    def test_host_observation_never_reaps_unrelated_caller_child(self):
        proc = subprocess.Popen([sys.executable, "-B", "-c", "import os;os._exit(43)"])
        try:
            self.assertEqual(prep.wait_unreaped(proc, time.monotonic() + 2), 43)
            for namespace in (False, True):
                owner = bench.Owner(namespace=namespace)
                owner.enforce = False
                owner.observe(True)
                self.assertIsNone(proc.returncode)
                self.assertEqual(os.waitid(os.P_PID, proc.pid, os.WEXITED | os.WNOWAIT).si_status, 43)
            self.assertEqual(proc.wait(timeout=2), 43)
        finally:
            if proc.returncode is None:
                proc.kill()
                proc.wait(timeout=2)

    def test_identity_and_profile_history_bounds_remain_enforced(self):
        owner = bench.Owner(namespace=False)
        owner.known = {str(i): {} for i in range(4096)}
        self.assertEqual(self.fails("resource_limit", owner.observe, True).detail, "process identity history")
        self.assertEqual(len(owner.known), 4096)
        owner.enforce = False
        owner.observe(True)
        self.assertEqual(len(owner.known), 4096)
        owner = bench.Owner(profile=True, namespace=False)
        owner.samples = [{}] * 33001
        self.assertEqual(self.fails("resource_limit", owner.observe, True).detail, "profile sample bound")
        self.assertEqual(len(owner.samples), 33001)


class FixtureConnections(unittest.TestCase):
    def test_dispatch_failure_is_retained_and_the_accepted_socket_is_closed(self):
        dispatch = fixture.BoundedHTTPServer.process_request
        attempts = []

        def fail_once(server, request, address):
            attempts.append(True)
            if len(attempts) == 1:
                raise RuntimeError("injected dispatch failure")
            return dispatch(server, request, address)

        with patch.object(fixture.BoundedHTTPServer, "process_request", fail_once):
            obj = fixture.Fixture("document")
            connection = http.client.HTTPConnection("127.0.0.1", obj.server.server_port, timeout=2)
            try:
                with socket.create_connection(("127.0.0.1", obj.server.server_port), timeout=2) as first:
                    self.assertEqual(first.recv(1), b"")
                oracle, baseline = obj.arm("dispatch-proof")
                connection.request("GET", "/document")
                response = connection.getresponse()
                body = response.read()
                self.assertEqual(response.status, 200)
                self.assertEqual(body, obj.render("/document")[2])
                self.assertIn(oracle["generation"].encode(), body)
                self.assertEqual([record["target"] for record in obj.requests(baseline)], ["/document"])
            finally:
                connection.close()
                cleanup = obj.close()
        self.assertEqual(len(attempts), 2)
        self.assertEqual(cleanup["worker_failures"], 1)
        self.assertTrue(cleanup["thread_stopped"])
        self.assertTrue(cleanup["listener_closed"])
        self.assertEqual(cleanup["active_connections"], 0)
        self.assertEqual(cleanup["worker_threads"], 0)

    def test_accept_failure_is_retained_after_a_fresh_successful_get(self):
        accept = fixture.HTTPServer.get_request
        attempts = []

        def fail_once(server):
            attempts.append(True)
            if len(attempts) == 1:
                raise OSError(errno.EMFILE, "injected accept failure")
            return accept(server)

        with patch.object(fixture.HTTPServer, "get_request", fail_once):
            obj = fixture.Fixture("document")
            connection = http.client.HTTPConnection("127.0.0.1", obj.server.server_port, timeout=2)
            try:
                oracle, baseline = obj.arm("accept-proof")
                connection.request("GET", "/document")
                response = connection.getresponse()
                body = response.read()
                self.assertEqual(response.status, 200)
                self.assertEqual(body, obj.render("/document")[2])
                self.assertIn(oracle["generation"].encode(), body)
                self.assertEqual([record["target"] for record in obj.requests(baseline)], ["/document"])
            finally:
                connection.close()
                cleanup = obj.close()
        self.assertGreaterEqual(len(attempts), 2)
        self.assertEqual(cleanup["accept_failures"], 1)
        self.assertTrue(cleanup["thread_stopped"])
        self.assertTrue(cleanup["listener_closed"])
        self.assertEqual(cleanup["active_connections"], 0)
        self.assertEqual(cleanup["worker_threads"], 0)

    @contextmanager
    def held_handlers(self, count):
        """Hold real accepted handlers before their normal one-second read."""
        entered = threading.Condition()
        release, expired = threading.Event(), threading.Event()
        state = {"entered": 0, "clients": []}
        make_handler = fixture.Fixture.handler

        def handler(obj):
            base = make_handler(obj)

            class HeldHandler(base):
                def handle_one_request(self):
                    with entered:
                        state["entered"] += 1
                        held = state["entered"] <= count
                        entered.notify_all()
                    if held and not release.wait(5):
                        expired.set()
                    return super().handle_one_request()

            return HeldHandler

        with patch.object(fixture.Fixture, "handler", handler):
            obj = fixture.Fixture("search")
            state.update(fixture=obj, entered_condition=entered,
                         release=release, expired=expired)
            try:
                yield state
            finally:
                release.set()
                for client in state["clients"]:
                    client.close()
                state["cleanup"] = obj.close()

    def connect_idle(self, state):
        obj = state["fixture"]
        client = socket.create_connection(("127.0.0.1", obj.server.server_port), timeout=2)
        state["clients"].append(client)
        return client

    def test_real_get_completes_while_first_accepted_idle_handler_is_held(self):
        result, done = {}, threading.Event()
        worker = None
        with self.held_handlers(1) as state:
            self.connect_idle(state)
            with state["entered_condition"]:
                self.assertTrue(state["entered_condition"].wait_for(lambda: state["entered"] == 1, 2))
            obj = state["fixture"]
            oracle, baseline = obj.arm("proof")

            def get():
                connection = http.client.HTTPConnection("127.0.0.1", obj.server.server_port, timeout=2)
                try:
                    connection.request("GET", "/search/data?q=kitchen")
                    response = connection.getresponse()
                    result.update(status=response.status, body=response.read(),
                                  before_release=not state["release"].is_set())
                except Exception as exc:
                    result["failure"] = type(exc).__name__
                finally:
                    connection.close()
                    done.set()

            worker = threading.Thread(target=get, daemon=True)
            worker.start()
            try:
                self.assertTrue(done.wait(3), "useful GET waited for the idle handler release")
                self.assertNotIn("failure", result)
                self.assertTrue(result["before_release"])
                self.assertFalse(state["release"].is_set())
                self.assertFalse(state["expired"].is_set())
                self.assertEqual(result["status"], 200)
                self.assertEqual(result["body"], obj.render("/search/data?q=kitchen")[2])
                self.assertIn(oracle["generation"].encode(), result["body"])
                self.assertEqual([r["target"] for r in obj.requests(baseline)], ["/search/data?q=kitchen"])
                self.assertFalse(obj.violations)
            finally:
                state["release"].set()
                worker.join(3)
        self.assertFalse(worker.is_alive())
        self.assertTrue(state["cleanup"]["listener_closed"])
        self.assertTrue(state["cleanup"]["thread_stopped"])

    def test_capacity_rejects_without_another_worker_and_close_owns_idle_sockets(self):
        with self.held_handlers(8) as state:
            obj = state["fixture"]
            for count in range(1, 9):
                self.connect_idle(state)
                with state["entered_condition"]:
                    self.assertTrue(state["entered_condition"].wait_for(
                        lambda: state["entered"] == count, 2))
            workers = obj.server.workers()
            self.assertEqual(len(workers), 8)
            rejected = self.connect_idle(state)
            try:
                self.assertEqual(rejected.recv(1), b"")
            except ConnectionResetError:
                pass
            self.assertEqual(state["entered"], 8)
            self.assertEqual(len(obj.server.workers()), 8)
            stats = obj.server.connection_state()
            self.assertEqual(stats["active_connections"], 8)
            self.assertEqual(stats["capacity_rejections"], 1)
            self.assertEqual(stats["max_active_connections"], 8)
            self.assertFalse(obj.requests())
            self.assertFalse(state["expired"].is_set())
            state["release"].set()
            cleanup = obj.close()
            self.assertTrue(cleanup["listener_closed"])
            self.assertTrue(cleanup["thread_stopped"])
            self.assertEqual(cleanup["active_connections"], 0)
            self.assertEqual(cleanup["worker_threads"], 0)
            self.assertEqual(cleanup["worker_failures"], 0)
            self.assertEqual(cleanup["accept_failures"], 0)
            self.assertFalse(any(worker.is_alive() for worker in workers))
            for client in state["clients"]:
                try:
                    self.assertEqual(client.recv(1), b"")
                except ConnectionResetError:
                    pass
            self.assertEqual(obj.close(), cleanup)
        self.assertEqual(state["cleanup"], cleanup)

    def test_close_reports_a_held_worker_when_its_deadline_has_expired(self):
        with self.held_handlers(1) as state:
            self.connect_idle(state)
            with state["entered_condition"]:
                self.assertTrue(state["entered_condition"].wait_for(lambda: state["entered"] == 1, 2))
            obj = state["fixture"]
            incomplete = obj.close(deadline=time.monotonic())
            self.assertTrue(incomplete["listener_closed"])
            self.assertEqual(incomplete["worker_threads"], 1)
            self.assertEqual(incomplete["active_connections"], 1)
            state["release"].set()
            complete = obj.close()
            self.assertTrue(complete["thread_stopped"])
            self.assertEqual(complete["worker_threads"], 0)
            self.assertEqual(complete["active_connections"], 0)


class Archives(TestCase):
    def make_archive(self, root, entries, dependencies=None):
        manifest = {"name": "sample", "version": "1.0.0", "dependencies": dependencies or {}}
        path = root / "sample.tgz"
        contents = [("package/package.json", prep.canonical(manifest), None), *entries]
        with tarfile.open(path, "w:gz") as archive:
            for name, data, kind in contents:
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                if kind:
                    entry.type, entry.linkname, entry.size = kind, "../../escape", 0
                archive.addfile(entry, io.BytesIO(data) if not kind else None)
        data = path.read_bytes()
        import base64, hashlib
        return {"packages": [{"name": "sample", "slug": "sample", "version": "1.0.0", "archive": path.name,
            "sha256": prep.digest(data), "sri": "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode(),
            "sha1": hashlib.sha1(data).hexdigest(), "dependencies": {}, "files": len(contents),
            "expanded_bytes": sum(len(body) for _, body, _ in contents)}]}

    def test_archive_identity_links_traversal_duplicates_and_dependencies(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            pins = self.make_archive(root, [("package/index.js", b"source", None)])
            self.assertEqual(len(prep.archives(root, pins)["sample"]["files"]), 2)
            pins["packages"][0]["sha256"] = "0" * 64
            self.fails("setup_error", prep.archives, root, pins)
            for entries in ([("package/../../escape", b"bad", None)],
                            [("package/link", b"", tarfile.SYMTYPE)],
                            [("package/package.json", b"duplicate", None)]):
                pins = self.make_archive(root, entries)
                self.fails("setup_error", prep.archives, root, pins)
            pins = self.make_archive(root, [], {"unexpected-dependency": "1.0.0"})
            self.fails("setup_error", prep.archives, root, pins)
            pins = self.make_archive(root, [("package/" + str(i), b"", None) for i in range(512)])
            self.fails("resource_limit", prep.archives, root, pins)

    def test_forged_setup_pins_are_rejected_before_using_installation(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "setup.json").write_text('{"schema_version":1,"pins_sha256":"forged"}')
            self.fails("setup_error", prep.verify_setup, root)

    def test_installed_bytes_and_lockfile_closure_are_independent_of_setup_claim(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "install/node_modules/sample").mkdir(parents=True)
            pins = self.make_archive(root, [("package/index.js", b"source", None)])
            expected = prep.archives(root, pins)
            for relative, identity in expected["sample"]["files"].items():
                (root / "install/node_modules/sample" / relative).write_bytes(
                    b"source" if relative == "index.js" else prep.canonical(expected["sample"]["manifest"]))
            entry = {"version": "1.0.0", "integrity": pins["packages"][0]["sri"], "resolved": "file:../tarballs/sample.tgz"}
            dependencies = {"sample": "file:../tarballs/sample.tgz"}
            lock = {"lockfileVersion": 3, "packages": {"": {"dependencies": dependencies}, "node_modules/sample": entry}}
            (root / "install/package-lock.json").write_bytes(prep.canonical(lock))
            (root / "install/package.json").write_bytes(prep.canonical({"name": "reify-actual-mcp-comparator",
                "version": "0.0.0", "private": True, "dependencies": dependencies}))
            hidden = {"lockfileVersion": 3, "packages": {"node_modules/sample": entry}}
            (root / "install/node_modules/.package-lock.json").write_bytes(prep.canonical(hidden))
            prep.verify_install(root, pins, expected)
            (root / "install/node_modules/sample/index.js").write_text("changed")
            self.fails("setup_error", prep.verify_install, root, pins, expected)
            lock["packages"]["node_modules/unexpected"] = entry
            (root / "install/package-lock.json").write_bytes(prep.canonical(lock))
            self.fails("setup_error", prep.verify_install, root, pins, expected)


if __name__ == "__main__":
    unittest.main()
