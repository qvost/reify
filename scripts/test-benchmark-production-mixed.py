#!/usr/bin/env python3
"""Focused output and workload contract checks for benchmark-production-mixed.py."""
import importlib.util
import io
import difflib
from contextlib import contextmanager, redirect_stdout
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import sys
import threading

SOURCE = Path(__file__).with_name("benchmark-production-mixed.py")
SPEC = importlib.util.spec_from_file_location("benchmark_production_mixed", SOURCE)
BENCH = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BENCH)


class ProductionMixedContracts(unittest.TestCase):
    def test_absolute_request_deadline_interrupts_an_unfinished_body(self):
        interrupted = threading.Event()
        transport = SimpleNamespace(shutdown=lambda *_: interrupted.set(),
                                    close=lambda: None, settimeout=lambda *_: None)
        response = SimpleNamespace(read=lambda *_: (interrupted.wait(1) and b'{}'),
                                   status=200, will_close=False, getheaders=lambda: [])
        connection = SimpleNamespace(sock=transport, request=lambda *_args, **_kwargs: None,
                                     getresponse=lambda: response, close=lambda: None)
        with patch.object(BENCH, "HTTPConnection", return_value=connection), \
             patch.dict(BENCH.CONFIG, {"request_deadline_seconds": .02}):
            rpc = BENCH.Rpc(1)
            with self.assertRaisesRegex(ValueError, "absolute request deadline"):
                rpc.call("tools/list", {}, "deadline")
        self.assertTrue(interrupted.is_set())
        self.assertIsNone(rpc.connection)

    def test_batch_remaining_budget_interrupts_connect_and_prevents_dispatch(self):
        interrupted, dispatched = threading.Event(), []
        timeouts = []
        transport = SimpleNamespace(shutdown=lambda *_: interrupted.set(),
            close=lambda: None, settimeout=timeouts.append, setsockopt=lambda *_: None,
            connect=lambda *_: interrupted.wait(1))
        connection = SimpleNamespace(sock=None, request=lambda *_a, **_k: dispatched.append(True),
                                     close=lambda: None)
        with patch.object(BENCH, "HTTPConnection", return_value=connection), \
             patch.object(BENCH.socket, "socket", return_value=transport), \
             patch.dict(BENCH.CONFIG, {"request_deadline_seconds": 1}):
            rpc = BENCH.Rpc(1)
            with self.assertRaisesRegex(ValueError, "absolute request deadline"):
                rpc.call("tools/list", {}, "connect", absolute_deadline=BENCH.time.monotonic() + .02)
        self.assertTrue(interrupted.is_set())
        self.assertFalse(dispatched)
        self.assertTrue(timeouts and 0 < timeouts[0] <= .02)
        with patch.object(BENCH, "HTTPConnection") as constructor:
            with self.assertRaisesRegex(ValueError, "before dispatch"):
                BENCH.Rpc(1).call("tools/list", {}, "expired", absolute_deadline=BENCH.time.monotonic() - 1)
            constructor.assert_not_called()

    def test_unexpected_arrival_worker_failure_is_bounded_and_retains_partial_receipt(self):
        class WorkerFailure(BaseException):
            pass
        rows, permits = [], []
        semaphore_type = threading.BoundedSemaphore
        class TrackedSemaphore:
            def __init__(self, value):
                self.inner = semaphore_type(value)
                self.acquired = self.released = 0
                permits.append(self)
            def acquire(self, **kwargs):
                acquired = self.inner.acquire(**kwargs)
                self.acquired += bool(acquired)
                return acquired
            def release(self):
                self.inner.release()
                self.released += 1
        class FakeRpc:
            def __init__(self, _port, tenant):
                self.tenant, self.connections, self.requests = tenant, 0, 0
            def call(self, _method, _params, request_id, *_a, **_k):
                if request_id.startswith("expire-seed-"):
                    index = int(request_id.removeprefix("expire-seed-"))
                    rows.append({"target": BENCH.expected_origin_target("api_expired_json", 0, 1, index),
                        "status": 200, "conditional": False, "violation": False,
                        "body_sha256": BENCH.hashlib.sha256(BENCH.encoded(BENCH.api_body("expired"))).hexdigest()})
                    return {}, {"x-reify-cache": "MISS"}
                if not isinstance(_k.get("absolute_deadline"), float):
                    raise AssertionError("batch did not forward its absolute deadline")
                raise WorkerFailure("unexpected worker interruption")
            def close(self):
                pass
            def abort(self):
                pass
        with tempfile.TemporaryDirectory() as temporary:
            state = {"port": 1, "origin_port": 2, "gateway": 3, "origin": 4, "directory": Path(temporary)}
            with patch.object(BENCH, "Rpc", FakeRpc), \
                 patch.object(BENCH, "origin_ledger", side_effect=lambda _p: list(rows)), \
                 patch.object(BENCH, "request_spec", return_value=({}, "fixture")), \
                 patch.object(BENCH, "useful", return_value="complete"), \
                 patch.object(BENCH, "census", return_value={}), \
                 patch.object(BENCH, "resource_sample", return_value={}), \
                 patch.object(BENCH.threading, "BoundedSemaphore", TrackedSemaphore), \
                 patch.dict(BENCH.CONFIG, {"request_deadline_seconds": .05, "batch_deadline_seconds": 1}):
                with self.assertRaises((ValueError, RuntimeError)):
                    BENCH.batch(state, 1, 0, 100, arrival={"rate_rps": 1000})
            receipt = json.loads((Path(temporary) / "batch-c1-partial-failure.json").read_text())
            self.assertEqual(receipt["status"], "failed")
            self.assertEqual(receipt["worker_failures"][0]["type"], "WorkerFailure")
            self.assertEqual(receipt["samples"][0]["error_class"], "WorkerFailure")
            self.assertEqual(receipt["worker_cleanup"]["still_alive"], [])
            self.assertLess(receipt["elapsed_seconds"], 1)
            self.assertEqual(permits[0].acquired, permits[0].released)

    def test_composite_source_reconstructs_layers_under_restrictive_umask_and_rejects_drift(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            required = ["Cargo.toml", "Cargo.lock", "crates/reify-cli/Cargo.toml", "crates/reify-cli/src/main.rs"]
            candidates = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", "HEAD"], text=True).splitlines()
            names = required + [name for name in candidates if name not in required][:9]
            archive = root / "base.tar"
            with archive.open("wb") as output:
                subprocess.run(["git", "archive", BENCH.CANDIDATE_COMMIT, *names], stdout=output, check=True)
            source = root / "source"
            source.mkdir()
            with tarfile.open(archive) as snapshot:
                snapshot.extractall(source, filter="data")
            prior_lines = []
            for name in names:
                file = source / name
                before = file.read_text()
                self.assertTrue(before.endswith("\n"), name)
                after = before + "# prior13 fixture\n"
                prior_lines.extend(difflib.unified_diff(before.splitlines(True), after.splitlines(True),
                                                       "a/" + name, "b/" + name))
                file.write_text(after)
            prior_patch = root / "prior.patch"
            prior_patch.write_text("".join(prior_lines))
            frozen = root / "source-before.json"
            BENCH.write_json(frozen, {"base_revision": BENCH.CANDIDATE_COMMIT,
                "preserved_files": [{"path": name, "sha256": BENCH.sha(source / name)} for name in names]})
            inventory, tree = BENCH.source_inventory(source)
            layers = [{"name": "prior13", "patch_path": str(prior_patch), "patch_sha256": BENCH.sha(prior_patch),
                       "source_tree_sha256": tree, "inventory_sha256": BENCH.hashlib.sha256(BENCH.encoded(inventory)).hexdigest()}]
            file = source / names[0]
            before, after = file.read_text(), file.read_text() + "# final harness fixture\n"
            harness = root / "harness.patch"
            harness.write_text("".join(difflib.unified_diff(before.splitlines(True), after.splitlines(True),
                                                          "a/" + names[0], "b/" + names[0])))
            file.write_text(after)
            inventory, tree = BENCH.source_inventory(source)
            layers.append({"name": "harness", "patch_path": str(harness), "patch_sha256": BENCH.sha(harness),
                           "source_tree_sha256": tree, "inventory_sha256": BENCH.hashlib.sha256(BENCH.encoded(inventory)).hexdigest()})
            composite = root / "composite.tar"
            with tarfile.open(composite, "w") as snapshot:
                for file in sorted(source.rglob("*")):
                    snapshot.add(file, arcname=file.relative_to(source).as_posix(), recursive=False)
            tar_members = []
            with tarfile.open(composite) as snapshot:
                for member in sorted(snapshot.getmembers(), key=lambda item: item.name):
                    entry = {"path": member.name, "kind": "directory" if member.isdir() else "file",
                             "size_bytes": member.size, "mode": member.mode & 0o777}
                    if member.isfile():
                        entry["sha256"] = BENCH.sha(source / member.name)
                    tar_members.append(entry)
            sidecar = root / "sidecar.json"
            BENCH.write_json(sidecar, {"schema_version": 1, "kind": "reify-composite-source-v1",
                "base_commit": BENCH.CANDIDATE_COMMIT, "base_archive": {"path": str(archive), "sha256": BENCH.sha(archive)},
                "preserved_input": {"path": str(frozen), "sha256": BENCH.sha(frozen)}, "layers": layers,
                "archive_sha256": BENCH.sha(composite), "source_tree_sha256": tree,
                "members": inventory, "tar_members": tar_members})
            pins = {"base_archive": BENCH.sha(archive), "prior13_patch": BENCH.sha(prior_patch), "preserved_input": BENCH.sha(frozen)}
            with patch.object(BENCH, "COMPOSITE_INPUTS", pins):
                previous_umask = BENCH.os.umask(0o077)
                try:
                    identity = BENCH.composite_source_identity(source, composite, sidecar)
                    observed_umask = BENCH.os.umask(0o077)
                    self.assertEqual(observed_umask, 0o077)
                finally:
                    BENCH.os.umask(previous_umask)
                self.assertEqual(identity["source_tree_sha256"], tree)
                self.assertEqual([layer["name"] for layer in identity["layers"]], ["prior13", "harness"])
                file = source / names[0]
                file.write_text("drift")
                with self.assertRaisesRegex(ValueError, "inventory/tree"):
                    BENCH.composite_source_identity(source, composite, sidecar)
                file.write_text(after)
                harness.write_text(harness.read_text() + "\n")
                with self.assertRaisesRegex(ValueError, "patch changed"):
                    BENCH.composite_source_identity(source, composite, sidecar)

    def test_candidate_preflight_retains_failure_and_stops_before_next_concurrency(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "preflight"
            args = SimpleNamespace(output=str(output), chromium=sys.executable,
                baseline=sys.executable, candidate=sys.executable, baseline_receipt="unused", candidate_receipt="unused",
                baseline_version="reify 0.2.9", comparison="focused-test", mode="preflight")
            summary = {"errors": 1, "useful": 399, "planned": 400, "count_errors": []}
            @contextmanager
            def fake_session(binary, chromium, directory):
                directory.mkdir()
                try:
                    yield {}
                finally:
                    BENCH.write_json(directory / "lifecycle.json", {"cleanup_ok": True, "synthetic_token_file_removed": True})
            with patch.object(BENCH.subprocess, "check_output", return_value="reify 0.2.9"), \
                 patch.object(BENCH, "read_receipt", return_value={}), \
                 patch.object(BENCH, "session", side_effect=fake_session), \
                 patch.object(BENCH, "controls", return_value={}), \
                 patch.object(BENCH, "batch", return_value={"summary": summary}) as run_batch, \
                 redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(RuntimeError, "concurrency 1"):
                    BENCH.run(args)
            self.assertEqual(run_batch.call_count, 1)
            self.assertEqual(json.loads((output / "summary.json").read_text())["status"], "failed")
            self.assertTrue((output / "pair1-candidate/batch-c1.json").is_file())
            self.assertFalse((output / "pair1-candidate/batch-c8.json").exists())

    def test_pooled_arrival_tail_failure_revokes_healthy_improvement_decision(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "arrival"
            args = SimpleNamespace(output=str(output), chromium=sys.executable,
                baseline=sys.executable, candidate=sys.executable, baseline_receipt="unused", candidate_receipt="unused",
                baseline_version="reify 0.2.9", comparison="focused-test", mode="arrival-measure", arrival_rate=20)
            summary = {"planned": 400, "offered": 400, "completed": 400, "useful": 400,
                "errors": 0, "refusals": 0, "not_offered": 0, "count_errors": [],
                "arrival": {"max_dispatch_delay_ms": 1, "scheduled_latency": {"p95_ms": 500}}}
            @contextmanager
            def fake_session(_binary, _chromium, directory):
                directory.mkdir()
                try:
                    yield {}
                finally:
                    BENCH.write_json(directory / "lifecycle.json", {"cleanup_ok": True, "synthetic_token_file_removed": True})
            cell = {"pooled_arms": {arm: {"latency": {"p95_ms": 500, "p99_ms": 3001}}
                                   for arm in ("baseline", "candidate")},
                    "quality_gate": "passed", "scoped_improvement_eligible": True,
                    "fixture_decision": "scoped synthetic improvement criteria met"}
            with patch.object(BENCH.subprocess, "check_output", return_value="reify 0.2.9"), \
                 patch.object(BENCH, "read_receipt", return_value={}), \
                 patch.object(BENCH, "session", side_effect=fake_session), \
                 patch.object(BENCH, "controls", return_value={}), \
                 patch.object(BENCH, "batch", side_effect=lambda *_a: {"summary": dict(summary)}), \
                 patch.object(BENCH, "aggregate", return_value={"concurrency": {"64": cell}}), \
                 redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(ValueError, "contracts failed"):
                    BENCH.run(args)
            result = json.loads((output / "summary.json").read_text())
            self.assertEqual(result["status"], "failed")
            self.assertTrue(all(row["contract_ok"] for row in result["batches"]))
            self.assertFalse(cell["absolute_tail_budget_met"])
            self.assertFalse(cell["scoped_improvement_eligible"])
            self.assertEqual(cell["quality_gate"], "failed")
            self.assertIn("tail budget failed", cell["fixture_decision"])

    def test_source_members_reject_paths_duplicates_and_links(self):
        for name, kind, expected in (("../outside", tarfile.REGTYPE, "unsafe"),
                                     ("/absolute", tarfile.REGTYPE, "unsafe"),
                                     ("a//b", tarfile.REGTYPE, "unsafe"),
                                     ("symbolic", tarfile.SYMTYPE, "links"),
                                     ("hard", tarfile.LNKTYPE, "links")):
            with self.subTest(name=name), io.BytesIO() as output:
                with tarfile.open(fileobj=output, mode="w") as archive:
                    item = tarfile.TarInfo(name)
                    item.type = kind
                    item.linkname = "../outside" if kind != tarfile.REGTYPE else ""
                    archive.addfile(item)
                output.seek(0)
                with tarfile.open(fileobj=output) as archive:
                    with self.assertRaisesRegex(ValueError, expected):
                        BENCH.safe_source_members(archive)
        with io.BytesIO() as output:
            with tarfile.open(fileobj=output, mode="w") as archive:
                archive.addfile(tarfile.TarInfo("duplicate"))
                archive.addfile(tarfile.TarInfo("duplicate"))
            output.seek(0)
            with tarfile.open(fileobj=output) as archive:
                with self.assertRaisesRegex(ValueError, "duplicate"):
                    BENCH.safe_source_members(archive)

    def test_source_inventory_binds_modes_sizes_contents_and_extra_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "source"
            source.mkdir()
            file = source / "input"
            file.write_text("complete")
            file.chmod(0o644)
            original, tree = BENCH.source_inventory(source)
            self.assertEqual(original[0]["mode"], 420)
            self.assertEqual(original[0]["size_bytes"], 8)
            file.chmod(0o755)
            changed, same_tree = BENCH.source_inventory(source)
            self.assertNotEqual(original, changed)
            self.assertEqual(tree, same_tree)
            (source / "extra").write_text("unexpected")
            self.assertEqual(len(BENCH.source_inventory(source)[0]), 2)
            (source / "outside-link").symlink_to(root)
            with self.assertRaisesRegex(ValueError, "link"):
                BENCH.source_inventory(source)

    def test_exact_origin_targets_keep_expired_keys_and_multiplicity(self):
        self.assertEqual(BENCH.expected_origin_target("api_expired_json", 2, 32, 7),
                         "/api/expired?nonce=p2-c32-i7")
        self.assertEqual(BENCH.expected_origin_target("api_small_miss_json", 2, 32, 8),
                         "/api/small-miss?nonce=p2-c32-i8")
        self.assertIsNone(BENCH.expected_origin_target("api_small_hit_sse", 2, 32, 8))
        self.assertEqual(BENCH.expected_origin_target("api_large_projected_nostore_json", 2, 32, 8),
                         "/api/large-nostore?nonce=stable")
        self.assertEqual(BENCH.expected_origin_target("document_large_nostore_sse", 2, 32, 8),
                         "/docs/large-nostore")

    def test_arrival_gate_keeps_rejected_and_delayed_attempts_failed(self):
        clean = {"planned": 400, "offered": 400, "completed": 400, "useful": 400,
                 "errors": 0, "refusals": 0, "not_offered": 0, "count_errors": [],
                 "arrival": {"max_dispatch_delay_ms": 1, "scheduled_latency": {"p95_ms": 100}}}
        self.assertTrue(BENCH.arrival_contract(clean))
        for changed in ({"completed": 399, "useful": 399, "errors": 1}, {"not_offered": 1},
                        {"count_errors": ["missing upstream request"]},
                        {"arrival": {"max_dispatch_delay_ms": 51, "scheduled_latency": {"p95_ms": 100}}},
                        {"arrival": {"max_dispatch_delay_ms": 1, "scheduled_latency": {"p95_ms": 1001}}}):
            with self.subTest(changed=changed):
                self.assertFalse(BENCH.arrival_contract({**clean, **changed}))

    def test_origin_windows_expose_tenant_bursts(self):
        result = BENCH.request_windows([0, .1, .9, 1.0, 1.05], 1)
        self.assertEqual(result["aligned_counts"], {0: 3, 1: 2})
        self.assertEqual(result["maximum_sliding_count"], 4)

    def test_declared_mixture_has_exact_integer_request_counts(self):
        self.assertEqual(sum(BENCH.WEIGHTS.values()), 100)
        count = BENCH.CONFIG["requests_per_batch"]
        self.assertEqual(count, 400)
        self.assertEqual({name: count * weight // 100 for name, weight in BENCH.WEIGHTS.items()}, {
            "api_small_miss_json": 60,
            "api_large_nostore_sse": 40,
            "api_large_projected_nostore_json": 60,
            "api_small_hit_sse": 60,
            "api_expired_json": 40,
            "document_small_nostore_json": 60,
            "document_large_nostore_sse": 40,
            "document_large_hit_json": 40,
        })

    def test_full_api_schema_and_projection_are_checked_separately(self):
        expected = BENCH.api_body("large-nostore")
        projected = {"dataset": expected["dataset"], "source": expected["source"], "total": expected["total"]}
        envelope = {"result": {"isError": False, "structuredContent": expected,
            "content": [{"type": "text", "text": BENCH.encoded(projected).decode()}]}}
        self.assertTrue(BENCH.useful(envelope, "api_large_projected_nostore_json"))
        envelope["result"]["structuredContent"]["items"].pop()
        with self.assertRaisesRegex(ValueError, "full API schema/content mismatch"):
            BENCH.useful(envelope, "api_large_projected_nostore_json")

    def test_api_and_document_with_same_path_slug_use_their_own_mount(self):
        state = {"mounted": {("a", "api", "large-nostore"): ("api-mount", "get_large_nostore"),
                             ("a", "document", "large-nostore"): ("document-mount", "read_document")}}
        api, api_mount = BENCH.request_spec(state, "api_large_nostore_sse", "a", "sample")
        document, document_mount = BENCH.request_spec(state, "document_large_nostore_sse", "a", "sample")
        self.assertEqual((api["name"], api_mount, api["arguments"]),
                         ("get_large_nostore", "api-mount", {"nonce": "stable"}))
        self.assertEqual((document["name"], document_mount, document["arguments"]),
                         ("read_document", "document-mount", {}))

    def test_large_document_requires_every_expected_paragraph(self):
        paragraphs = BENCH.paragraphs(True)
        content = "Mixed fixture document\n" + "\n".join(paragraphs)
        envelope = {"result": {"isError": False, "content": [{"type": "text", "text": content}]}}
        self.assertTrue(BENCH.useful(envelope, "document_large_nostore_sse"))
        envelope["result"]["content"][0]["text"] = content.replace(paragraphs[-1], "missing paragraph")
        with self.assertRaisesRegex(ValueError, "document count mismatch"):
            BENCH.useful(envelope, "document_large_nostore_sse")

    def test_tail_quantiles_are_withheld_at_low_sample_counts(self):
        self.assertIsNone(BENCH.quantiles(list(range(199)))["p95_ms"])
        self.assertEqual(BENCH.quantiles(list(range(200)))["p95_ms"], 189)
        self.assertIsNone(BENCH.quantiles(list(range(999)))["p99_ms"])
        self.assertEqual(BENCH.quantiles(list(range(1000)))["p99_ms"], 989)

    def test_openapi_fixture_keeps_named_read_only_endpoints(self):
        spec = BENCH.openapi()
        self.assertEqual(spec["openapi"], "3.0.3")
        self.assertEqual(set(spec["paths"]), {
            "/api/small-miss", "/api/large-nostore", "/api/small-hit", "/api/expired"})
        self.assertEqual({operation["get"]["operationId"] for operation in spec["paths"].values()}, {
            "read_small_miss", "read_large_nostore", "read_small_hit", "read_expired"})

    def test_source_archive_rejects_modified_lockfile(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "source.tar"
            commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
            with archive.open("wb") as output:
                subprocess.run(["git", "archive", commit, "Cargo.toml", "Cargo.lock",
                    "crates/reify-cli/Cargo.toml", "crates/reify-cli/src/main.rs"], stdout=output, check=True)
            source = root / "source"
            source.mkdir()
            with tarfile.open(archive) as snapshot:
                snapshot.extractall(source, filter="data")
            self.assertEqual(BENCH.source_identity(source, archive, commit)["source_commit"], commit)
            (source / "Cargo.lock").write_text("modified lockfile")
            with self.assertRaisesRegex(ValueError, "source differs from immutable archive"):
                BENCH.source_identity(source, archive, commit)

    def test_all_concurrencies_and_five_pairs_survive_aggregation(self):
        with tempfile.TemporaryDirectory() as temporary:
            root, batches = Path(temporary), []
            for concurrency in BENCH.CONFIG["concurrency"]:
                for pair in range(1, 6):
                    for arm in ("baseline", "candidate"):
                        latency = 10 * concurrency + pair + (3 if arm == "baseline" else 0)
                        resource = {"cpu_ms_per_useful_request": 1, "observed_peak_rss_bytes": 20,
                                    "steady_rss_bytes": 20}
                        summary = {"planned": 8, "offered": 8, "completed": 8, "useful": 8,
                            "errors": 0, "refusals": 0, "not_offered": 0, "elapsed_seconds": 1,
                            "count_errors": [], "latency": {"p50_ms": latency},
                            "resources": {"gateway": resource, "client": resource}}
                        path = root / f"{concurrency}-{pair}-{arm}.json"
                        BENCH.write_json(path, {"summary": summary, "samples": [
                            {"stratum": name, "useful": True, "latency_ms": latency} for name in BENCH.WEIGHTS]})
                        batches.append({"path": str(path), "concurrency": concurrency,
                            "pair": pair, "arm": arm, "contract_ok": True, **summary})
            report = BENCH.aggregate(root, batches)
            self.assertEqual(set(report["concurrency"]), {"1", "8", "32"})
            self.assertEqual(json.loads((root / "aggregate.json").read_text()), report)
            for cell in report["concurrency"].values():
                self.assertEqual(len(cell["paired_mixed_batch_p50"]), 5)
                self.assertEqual(cell["pooled_arms"]["baseline"]["useful"], 40)
                self.assertEqual(cell["pooled_arms"]["candidate"]["useful"], 40)
                self.assertEqual(cell["quality_gate"], "passed")
            batches[0]["contract_ok"] = False
            rejected = BENCH.aggregate(root, batches)["concurrency"]["1"]
            self.assertEqual(rejected["quality_gate"], "failed")
            self.assertFalse(rejected["scoped_improvement_eligible"])


if __name__ == "__main__":
    unittest.main()
