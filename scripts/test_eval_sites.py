#!/usr/bin/env python3
"""Offline checks for completion scoring, process bounds, and report evidence."""

from contextlib import redirect_stdout, redirect_stderr
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

import eval_sites as evaluation


def task(mode="profile"):
    return {
        "id": "fixture", "mode": mode, "url": "https://example.com/",
        "goal": "search", "tool": "search_items", "arguments": {"q": "rust"},
        "assertions": [
            {"kind": "json_equals", "path": "/query", "value": "rust"},
            {"kind": "json_min_length", "path": "/items", "minimum": 1},
            {"kind": "json_nonempty", "path": "/items/0/title"},
        ],
    }


def listing(mode="profile"):
    return {"tools": [{
        "name": "search_items", "inputSchema": {"properties": {"q": {"type": "string"}}},
        "_meta": {"reify/provenance": {
            "tags": ["prewarmed" if mode == "profile" else "observed", "get"],
            "sourceEndpoint": "https://example.com/api/search",
        }, "reify/isMutation": False},
        "annotations": {"readOnlyHint": True},
    }]}


def result(payload=None):
    if payload is None:
        payload = {"query": "rust", "items": [{"title": "Rust result"}]}
    return {"isError": False, "resultType": "complete",
            "content": [{"type": "text", "text": json.dumps(payload)}]}


class EvaluationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="reify-eval-test-")
        self.directory = Path(self.temporary.name)
        self.addCleanup(self.temporary.cleanup)

    def manifest(self, tasks=None, **changes):
        value = {"schema_version": 1, "tasks": tasks or [task()], **changes}
        path = self.directory / "manifest.json"
        path.write_text(json.dumps(value), encoding="utf-8")
        return path

    def fake_cli(self, catalog=None, response=None, extra=""):
        path = self.directory / "fake_cli.py"
        path.write_text(
            "import json, os, sys\n"
            "from pathlib import Path\n"
            "if '--version' in sys.argv:\n"
            "    print('reify 0.2.8')\n"
            "else:\n"
            "    assert not any(k in os.environ for k in "
            "['REIFY_BRIDGE_TOKEN','REIFY_GATEWAY','OTEL_EXPORTER_OTLP_ENDPOINT','HTTP_PROXY'])\n"
            "    assert Path(os.environ['XDG_CACHE_HOME']).resolve() == (Path.cwd() / 'cache').resolve()\n"
            f"    value = {catalog if catalog is not None else listing()!r} if '--list' in sys.argv else "
            f"{response if response is not None else result()!r}\n"
            "    print(json.dumps(value))\n" + extra,
            encoding="utf-8",
        )
        return path

    def run_fake(self, script):
        original_capture = evaluation.capture

        def redirected(command, *args, **kwargs):
            # An actual Python executable keeps fixtures portable on Windows.
            return original_capture([sys.executable, str(script), *command[1:]], *args, **kwargs)

        return patch.object(evaluation, "capture", side_effect=redirected)

    def test_frozen_suite_has_twenty_one_tasks_and_keeps_known_search_gap(self):
        manifest, digest = evaluation.load_manifest(evaluation.DEFAULT_MANIFEST)
        self.assertEqual(len(manifest["tasks"]), 21)
        self.assertEqual({mode: sum(t["mode"] == mode for t in manifest["tasks"])
                          for mode in ("profile", "fresh")}, {"profile": 11, "fresh": 10})
        self.assertEqual(digest, hashlib.sha256(evaluation.DEFAULT_MANIFEST.read_bytes()).hexdigest())
        tasks = {t["id"]: t for t in manifest["tasks"]}
        self.assertEqual(tasks["python-search-asyncio"]["arguments"], {"q": "asyncio"})
        self.assertTrue(tasks["python-search-asyncio"]["render_search"])
        self.assertNotIn("vite-search", tasks)
        self.assertEqual(manifest["diagnostic_gaps"][0]["id"], "vite-search")
        self.assertNotIn("example-document", tasks)
        self.assertIn("httpbin-document", tasks)
        self.assertIn("example-document", {gap["id"] for gap in manifest["diagnostic_gaps"]})

    def test_npm_metadata_task_keeps_the_full_package_contract(self):
        manifest, _ = evaluation.load_manifest(evaluation.DEFAULT_MANIFEST)
        selected = next(t for t in manifest["tasks"] if t["id"] == "npm-react")
        self.assertEqual(selected, {
            "id": "npm-react", "mode": "profile", "url": "https://npmjs.com",
            "goal": "package metadata", "tool": "get_package",
            "arguments": {"package": "react"},
            "select": ["name", "dist-tags.latest", "description"],
            "assertions": [
                {"kind": "json_equals", "path": "/name", "value": "react"},
                {"kind": "json_nonempty", "path": "/dist-tags/latest"},
                {"kind": "json_nonempty", "path": "/description"},
            ],
            "contract": "crates/reify-core/src/profiles/catalog.rs and its upstream references "
                        "in crates/reify-core/src/profiles/README.md",
        })
        self.assertTrue(all(c["passed"] for c in evaluation.assert_result(selected, result({
            "name": "react", "dist-tags": {"latest": "19.0.0"}, "description": "React fixture.",
        }))))
        self.assertFalse(all(c["passed"] for c in evaluation.assert_result(selected, result({
            "name": "react", "version": "19.0.0", "description": "React fixture.",
        }))))

    def test_npm_version_manifest_task_uses_latest_and_its_own_contract(self):
        manifest, _ = evaluation.load_manifest(evaluation.DEFAULT_MANIFEST)
        selected = next(t for t in manifest["tasks"] if t["id"] == "npm-react-version-manifest")
        self.assertEqual(selected, {
            "id": "npm-react-version-manifest", "mode": "profile", "url": "https://npmjs.com",
            "goal": "get package version manifest", "tool": "get_package_version",
            "arguments": {"package": "react"},
            "select": ["name", "version", "description"],
            "assertions": [
                {"kind": "json_equals", "path": "/name", "value": "react"},
                {"kind": "json_nonempty", "path": "/version"},
                {"kind": "json_nonempty", "path": "/description"},
            ],
            "contract": "npm registry package endpoints and Version object at "
                        "https://github.com/npm/registry/blob/main/docs/REGISTRY-API.md#package-endpoints. "
                        "GET /{package}/{version} returns one manifest. Omitted version uses the latest "
                        "distribution tag. This React task requires description, which other manifests may omit.",
        })
        payload = {"name": "react", "version": "19.0.0", "description": "React fixture."}
        self.assertTrue(all(c["passed"] for c in evaluation.assert_result(selected, result(payload))))
        for incomplete in (
            {"name": "react", "dist-tags": {"latest": "19.0.0"}, "description": "React fixture."},
            {"name": "react", "version": "19.0.0"},
            {**payload, "name": "unrelated"},
            {**payload, "description": " "},
        ):
            with self.subTest(payload=incomplete):
                self.assertFalse(all(c["passed"] for c in evaluation.assert_result(selected, result(incomplete))))

    def test_manifest_rejects_private_targets_credentials_and_missing_assertions(self):
        for url in ("http://example.com", "https://127.0.0.1/", "https://user:secret@example.com/",
                    "https://service.localhost/", "https://service.internal/", "https://[::1]/"):
            with self.subTest(url=url), self.assertRaises(ValueError):
                evaluation.load_manifest(self.manifest([{**task(), "url": url}]))
        with self.assertRaises(ValueError):
            evaluation.load_manifest(self.manifest([{**task(), "assertions": []}]))
        with self.assertRaises(ValueError):
            evaluation.load_manifest(self.manifest([task(), task()]))

    def test_selection_preserves_manifest_order_and_counts_every_omission(self):
        tasks = [task(), {**task("fresh"), "id": "second"}, {**task(), "id": "third"}]
        manifest, _ = evaluation.load_manifest(self.manifest(tasks))
        selected, omitted = evaluation.select_tasks(manifest, ["third", "fixture"], None)
        self.assertEqual([t["id"] for t in selected], ["fixture", "third"])
        self.assertEqual(omitted, ["second"])
        counts = evaluation.totals([
            {"mode": "profile", "status": "PASS"}, {"mode": "profile", "status": "BLOCKED"},
        ], omitted, tasks)
        self.assertEqual(counts["profile"], {"selected": 2, "pass": 1, "fail": 0, "blocked": 1, "omitted": 0})
        self.assertEqual(counts["fresh"]["omitted"], 1)
        with self.assertRaises(ValueError):
            evaluation.select_tasks(manifest, ["unknown"], None)

    def test_json_contains_any_manifest_requires_bounded_unique_pointers_and_text(self):
        check = {"kind": "json_contains_any", "paths": ["/items/0/title", "/items/0/description"], "value": "phone"}
        selected = {**task(), "assertions": [check]}
        evaluation.load_manifest(self.manifest([selected]))
        for changes in (
            {"paths": []}, {"paths": [f"/items/{i}/title" for i in range(17)]},
            {"paths": "/items/0/title"}, {"paths": ["/items/0/title", "/items/0/title"]},
            {"paths": [1]}, {"paths": ["not-a-pointer"]}, {"paths": ["/bad~2escape"]},
            {"paths": ["/" + "x" * 256]}, {"value": ""}, {"value": " \n "},
            {"value": 1}, {"value": "x" * 257}, {"path": "/items/0/title"},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                evaluation.load_manifest(self.manifest([{**selected, "assertions": [{**check, **changes}]}]))

    def test_json_contains_any_accepts_title_or_description_but_rejects_unrelated_values(self):
        manifest, _ = evaluation.load_manifest(evaluation.DEFAULT_MANIFEST)
        selected = next(t for t in manifest["tasks"] if t["id"] == "dummyjson-search")
        self.assertIn("products.description", selected["select"])
        self.assertEqual(selected["assertions"][-1], {
            "kind": "json_contains_any", "paths": ["/products/0/title", "/products/0/description"],
            "value": "phone",
        })
        for product in (
            {"title": "Phone case", "description": "A protective cover."},
            {"title": "Apple AirPods Max Silver", "description": "Connect to your PHONE wirelessly."},
        ):
            with self.subTest(product=product):
                self.assertTrue(all(c["passed"] for c in evaluation.assert_result(selected, result({"products": [product]}))))
        for product in (
            {"title": "Unrelated product", "description": "A wooden chair."},
            {"title": "  ", "description": "\n"},
            {"title": {"phone": "value"}, "description": ["phone"]},
            {"title": True, "description": 123}, {},
        ):
            with self.subTest(product=product):
                self.assertFalse(evaluation.assert_result(selected, result({"products": [product]}))[-1]["passed"])
        self.assertFalse(all(c["passed"] for c in evaluation.assert_result(selected, result({
            "products": [{"title": " ", "description": "phone accessory"}],
        }))))
        self.assertFalse(all(c["passed"] for c in evaluation.assert_result(selected, result({"products": []}))))
        reusable = {**selected, "assertions": [selected["assertions"][-1]]}
        self.assertTrue(evaluation.assert_result(reusable, result({"products": [{"description": "phone"}]}))[0]["passed"])

    def test_zero_exit_search_shell_fails_useful_content_checks(self):
        manifest, _ = evaluation.load_manifest(evaluation.DEFAULT_MANIFEST)
        search = next(t for t in manifest["tasks"] if t["id"] == "python-search-asyncio")
        shell = {"isError": False, "resultType": "complete", "content": [{"type": "text", "text":
            "<untrusted-upstream-content>\n# Search\n\nSearching for multiple words only "
            "shows matches that contain all words.\n</untrusted-upstream-content>"}]}
        checks = evaluation.assert_result(search, shell)
        self.assertFalse(any(check["passed"] for check in checks))
        completed = copy.deepcopy(shell)
        completed["content"][0]["text"] = (
            "## Search Results\nSearch finished, found 1 page. "
            "[asyncio](https://docs.python.org/3/library/asyncio.html)"
        )
        self.assertTrue(all(check["passed"] for check in evaluation.assert_result(search, completed)))
        completed["content"][0]["text"] = (
            "[asyncio navigation](https://docs.python.org/3/library/asyncio.html)\n"
            "## Search Results\nSearch finished, found 1 page. asyncio\n"
            "## Other pages\n[asyncio](https://docs.python.org/3/library/asyncio.html)"
        )
        self.assertFalse(all(check["passed"] for check in evaluation.assert_result(search, completed)))

    def test_json_assertions_check_values_and_types_instead_of_serialized_substrings(self):
        self.assertTrue(all(c["passed"] for c in evaluation.assert_result(task(), result())))
        wrong = result({"query": "wrong", "items": [], "noise": '"query":"rust"'})
        self.assertFalse(any(c["passed"] for c in evaluation.assert_result(task(), wrong)))
        strict = {**task(), "assertions": [{"kind": "json_equals", "path": "/id", "value": 1}]}
        self.assertFalse(evaluation.assert_result(strict, result({"id": True}))[0]["passed"])
        structured = {"structuredContent": {"query": "rust", "items": [{"title": "Rust"}]}}
        self.assertTrue(all(c["passed"] for c in evaluation.assert_result(task(), structured)))
        ambiguous = result()
        ambiguous["content"].append({"type": "text", "text": '{"query":"rust"}'})
        self.assertFalse(any(c["passed"] for c in evaluation.assert_result(task(), ambiguous)))
        wrong_types = result({"query": "rust", "items": {"0": {"title": ["Rust"]}}})
        checks = evaluation.assert_result(task(), wrong_types)
        self.assertEqual([c["passed"] for c in checks], [True, False, False])
        self.assertFalse(evaluation.assert_result(task(), result({
            "query": "rust", "items": [{"title": "  "}],
        }))[-1]["passed"])
        contains = {**task(), "assertions": [
            {"kind": "json_contains", "path": "/items/0/title", "value": "rust"},
        ]}
        self.assertTrue(evaluation.assert_result(contains, result())[0]["passed"])
        self.assertFalse(evaluation.assert_result(contains, result({
            "query": "rust", "items": [{"title": "Unrelated result"}],
        }))[0]["passed"])

    def test_provenance_and_read_only_get_are_required_before_execution(self):
        self.assertEqual(evaluation.choose_tool(task(), listing())[0], "search_items")
        with self.assertRaisesRegex(ValueError, "fresh_provenance_mismatch"):
            evaluation.choose_tool(task("fresh"), listing())
        with self.assertRaisesRegex(ValueError, "profile_provenance_missing"):
            evaluation.choose_tool(task(), listing("fresh"))
        for kind in ("post", "mutation", "speculative_form"):
            catalog = listing()
            catalog["tools"][0]["_meta"]["reify/provenance"]["tags"].append(kind)
            with self.subTest(kind=kind), self.assertRaisesRegex(ValueError, "read_only"):
                evaluation.choose_tool(task(), catalog)
        catalog = listing()
        catalog["tools"][0]["annotations"]["readOnlyHint"] = False
        with self.assertRaisesRegex(ValueError, "read_only"):
            evaluation.choose_tool(task(), catalog)
        endpoint_task = {k: v for k, v in task().items() if k != "tool"}
        endpoint_task["endpoint"] = "https://example.com/api/search"
        self.assertEqual(evaluation.choose_tool(endpoint_task, listing())[0], "search_items")
        catalog = listing()
        catalog["tools"] *= 2
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            evaluation.choose_tool(endpoint_task, catalog)

    def test_document_reader_cannot_satisfy_expected_api_task(self):
        document = {"name": "read_document", "inputSchema": {"type": "object"}}
        with self.assertRaisesRegex(ValueError, "missing"):
            evaluation.choose_tool(task("fresh"), {"tools": [document]})
        doc_task = {**task("fresh"), "tool": "read_document"}
        self.assertEqual(evaluation.choose_tool(doc_task, {"tools": [document]}), ("read_document", []))

    def test_errors_and_limits_never_count_as_passes(self):
        for message, status, reason in (
            ("Search results are incomplete.", "FAIL", "tool_error"),
            ("upstream HTTP 429", "BLOCKED", "upstream_rate_limited"),
            ("upstream HTTP 403", "BLOCKED", "upstream_access_denied"),
            ("unknown failure", "FAIL", "tool_error"),
        ):
            value = {"isError": True, "content": [{"type": "text", "text": message}]}
            captured = evaluation.Capture(1, json.dumps(value).encode(), b"", None, {})
            with self.subTest(message=message):
                self.assertEqual(evaluation.decoded(captured)[1:], (status, reason))
        for raw in (b"invalid", b"[]", b"\xff"):
            self.assertEqual(evaluation.decoded(evaluation.Capture(0, raw, b"", None, {}))[1], "FAIL")
        self.assertEqual(evaluation.decoded(evaluation.Capture(
            0, b'{"isError":"false"}', b"", None, {}))[1], "FAIL")
        self.assertEqual(evaluation.decoded(evaluation.Capture(
            0, b"[" * 2000 + b"]" * 2000, b"", None, {}))[1], "FAIL")
        self.assertEqual(evaluation.decoded(evaluation.Capture(0, b"{}", b"", "output_limit", {}))[1], "BLOCKED")
        with self.assertRaisesRegex(ValueError, "compacted"):
            evaluation.assert_result(task(), {"content": [{"type": "text", "text": "Reify compacted arrays"}]})

    def test_validated_upstream_status_classifies_only_known_blocks(self):
        for status, category, reason in (
            (401, "authentication", "upstream_access_denied"),
            (403, "authentication", "upstream_access_denied"),
            (429, "rate_limited", "upstream_rate_limited"),
        ):
            for failure, returncode in (({"isError": True}, 0), ({"error": {}}, 0), ({}, 1)):
                value = {
                    **failure, "resultType": "complete",
                    "content": [{"type": "text", "text": "Upstream HTTP error response."}],
                    "_meta": {"reify/cache": "MISS", "reify/upstream": {
                        "httpStatus": status, "category": category,
                    }},
                }
                with self.subTest(status=status, failure=failure, returncode=returncode):
                    captured = evaluation.Capture(returncode, json.dumps(value).encode(), b"", None, {})
                    self.assertEqual(evaluation.decoded(captured), (value, "BLOCKED", reason))

    def test_validated_other_http_failures_override_legacy_block_text(self):
        for status in (100, 199, 300, 302, 400, 404, 410, 418, 422, 500, 503, 599):
            category = "not_found" if status in (404, 410) else "http_error"
            value = {
                "isError": True, "content": [{"type": "text", "text": "upstream HTTP 403"}],
                "_meta": {"reify/upstream": {"httpStatus": status, "category": category}},
            }
            with self.subTest(status=status):
                captured = evaluation.Capture(0, json.dumps(value).encode(), b"upstream HTTP 429", None, {})
                self.assertEqual(evaluation.decoded(captured), (value, "FAIL", "tool_error"))

    def test_malformed_upstream_metadata_cannot_fabricate_a_block_or_pass(self):
        invalid_diagnostics = [
            None, True, False, 403, "upstream HTTP 403", ["upstream HTTP 429"], {},
            {"httpStatus": 403}, {"category": "authentication"},
            {"httpStatus": 429, "category": "authentication"},
            {"httpStatus": 403, "category": "rate_limited"},
            {"httpStatus": 404, "category": "http_error"},
            {"httpStatus": 500, "category": "authentication"},
            {"httpStatus": 403, "category": "upstream HTTP 429"},
            {"httpStatus": 403, "category": {"httpStatus": 429}},
            {"httpStatus": 403, "category": ["authentication"]},
            {"httpStatus": 403, "category": True},
            *({"httpStatus": status, "category": "authentication"} for status in (
                "401", "403", True, False, 401.0, 403.0, 403.5, None,
                -1, 0, 99, 200, 204, 299, 600, 1000, [], {}, "upstream HTTP 403",
            )),
            *({"httpStatus": status, "category": "http_error"} for status in (
                -1, 0, 99, 200, 204, 299, 600, 1000, True, False,
            )),
        ]
        invalid_meta = [None, True, 403, "upstream HTTP 403", ["upstream HTTP 429"],
                        {}, {"reify/upstream/httpStatus": 403},
                        *({"reify/upstream": diagnostic} for diagnostic in invalid_diagnostics)]
        for meta in invalid_meta:
            value = {"isError": True, "content": [{"type": "text", "text": "Unknown failure."}], "_meta": meta}
            with self.subTest(meta=meta):
                self.assertIsNone(evaluation.upstream_http_status(value))
                captured = evaluation.Capture(0, json.dumps(value).encode(), b"", None, {})
                self.assertEqual(evaluation.decoded(captured), (value, "FAIL", "tool_error"))

    def test_diagnostics_preserve_failure_flags_capture_limits_and_legacy_fallback(self):
        value = {**result(), "_meta": {"reify/upstream": {"httpStatus": 429, "category": "rate_limited"}}}
        raw = json.dumps(value).encode()
        self.assertEqual(evaluation.decoded(evaluation.Capture(0, raw, b"", None, {})), (value, None, None))
        for reason in ("output_limit", "process_deadline", "inherited_pipe_deadline"):
            self.assertEqual(evaluation.decoded(evaluation.Capture(0, raw, b"", reason, {})), (None, "BLOCKED", reason))
        value["isError"] = "true"
        self.assertEqual(evaluation.decoded(evaluation.Capture(
            0, json.dumps(value).encode(), b"", None, {}))[1:], ("FAIL", "invalid_mcp_result"))
        value = {"isError": True, "_meta": {"reify/upstream": "upstream HTTP 429"},
                 "content": [{"type": "text", "text": "upstream HTTP 403"}]}
        self.assertEqual(evaluation.decoded(evaluation.Capture(
            0, json.dumps(value).encode(), b"", None, {}))[1:], ("BLOCKED", "upstream_access_denied"))
        value["content"] = []
        self.assertEqual(evaluation.decoded(evaluation.Capture(
            1, json.dumps(value).encode(), b"request timed out", None, {}))[1:], ("BLOCKED", "upstream_deadline"))

    def test_structured_upstream_failures_are_classified_during_evaluation(self):
        for status, category, expected, reason in (
            (401, "authentication", "BLOCKED", "upstream_access_denied"),
            (403, "authentication", "BLOCKED", "upstream_access_denied"),
            (429, "rate_limited", "BLOCKED", "upstream_rate_limited"),
            (500, "http_error", "FAIL", "tool_error"),
            ("429", "rate_limited", "FAIL", "tool_error"),
        ):
            response = {"isError": True, "resultType": "complete",
                        "content": [{"type": "text", "text": "Upstream HTTP error response."}],
                        "_meta": {"reify/upstream": {"httpStatus": status, "category": category}}}
            script = self.fake_cli(response=response)
            with self.subTest(status=status), self.run_fake(script):
                outcome = evaluation.evaluate_task(Path(sys.executable), task(), 5)
                self.assertEqual((outcome["status"], outcome["reason"]), (expected, reason))
                self.assertEqual(set(outcome["phases"]), {"listing", "execution"})

    def test_two_real_subprocess_phases_use_isolated_environment(self):
        script = self.fake_cli()
        with patch.dict(os.environ, {
            "REIFY_BRIDGE_TOKEN": "fixture-do-not-retain", "REIFY_GATEWAY": "http://private.invalid",
            "OTEL_EXPORTER_OTLP_ENDPOINT": "http://private.invalid", "HTTP_PROXY": "http://private.invalid",
        }), self.run_fake(script):
            outcome = evaluation.evaluate_task(Path(sys.executable), task(), 5)
        self.assertEqual(outcome["status"], "PASS", outcome)
        self.assertEqual(set(outcome["phases"]), {"listing", "execution"})
        serialized = json.dumps(outcome)
        self.assertNotIn("fixture-do-not-retain", serialized)
        self.assertNotIn("Rust result", serialized)
        for phase in outcome["phases"].values():
            self.assertEqual(phase["exit_code"], 0)
            self.assertGreater(phase["stdout"]["bytes"], 0)
            self.assertEqual(len(phase["stdout"]["sha256"]), 64)

    def test_two_real_subprocess_phases_accept_symlinked_temporary_directory(self):
        physical = self.directory / "physical"
        physical.mkdir()
        alias = self.directory / "alias"
        try:
            alias.symlink_to(physical, target_is_directory=True)
        except (OSError, NotImplementedError) as error:
            self.skipTest(f"directory symlinks unavailable: {error}")
        script = self.fake_cli()
        with patch.object(tempfile, "tempdir", str(alias)), self.run_fake(script):
            outcome = evaluation.evaluate_task(Path(sys.executable), task(), 5)
        self.assertEqual(outcome["status"], "PASS", outcome)
        self.assertEqual(set(outcome["phases"]), {"listing", "execution"})
        for phase in outcome["phases"].values():
            self.assertEqual(phase["exit_code"], 0)
            self.assertGreater(phase["stdout"]["bytes"], 0)
        self.assertEqual(list(physical.iterdir()), [])

    def test_fake_cli_cache_guard_rejects_outside_and_prefix_sibling_paths(self):
        directory = self.directory.resolve() / "phase"
        directory.mkdir()
        script = self.fake_cli()
        for cache in (directory.parent / "outside-cache", directory.with_name("phase-sibling") / "cache"):
            cache.mkdir(parents=True)
            with self.subTest(cache=cache):
                environment = evaluation.isolated_environment(directory)
                environment["XDG_CACHE_HOME"] = str(cache)
                captured = evaluation.capture([sys.executable, str(script), "--list"], environment, directory, 5)
                self.assertIsNone(captured.reason)
                self.assertNotEqual(captured.returncode, 0)
                self.assertEqual(captured.stdout, b"")
                self.assertIn(b"AssertionError", captured.stderr)

    def test_output_capture_is_bounded_for_both_pipes(self):
        program = (
            "import os\n"
            "while True:\n"
            "    os.write(1,b'x'*8192)\n"
            "    os.write(2,b'y'*8192)\n"
        )
        captured = evaluation.capture([sys.executable, "-c", program], os.environ.copy(),
                                      self.directory, 3, limit=4096)
        self.assertEqual(captured.reason, "output_limit")
        self.assertLessEqual(len(captured.stdout) + len(captured.stderr), 4096)
        self.assertLess(captured.evidence["elapsed_seconds"], 5)

    def test_timeout_stops_and_reaps_the_owned_process(self):
        started = time.monotonic()
        captured = evaluation.capture([sys.executable, "-c", "import time; time.sleep(30)"],
                                      os.environ.copy(), self.directory, 0.15)
        self.assertEqual(captured.reason, "process_deadline")
        self.assertIsNotNone(captured.returncode)
        self.assertLess(time.monotonic() - started, 5)

    @unittest.skipUnless(os.name == "posix", "descendant cleanup requires POSIX process groups")
    def test_deadlines_terminate_owned_descendants_even_after_the_parent_exits(self):
        child_program = (
            "import json, os, pathlib, signal, sys\n"
            "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
            "details = {'pid': os.getpid(), 'group': os.getpgrp(), 'parent': int(sys.argv[2])}\n"
            "pathlib.Path(sys.argv[1]).write_text(json.dumps(details))\n"
            "print(json.dumps(details), flush=True)\n"
            "while True: signal.pause()\n"
        )
        for parent_exits in (False, True):
            with self.subTest(parent_exits=parent_exits):
                details_path = self.directory / f"child-{parent_exits}.json"
                program = (
                    "import os, subprocess, sys, time\n"
                    f"subprocess.Popen([sys.executable, '-c', {child_program!r}, "
                    f"{str(details_path)!r}, str(os.getpid())])\n"
                    + ("" if parent_exits else "time.sleep(30)\n")
                )
                captured = evaluation.capture([sys.executable, "-c", program], os.environ.copy(),
                                              self.directory, 1)
                details = json.loads(details_path.read_text())
                try:
                    self.assertEqual(captured.reason, "inherited_pipe_deadline" if parent_exits
                                     else "process_deadline")
                    self.assertEqual(details["group"], details["parent"])
                    self.assertNotEqual(details["group"], os.getpgrp())
                    self.assertIsNotNone(captured.returncode)
                    if parent_exits:
                        self.assertEqual(captured.returncode, 0)
                    self.assertLess(captured.evidence["elapsed_seconds"], 5)
                    self.assertFalse(any(thread.name.startswith("reify-evaluation-")
                                         for thread in threading.enumerate()))
                    deadline = time.monotonic() + 1
                    while True:
                        try:
                            os.kill(details["pid"], 0)
                        except ProcessLookupError:
                            break
                        # Linux may retain an orphan zombie until the host reaps
                        # it. A zombie is terminated and cannot retain pipes.
                        status = Path(f"/proc/{details['pid']}/stat")
                        try:
                            if status.read_text().rsplit(") ", 1)[1].split()[0] == "Z":
                                break
                        except FileNotFoundError:
                            pass
                        self.assertLess(time.monotonic(), deadline, "owned descendant survived")
                        threading.Event().wait(0.02)
                finally:
                    # Safety cleanup must not make a failed termination assertion pass.
                    try:
                        if os.getpgid(details["pid"]) == details["group"]:
                            os.kill(details["pid"], signal.SIGKILL)
                    except ProcessLookupError:
                        pass

    def test_cli_requires_network_opt_in_and_writes_sanitized_evidence(self):
        manifest = self.manifest()
        output = self.directory / "report"
        arguments = ["--binary", sys.executable, "--manifest", str(manifest),
                     "--output-dir", str(output)]
        script = self.fake_cli()
        with self.run_fake(script), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            self.assertEqual(evaluation.main(arguments), 2)
            self.assertFalse(output.exists())
            self.assertEqual(evaluation.main([*arguments, "--allow-network"]), 0)
        report = json.loads((output / "report.json").read_text())
        self.assertEqual(report["binary"]["sha256"], evaluation.digest_file(sys.executable))
        self.assertEqual(report["manifest_sha256"], hashlib.sha256(manifest.read_bytes()).hexdigest())
        self.assertEqual(report["totals"]["profile"]["pass"], 1)
        self.assertEqual(report["totals"]["fresh"]["pass"], 0)
        self.assertNotIn("Rust result", (output / "report.json").read_text())
        self.assertIn("| fixture | profile | PASS |", (output / "report.md").read_text())
        report["diagnostic_gaps"] = [{"id": "unscored-site", "reason": "Contract is not verified."}]
        self.assertIn("unscored-site. Contract is not verified.", evaluation.markdown_report(report))
        with self.run_fake(script), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            self.assertEqual(evaluation.main([*arguments, "--allow-network"]), 2)

    def test_nonzero_exit_and_assertion_failures_produce_nonzero_suite_exit(self):
        manifest = self.manifest()
        output = self.directory / "failed-report"
        script = self.fake_cli(response=result({"query": "wrong", "items": []}))
        with self.run_fake(script), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            self.assertEqual(evaluation.main([
                "--binary", sys.executable, "--manifest", str(manifest), "--allow-network",
                "--output-dir", str(output),
            ]), 1)
        report = json.loads((output / "report.json").read_text())
        self.assertEqual(report["results"][0]["status"], "FAIL")
        self.assertEqual(report["totals"]["profile"]["fail"], 1)

    def test_flags_do_not_silently_change_task_mode(self):
        profile_command = evaluation.command_for(Path("reify"), task(), 45, None)
        self.assertIn("/missing/reify-evaluation-profile-browser", profile_command)
        self.assertNotIn("--fresh", profile_command)
        fresh_task = {**task("fresh"), "render_search": True, "allowed_api_hosts": ["api.example.com"]}
        command = evaluation.command_for(Path("reify"), fresh_task, 45, Path("browser"), "search_items")
        self.assertIn("--fresh", command)
        self.assertIn("--render-search", command)
        self.assertIn("--chromium", command)
        self.assertIn("api.example.com", command)
        self.assertEqual(command[-2:], ["search_items", '{"q":"rust"}'])


if __name__ == "__main__":
    unittest.main(verbosity=2)
