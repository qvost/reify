"""Run against the installed wheel, never a mock or Python fallback."""
import asyncio
import concurrent.futures
import http.server
import importlib.machinery
import importlib.metadata
import json
import os
from pathlib import Path
import pickle
import subprocess
import sys
import threading
import time
import unittest
from urllib.parse import parse_qs, urlsplit

import reify
from reify import _native

CAPTURES = Path(__file__).parents[2] / "fixtures" / "captures.json"


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    events = []
    slow_started = threading.Event()

    def log_message(self, *_args):
        pass

    def do_GET(self):
        self.events.append((self.path, self.client_address[1]))
        path = urlsplit(self.path).path
        if path == "/slow":
            self.send_response(200)
            self.send_header("Content-Length", "1")
            self.end_headers()
            self.wfile.flush()
            self.slow_started.set()
            time.sleep(0.2)
            try:
                self.wfile.write(b"x")
            except (BrokenPipeError, ConnectionResetError):
                pass
            return
        if path == "/items":
            query = parse_qs(urlsplit(self.path).query)["q"][0]
            body = json.dumps({"items": [{"id": 1, "title": query}]}).encode()
        elif path == "/binary":
            body = b"\x00\xff\x80hello"
        else:
            body = b"hello"
        self.send_response(302 if path == "/redirect" else 503 if path == "/status" else 200)
        self.send_header("Content-Length", str(len(body)))
        if path == "/redirect":
            self.send_header("Location", "/must-not-follow")
        self.send_header("Set-Cookie", "a=1")
        self.send_header("Set-Cookie", "b=2")
        self.send_header("X-Bytes", "\xff")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.events.append((self.path, self.client_address[1]))
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class NativeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.url = f"http://127.0.0.1:{cls.server.server_port}"

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.thread.join(timeout=2)

    def test_imports_a_native_abi3_extension(self):
        self.assertTrue(any(_native.__file__.endswith(suffix) for suffix in importlib.machinery.EXTENSION_SUFFIXES))
        self.assertEqual(reify.__version__, importlib.metadata.version("shaligram-reify"))

    def test_public_errors_survive_standard_python_pickling(self):
        self.assertEqual(reify.ReifyError.__module__, "reify")
        self.assertEqual(reify.ReifyError.__name__, "ReifyError")
        try:
            reify.induce_schema_json("{}")
        except reify.ReifyError as error:
            restored = pickle.loads(pickle.dumps(error))
            self.assertIs(type(restored), reify.ReifyError)
            self.assertEqual(restored.code, "REIFY_JSON")
            self.assertEqual(str(restored), str(error))
        else:
            self.fail("expected a native boundary error")

    def test_core_and_schema(self):
        normalized = json.loads(reify.normalize_target_json("HTTPS://Example.COM/a///#x", " Search\tRust "))
        self.assertEqual(normalized, {"url": "https://example.com/a", "goal": "search rust"})
        self.assertEqual(reify.cache_key("https://example.com/a", " Search Rust "), reify.cache_key("http://example.com/b", "search rust"))
        self.assertEqual(len(reify.cache_key(self.url)), 64)
        schema = json.loads(reify.induce_schema_json('[{"id":18446744073709551615},{"id":1,"extra":true}]'))
        self.assertEqual(schema["properties"]["id"]["type"], "integer")
        self.assertEqual(schema["required"], ["id"])
        self.assertEqual(reify.induce_schema_json("[]"), "{}")

    def test_python_helpers_document_extraction_and_embedded_catalog(self):
        self.assertEqual(reify.normalize_target("https://example.com/"), {"url": "https://example.com/", "goal": None})
        self.assertEqual(reify.induce_schema([1, 2]), {"type": "integer"})
        html = "<main><h1>Research</h1><p>Public methods.</p><a href='/about'>About</a><a href='mailto:research@example.com'>Contact</a></main>"
        self.assertIn("Research", reify.parse_document_markdown(html, self.url))
        self.assertIn({"title": "About", "href": self.url + "/about"}, reify.parse_document_links(html, self.url))
        self.assertIn("research@example.com", reify.parse_document_contacts(html, self.url)["emails"])
        self.assertTrue(reify.list_profiles())
        self.assertEqual(reify.lookup_profile("https://news.ycombinator.com")["name"], "Hacker News")
        self.assertIsNone(reify.lookup_profile("https://unmatched.example"))

    def test_async_execution_yields_and_contexts_close_native_sessions(self):
        async def exercise():
            async with reify.HttpClient() as client:
                request = asyncio.create_task(client.request_async("GET", self.url + "/slow", {"x-client": "async"}))
                timer = asyncio.create_task(asyncio.sleep(0.02))
                done, _ = await asyncio.wait([request, timer], return_when=asyncio.FIRST_COMPLETED)
                self.assertIn(timer, done)
                response = await request
                self.assertEqual(response.text(), "x")
                self.assertEqual(response.body, b"x")
            self.assertTrue(client.closed)
            frames = json.loads(CAPTURES.read_text().replace("http://127.0.0.1:1", self.url))
            output = await reify.synthesize_async(self.url, frames)
            self.assertEqual(await reify.induce_schema_async([1, 2]), {"type": "integer"})
            with reify.PreparedSession(output["tools"][0]) as session:
                response = await session.call_async({"q": "async-session"})
                self.assertEqual(response.json()["items"][0]["title"], "async-session")
                self.assertIn("async-session", response.text())
            self.assertTrue(session.closed)
        asyncio.run(exercise())

    def test_synthesize_render_and_execute_without_server_or_probe(self):
        frames = json.loads(CAPTURES.read_text())
        for frame in frames:
            frame["url"] = frame["url"].replace("http://127.0.0.1:1", self.url)
        output = json.loads(reify.synthesize_json(self.url, json.dumps(frames), "search items"))
        tool = output["tools"][0]
        self.assertEqual(output["primary_tool_name"], tool["definition"]["name"])
        rendered = json.loads(reify.render_request_json(json.dumps(tool), json.dumps({"q": "café & tea"})))
        with reify.HttpClient() as client:
            response = client.request(rendered["method"], rendered["url"])
        self.assertEqual(response.status, 200)
        self.assertEqual(json.loads(response.body)["items"][0]["title"], "café & tea")
        self.assertTrue(client.closed)

    def test_prepared_session_reuses_compiled_plan_and_pool(self):
        frames = json.loads(CAPTURES.read_text())
        for frame in frames:
            frame["url"] = frame["url"].replace("http://127.0.0.1:1", self.url)
        output = json.loads(reify.synthesize_json(self.url, json.dumps(frames), "search items"))
        session = reify.PreparedSession(json.dumps(output["tools"][0]))
        start = len(Handler.events)
        try:
            self.assertFalse(session.closed)
            for query in ("prepared-one", "prepared-two"):
                response = session.call(json.dumps({"q": query}))
                self.assertEqual(response.status, 200)
                self.assertEqual(json.loads(response.body)["items"][0]["title"], query)
        finally:
            session.close()
        self.assertTrue(session.closed)
        events = Handler.events[start:]
        self.assertEqual(len(events), 2)
        self.assertEqual(len({port for _, port in events}), 1)
        with self.assertRaises(reify.ReifyError):
            session.call(json.dumps({"q": "closed"}))

    def test_compile_workflow_and_reject_single_request_render(self):
        frames = CAPTURES.read_text().replace("http://127.0.0.1:1", self.url)
        output = json.loads(reify.synthesize_json(self.url, frames))
        name = output["primary_tool_name"]
        recipe = {"name": "search_twice", "description": "Search and refine.",
                  "inputSchema": {"type": "object", "properties": {}},
                  "steps": [{"id": "first", "tool": name, "arguments": {"q": "rust"}},
                            {"id": "second", "tool": name, "arguments": {"q": None},
                             "bindings": [{"target": "/q", "source": {"from": "step", "step": "first", "path": "$.items[0].title"}}]}],
                  "output": {"from": "step", "step": "second", "path": "$.items"}}
        tool = reify.compile_workflow_json(json.dumps(recipe), json.dumps(output["tools"]))
        self.assertEqual(json.loads(tool)["execution_mode"], "workflow")
        with self.assertRaises(reify.ReifyError) as caught:
            reify.render_request_json(tool, "{}")
        self.assertEqual(caught.exception.code, "REIFY_PROTOCOL")
        expected = {"result": [{"id": 1, "title": "rust"}], "completedSteps": ["first", "second"]}
        before = len(Handler.events)
        self.assertEqual(json.loads(reify.execute_workflow_json(tool, "{}")), expected)
        self.assertEqual(reify.execute_workflow(json.loads(tool), {}), expected)
        self.assertEqual(asyncio.run(reify.execute_workflow_async(tool, {})), expected)
        self.assertEqual([path for path, _ in Handler.events[before:]], ["/items?q=rust"] * 6)

    def test_probe_apis_reject_private_targets_without_dispatch(self):
        before = len(Handler.events)
        for operation in (reify.probe_url_json, reify.probe_and_synthesize_json,
                          reify.probe, reify.probe_and_synthesize):
            with self.subTest(operation=operation.__name__):
                with self.assertRaises(reify.ReifyError) as caught:
                    operation(self.url)
                self.assertEqual(caught.exception.code, "REIFY_INVALID_TARGET")
                self.assertNotIn(self.url, str(caught.exception))

        async def exercise():
            for operation in (reify.probe_async, reify.probe_and_synthesize_async):
                with self.assertRaises(reify.ReifyError) as caught:
                    await operation(self.url)
                self.assertEqual(caught.exception.code, "REIFY_INVALID_TARGET")

        asyncio.run(exercise())
        self.assertEqual(len(Handler.events), before)
        for name in ("execute_workflow_json", "probe_url_json", "probe_and_synthesize_json"):
            self.assertIn(name, reify.__all__)

    def test_async_deadlines_expire_while_executor_is_occupied_without_dispatch(self):
        frames = CAPTURES.read_text().replace("http://127.0.0.1:1", self.url)
        catalog = json.loads(reify.synthesize_json(self.url, frames))
        recipe = {"name": "queued_read", "description": "Read once.",
                  "inputSchema": {"type": "object", "properties": {}},
                  "steps": [{"id": step, "tool": catalog["primary_tool_name"],
                             "arguments": {"q": "must-not-dispatch"}}
                            for step in ("first", "second")],
                  "output": {"from": "step", "step": "second", "path": "$.items"}}
        workflow = reify.compile_workflow(recipe, catalog["tools"])
        before = len(Handler.events)

        async def exercise():
            loop = asyncio.get_running_loop()
            pool = concurrent.futures.ThreadPoolExecutor(max_workers=1)
            loop.set_default_executor(pool)
            entered, release = threading.Event(), threading.Event()

            def occupy():
                entered.set()
                release.wait(timeout=2)

            held = pool.submit(occupy)
            self.assertTrue(entered.wait(timeout=1))
            try:
                for operation, args in (
                    (reify.execute_workflow_async, (workflow, {})),
                    (reify.probe_async, (self.url,)),
                    (reify.probe_and_synthesize_async, (self.url,)),
                ):
                    with self.subTest(operation=operation.__name__):
                        with self.assertRaises(reify.ReifyError) as caught:
                            await asyncio.wait_for(operation(*args, timeout_ms=20), 0.5)
                        self.assertEqual(caught.exception.code, "REIFY_EXECUTION")
            finally:
                release.set()
                held.result(timeout=1)
            await loop.run_in_executor(pool, lambda: None)

        asyncio.run(exercise())
        self.assertEqual(len(Handler.events), before)

    def test_binary_duplicates_exact_path_pool_reuse_and_no_retries(self):
        start = len(Handler.events)
        with reify.HttpClient() as client:
            first = client.request("GET", self.url + "/binary//?a=1&a=2")
            self.assertEqual(first.body, b"hello")  # Exact path reaches a different route.
            response = client.request("GET", self.url + "/binary")
            self.assertEqual(response.body, b"\x00\xff\x80hello")
            self.assertEqual(response.protocol, "HTTP/1.1")
            self.assertEqual([value for name, value in response.headers if name == "set-cookie"], [b"a=1", b"b=2"])
            self.assertIn(("x-bytes", b"\xff"), response.headers)
            self.assertEqual(client.request("GET", self.url + "/redirect").status, 302)
            self.assertEqual(client.request("GET", self.url + "/status").status, 503)
            body = b"\x00\xffexact\x80"
            self.assertEqual(client.request("POST", self.url + "/echo", '[["content-type","application/octet-stream"]]', body).body, body)
        observed = Handler.events[start:]
        self.assertEqual(len(observed), 5)
        self.assertEqual(len({port for _, port in observed}), 1)
        self.assertEqual(observed[0][0], "/binary//?a=1&a=2")
        self.assertFalse(any(path == "/must-not-follow" for path, _ in observed))

    def test_bounds_deadline_and_redacted_errors(self):
        with reify.HttpClient(max_response_bytes=4) as client:
            with self.assertRaises(reify.ReifyError) as caught:
                client.request("GET", self.url)
            self.assertEqual(caught.exception.code, "REIFY_CAPACITY")
        with reify.HttpClient(timeout_ms=50, connect_timeout_ms=30) as client:
            start = time.monotonic()
            with self.assertRaises(reify.ReifyError) as caught:
                client.request("GET", self.url + "/slow")
            self.assertEqual(caught.exception.code, "REIFY_EXECUTION")
            self.assertLess(time.monotonic() - start, 1)
        with self.assertRaises(reify.ReifyError) as caught:
            reify.synthesize_json(self.url, '[{"SECRET_INVALID":true}]')
        self.assertEqual(caught.exception.code, "REIFY_JSON")
        self.assertNotIn("SECRET", str(caught.exception))
        with self.assertRaises(reify.ReifyError) as caught:
            reify.induce_schema_json(" " * (4_194_304 + 1))
        self.assertEqual(caught.exception.code, "REIFY_CAPACITY")

    def test_invalid_requests_fail_before_dispatch_and_close_is_idempotent(self):
        before = len(Handler.events)
        client = reify.HttpClient()
        for name in ("Host", "Content-Length", "Transfer-Encoding", "Connection", "Upgrade", "Proxy-Authorization"):
            with self.assertRaises(reify.ReifyError) as caught:
                client.request("GET", self.url, json.dumps([[name, "SECRET"]]))
            self.assertEqual(caught.exception.code, "REIFY_HEADERS")
            self.assertNotIn("SECRET", str(caught.exception))
        with self.assertRaises(reify.ReifyError):
            client.request("CONNECT", self.url)
        client.close()
        client.close()
        with self.assertRaises(reify.ReifyError):
            client.request("GET", self.url)
        self.assertTrue(client.closed)
        self.assertEqual(len(Handler.events), before)
        for kwargs in ({"timeout_ms": 0}, {"timeout_ms": 1}, {"max_response_bytes": 4_194_305}):
            with self.assertRaises(reify.ReifyError):
                reify.HttpClient(**kwargs)

    def test_shared_client_works_from_parallel_python_threads(self):
        with reify.HttpClient() as client, concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(lambda _: client.request("GET", self.url).body, range(6)))
        self.assertEqual(results, [b"hello"] * 6)

    def test_close_preserves_already_accepted_work(self):
        Handler.slow_started.clear()
        with reify.HttpClient() as client, concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            accepted = pool.submit(client.request, "GET", self.url + "/slow")
            self.assertTrue(Handler.slow_started.wait(timeout=2))
            client.close()
            self.assertEqual(accepted.result(timeout=2).body, b"x")
            with self.assertRaises(reify.ReifyError):
                client.request("GET", self.url)

    @unittest.skipUnless(hasattr(os, "fork"), "POSIX fork only")
    def test_fork_child_fails_before_touching_inherited_runtime_or_pool(self):
        script = '''
import os
import reify
client = reify.HttpClient(timeout_ms=30, connect_timeout_ms=20)
try:
    client.request("GET", "http://127.0.0.1:1")
except reify.ReifyError:
    pass
pid = os.fork()
if pid == 0:
    try:
        client.request("GET", "http://127.0.0.1:1")
    except reify.ReifyError as error:
        os._exit(0 if error.code == "REIFY_EXECUTION" else 2)
    os._exit(3)
_, status = os.waitpid(pid, 0)
client.close()
raise SystemExit(os.waitstatus_to_exitcode(status))
'''
        result = subprocess.run([sys.executable, "-c", script], timeout=5, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr.decode())


if __name__ == "__main__":
    unittest.main()
