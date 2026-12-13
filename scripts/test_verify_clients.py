#!/usr/bin/env python3
"""Offline checks for installed-client process ownership and output bounds."""

from contextlib import nullcontext
import errno
import importlib.util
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
from unittest.mock import Mock, call, patch


SPEC = importlib.util.spec_from_file_location(
    "verify_clients", Path(__file__).with_name("verify_clients.py"))
verifier = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verifier)
POPEN = subprocess.Popen


def process_is_running(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    if sys.platform == "linux":
        try:
            # An orphan zombie is terminated even if the host has not reaped it.
            state = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()[0]
        except (FileNotFoundError, ProcessLookupError):
            return False
        if state == "Z":
            return False
    return True


class ClientProcessTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="reify-client-process-test-")
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.processes = []
        self.details_paths = []
        self.addCleanup(self.safety_cleanup)

    def start_process(self, *arguments, **keywords):
        if os.name == "posix":
            self.assertTrue(keywords.get("start_new_session"))
        process = POPEN(*arguments, **keywords)
        self.processes.append(process)
        return process

    def command(self, program, timeout=3, already_exited=False):
        def start(*arguments, **keywords):
            process = self.start_process(*arguments, **keywords)
            if already_exited:
                process.wait(timeout=5)
            return process

        with patch.object(verifier.subprocess, "Popen", side_effect=start):
            return verifier.command([sys.executable, "-c", program], self.directory,
                                    os.environ.copy(), timeout=timeout)

    def assert_descendant_stopped(self, details):
        deadline = time.monotonic() + 2
        pause = threading.Event()
        while process_is_running(details["pid"]) and time.monotonic() < deadline:
            pause.wait(min(0.02, max(0, deadline - time.monotonic())))
        self.assertFalse(process_is_running(details["pid"]),
                         "owned descendant survived verifier cleanup")

    def safety_cleanup(self):
        # Run after the test's assertions so fallback cleanup cannot hide a leak.
        groups = {process.pid for process in self.processes}
        for process in self.processes:
            if os.name == "posix":
                self.assertGreater(process.pid, 0)
                self.assertNotEqual(process.pid, os.getpgrp())
            if process.poll() is None:
                process.kill()
            process.wait(timeout=3)
            if os.name == "posix":
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        for path in self.details_paths:
            if path.exists():
                details = json.loads(path.read_text())
                self.assertIn(details["group"], groups)
                self.assert_descendant_stopped(details)

    def descendant_program(self, mode):
        path = self.directory / f"descendant-{len(self.details_paths)}.json"
        self.details_paths.append(path)
        child = (
            "# reify-client-process-fixture\n"
            "import json, os, pathlib, signal, sys, threading\n"
            "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
            "details = {'pid': os.getpid(), 'group': os.getpgrp(), 'parent': int(sys.argv[2])}\n"
            "path = pathlib.Path(sys.argv[1])\n"
            "ready = path.with_suffix('.ready')\n"
            "ready.write_text(json.dumps(details))\n"
            "ready.replace(path)\n"
            "threading.Event().wait(30)\n"
        )
        program = (
            "# reify-client-process-fixture\n"
            "import os, pathlib, subprocess, sys, threading, time\n"
            f"path = pathlib.Path({str(path)!r})\n"
            f"child = subprocess.Popen([sys.executable, '-c', {child!r}, str(path), str(os.getpid())])\n"
            "deadline = time.monotonic() + 3\n"
            "pause = threading.Event()\n"
            "while not path.exists():\n"
            "    if child.poll() is not None: raise RuntimeError('child exited before handshake')\n"
            "    if time.monotonic() >= deadline:\n"
            "        child.kill()\n"
            "        child.wait(timeout=1)\n"
            "        raise RuntimeError('child handshake timed out')\n"
            "    pause.wait(0.01)\n"
        )
        if mode == "timeout":
            program += "pause.wait(30)\n"
        elif mode == "overflow":
            program += "os.write(1, b'x' * 4097)\npause.wait(30)\n"
        elif mode != "success":
            raise ValueError(f"unknown fixture mode: {mode}")
        return program, path

    def descendant_details(self, path, process):
        self.assertTrue(path.is_file(), "child did not complete its handshake")
        details = json.loads(path.read_text())
        self.assertEqual(details["group"], process.pid)
        self.assertEqual(details["parent"], process.pid)
        self.assertNotEqual(details["group"], os.getpgrp())
        return details

    def test_command_success(self):
        result = self.command("import sys; print('hello'); print('diagnostic', file=sys.stderr)")
        self.assertEqual(result["exit_code"], 0)
        self.assertFalse(result["timed_out"])
        self.assertEqual(result["stdout"].splitlines(), ["hello"])
        self.assertEqual(result["stderr"].splitlines(), ["diagnostic"])

    def test_command_nonzero_exit(self):
        result = self.command("import sys; print('failed', file=sys.stderr); sys.exit(7)")
        self.assertEqual(result["exit_code"], 7)
        self.assertFalse(result["timed_out"])
        self.assertEqual(result["stderr"].splitlines(), ["failed"])

    def test_command_timeout_reaps_direct_process(self):
        started = time.monotonic()
        result = self.command("import threading; threading.Event().wait(30)", timeout=0.2)
        self.assertTrue(result["timed_out"])
        self.assertIsNotNone(result["exit_code"])
        self.assertIsNotNone(self.processes[-1].returncode)
        self.assertLess(time.monotonic() - started, 5)

    def test_command_overflow_reaps_direct_process(self):
        program = "import os, threading; os.write(1, b'x' * 4097); threading.Event().wait(30)"
        with patch.object(verifier, "MAX_OUTPUT", 4096):
            with self.assertRaisesRegex(ValueError, "exceeds 1 MiB"):
                self.command(program)
        self.assertIsNotNone(self.processes[-1].returncode)

    def test_exited_leader_output_size_is_checked_even_after_seeking(self):
        for descriptor in (1, 2):
            with self.subTest(descriptor=descriptor):
                program = (f"import os; os.write({descriptor}, b'x' * 4097); "
                           f"os.lseek({descriptor}, 0, os.SEEK_SET)")
                with patch.object(verifier, "MAX_OUTPUT", 4096):
                    with self.assertRaisesRegex(ValueError, "exceeds 1 MiB"):
                        self.command(program, already_exited=True)

    def test_terminate_reaps_live_direct_process_and_can_repeat(self):
        process = self.start_process(
            [sys.executable, "-c", "import threading; threading.Event().wait(30)"],
            start_new_session=True)
        verifier.terminate(process)
        self.assertIsNotNone(process.returncode)
        verifier.terminate(process)

    def test_terminate_already_exited_direct_process_can_repeat(self):
        process = self.start_process([sys.executable, "-c", "pass"], start_new_session=True)
        self.assertEqual(process.wait(timeout=5), 0)
        verifier.terminate(process)
        verifier.terminate(process)
        self.assertEqual(process.returncode, 0)

    @unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
    def test_command_cleans_descendant_after_successful_leader_exit(self):
        program, path = self.descendant_program("success")
        result = self.command(program)
        details = self.descendant_details(path, self.processes[-1])
        self.assertEqual(result["exit_code"], 0)
        self.assertFalse(result["timed_out"])
        self.assert_descendant_stopped(details)

    @unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
    def test_command_timeout_cleans_sigterm_resistant_descendant(self):
        program, path = self.descendant_program("timeout")
        result = self.command(program, timeout=1)
        details = self.descendant_details(path, self.processes[-1])
        self.assertTrue(result["timed_out"])
        self.assertIsNotNone(result["exit_code"])
        self.assert_descendant_stopped(details)

    @unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
    def test_command_overflow_cleans_sigterm_resistant_descendant(self):
        program, path = self.descendant_program("overflow")
        with patch.object(verifier, "MAX_OUTPUT", 4096):
            with self.assertRaisesRegex(ValueError, "exceeds 1 MiB"):
                self.command(program)
        details = self.descendant_details(path, self.processes[-1])
        self.assertIsNotNone(self.processes[-1].returncode)
        self.assert_descendant_stopped(details)

    @unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
    def test_terminate_cleans_exited_leaders_group_and_can_repeat(self):
        program, path = self.descendant_program("success")
        process = self.start_process([sys.executable, "-c", program], start_new_session=True)
        self.assertEqual(process.wait(timeout=5), 0)
        details = self.descendant_details(path, process)
        self.assertTrue(process_is_running(details["pid"]))
        verifier.terminate(process)
        self.assert_descendant_stopped(details)
        verifier.terminate(process)
        self.assert_descendant_stopped(details)

    @unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
    def test_terminate_rejects_zero_negative_and_own_group(self):
        for pid in (0, -1, os.getpgrp()):
            with self.subTest(pid=pid), patch.object(verifier.os, "killpg") as killpg:
                process = Mock(pid=pid)
                with self.assertRaisesRegex(ValueError, "process group"):
                    verifier.terminate(process)
                killpg.assert_not_called()

    @unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
    def test_gateway_failure_cleans_exited_leaders_descendant(self):
        program, path = self.descendant_program("success")

        def start(_arguments, **keywords):
            process = self.start_process([sys.executable, "-c", program], **keywords)
            process.wait(timeout=5)
            return process

        with patch.object(verifier, "fixture_server", return_value=nullcontext("unused")), \
                patch.object(verifier, "command", return_value={"stdout": "fixture"}), \
                patch.object(verifier.subprocess, "check_output", return_value="fixture"), \
                patch.object(verifier.subprocess, "Popen", side_effect=start):
            with self.assertRaisesRegex(ValueError, "gateway exited before readiness"):
                verifier.verify(sys.executable, include_clients=False)
        details = self.descendant_details(path, self.processes[-1])
        self.assertEqual(self.processes[-1].returncode, 0)
        self.assert_descendant_stopped(details)


@unittest.skipUnless(os.name == "posix", "requires owned POSIX process groups")
class ClientGroupStateTests(unittest.TestCase):
    def setUp(self):
        self.process = Mock(pid=1_000_000_000)
        self.process.poll.return_value = 0

    @unittest.skipUnless(sys.platform == "linux", "requires Linux process state")
    def test_process_exiting_during_stat_read_counts_as_stopped(self):
        with patch("os.kill"), patch.object(Path, "read_text", side_effect=ProcessLookupError):
            self.assertFalse(process_is_running(self.process.pid))

    def test_terminate_reaps_after_zombie_only_probe_permission_error(self):
        # Model a child exiting after poll but before macOS probes its group.
        self.process.poll.side_effect = [None, -signal.SIGTERM]
        with patch.object(verifier.os, "killpg", side_effect=[
                None, PermissionError(errno.EPERM, "zombie-only group"),
                ProcessLookupError(errno.ESRCH, "reaped group")]) as killpg, \
                patch.object(verifier.threading, "Event"):
            verifier.terminate(self.process)
        self.assertEqual(killpg.call_args_list, [
            call(self.process.pid, signal.SIGTERM), call(self.process.pid, 0),
            call(self.process.pid, 0)])
        self.assertEqual(self.process.poll.call_count, 2)
        self.process.wait.assert_called_once_with(timeout=3)

    def test_terminate_reaps_after_initial_zombie_group_permission_error(self):
        with patch.object(verifier.os, "killpg", side_effect=[
                PermissionError(errno.EPERM, "zombie-only group"),
                ProcessLookupError(errno.ESRCH, "reaped group")]) as killpg:
            verifier.terminate(self.process)
        self.assertEqual(killpg.call_args_list, [
            call(self.process.pid, signal.SIGTERM), call(self.process.pid, 0)])
        self.process.poll.assert_called_once_with()
        self.process.wait.assert_called_once_with(timeout=3)

    def test_terminate_escalates_permission_error_without_confirmed_group_absence(self):
        denied = PermissionError(errno.EPERM, "live group cannot be signalled")
        # A reaped leader does not prove its descendants have exited.
        with patch.object(verifier.os, "killpg", side_effect=[
                PermissionError(errno.EPERM, "initial signal denied"),
                PermissionError(errno.EPERM, "group probe denied"), denied]) as killpg, \
                patch.object(verifier.time, "monotonic", side_effect=[0, 2]):
            with self.assertRaises(PermissionError) as raised:
                verifier.terminate(self.process)
        self.assertIs(raised.exception, denied)
        self.assertEqual(killpg.call_args_list, [
            call(self.process.pid, signal.SIGTERM), call(self.process.pid, 0),
            call(self.process.pid, signal.SIGKILL)])

    def test_safety_cleanup_reaps_zombie_leader_before_killing_group(self):
        self.process.returncode = None

        def reap():
            self.process.returncode = -signal.SIGTERM
            return self.process.returncode

        def killpg(_pid, _signal):
            if self.process.returncode is None:
                raise PermissionError(errno.EPERM, "zombie-only group")
            raise ProcessLookupError(errno.ESRCH, "reaped group")

        self.process.poll.side_effect = reap
        fixture = ClientProcessTests()
        fixture.processes = [self.process]
        fixture.details_paths = []
        with patch.object(verifier.os, "killpg", side_effect=killpg):
            fixture.safety_cleanup()
        self.process.kill.assert_not_called()
        self.process.wait.assert_called_once_with(timeout=3)


class ClientTransitionTests(unittest.TestCase):
    def setUp(self):
        self.evidence = verifier.client_evidence()
        self.names = ["mcp__reify__reify", "mcp__reify__reify_call"]
        self.token = "r1." + "A" * 86
        self.definition = {"name": "returned_document_operation",
                           "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}
        self.mounted = {"mount": self.token, "primaryToolName": self.definition["name"],
                        "tools": [self.definition]}

    def message(self, results=(), names=None):
        return {"model": "fixture", "tools": [{"name": name} for name in self.names if names is None or name in names],
                "messages": [{"role": "user", "content": list(results)}]}

    def bootstrap_result(self):
        return {"type": "tool_result", "tool_use_id": "call_reify_bootstrap", "content": [
            {"type": "text", "text": json.dumps({"structuredContent": self.mounted})}]}

    def turn(self, results=(), names=None):
        return verifier.model_turn(self.message(results, names), self.evidence, "http://127.0.0.1:12345")

    def test_codex_requires_an_isolated_home_before_running_any_command(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(verifier, "command") as command:
            directory = Path(temporary)
            environment = verifier.isolated_environment(directory)
            environment["CODEX_HOME"] = str(directory / "other")
            with self.assertRaisesRegex(ValueError, "disposable CODEX_HOME"):
                verifier.exercise_client("codex", "codex", "reify", directory, environment,
                                         "http://127.0.0.1:12345/mcp", "unused", self.token)
            command.assert_not_called()

    def test_unmounted_bootstrap_then_actual_returned_token_name_and_useful_result(self):
        blocks, reason = self.turn()
        self.assertEqual(reason, "tool_use")
        self.assertEqual(blocks[0]["name"], "mcp__reify__reify")
        self.assertEqual(blocks[0]["input"], {"url": "http://127.0.0.1:12345/"})
        blocks, reason = self.turn([self.bootstrap_result()])
        self.assertEqual(reason, "tool_use")
        self.assertEqual(blocks[0]["name"], "mcp__reify__reify_call")
        self.assertEqual(blocks[0]["input"], {"mount": self.token, "tool": self.definition["name"], "arguments": {}})
        useful = {"type": "tool_result", "tool_use_id": "call_reify_dispatch", "content": [
            {"type": "text", "text": verifier.MARKER}]}
        blocks, reason = self.turn([self.bootstrap_result(), useful])
        self.assertEqual(reason, "tool_use")
        self.assertEqual(blocks[0]["id"], "call_reify_error")
        self.assertEqual(blocks[0]["input"], {"mount": self.token, "tool": verifier.MISSING_TOOL, "arguments": {}})
        error = {"type": "tool_result", "tool_use_id": "call_reify_error", "is_error": True,
                 "content": verifier.ERROR_MESSAGE}
        blocks, reason = self.turn([self.bootstrap_result(), useful, error])
        self.assertEqual(reason, "end_turn")
        self.assertIn(verifier.MARKER, blocks[0]["text"])
        self.assertTrue(self.evidence["useful_tool_result"])
        self.assertTrue(self.evidence["controlled_error_seen"])
        self.assertEqual(self.evidence["model_requests"], 4)
        self.assertNotIn(self.token, json.dumps(self.evidence))
        self.assertIn("<redacted-mount>", json.dumps(self.evidence))
        self.assertEqual(self.evidence["transitions"][1]["selected_definition"], self.definition)

    def test_unadvertised_dispatcher_is_never_invented(self):
        self.turn(names=[self.names[0]])
        blocks, reason = self.turn([self.bootstrap_result()], names=[self.names[0]])
        self.assertEqual(reason, "end_turn")
        self.assertFalse(self.evidence["dispatch_requested"])
        self.assertNotIn(verifier.MARKER, blocks[0]["text"])

    def test_error_requires_its_own_call_id_and_expected_rejection(self):
        self.turn()
        self.turn([self.bootstrap_result()])
        useful = {"type": "tool_result", "tool_use_id": "call_reify_dispatch", "content": verifier.MARKER}
        self.turn([self.bootstrap_result(), useful])
        for result in ({"tool_use_id": "unrelated", "content": verifier.ERROR_MESSAGE},
                       {"tool_use_id": "call_reify_error", "content": "Disconnected"}):
            with self.subTest(result=result):
                self.turn([{"type": "tool_result", **result}])
                self.assertFalse(self.evidence["controlled_error_seen"])

    def test_nested_mcp_error_cannot_count_as_useful_result(self):
        self.turn()
        error = {"type": "tool_result", "tool_use_id": "call_reify_dispatch", "content": json.dumps({
            "isError": True, "content": [{"type": "text", "text": verifier.MARKER}]})}
        self.turn([self.bootstrap_result(), error])
        self.assertFalse(self.evidence["useful_tool_result"])

    def test_provider_envelopes_preserve_results_and_correlation(self):
        result = json.dumps({"structuredContent": self.mounted})
        cases = {
            "chat": {"tools": [{"type": "function", "function": {"name": "reify_reify"}}],
                "messages": [{"role": "tool", "tool_call_id": "call_reify_bootstrap", "content": result}]},
            "responses": {"tools": [{"type": "function", "name": "mcp__reify__reify"}],
                "input": [{"type": "function_call_output", "call_id": "call_reify_bootstrap", "output": result}]}}
        for protocol, message in cases.items():
            with self.subTest(protocol=protocol):
                normalized = verifier.normalized_message(message, protocol)
                blocks = normalized["messages"][0]["content"]
                self.assertEqual(blocks[0]["tool_use_id"], "call_reify_bootstrap")
                self.assertEqual(blocks[0]["content"], result)
                self.assertTrue(normalized["tools"][0]["name"].endswith("reify"))

    def test_responses_namespace_and_client_text_formats_preserve_returned_data(self):
        message = {"tools": [{"type": "namespace", "name": "mcp__reify",
                              "tools": [{"type": "function", "name": "reify"}]}]}
        normalized = verifier.normalized_message(message, "responses")
        self.assertEqual(normalized["tools"], [{"name": "mcp__reify.reify"}])
        mounted = json.dumps(self.mounted)
        for content in ("Wall time: 0.001 seconds\nOutput:\n" + mounted,
                        "Bootstrap instructions.\n" + mounted):
            with self.subTest(content=content):
                nodes = list(verifier.result_objects(content))
                self.assertIn(self.mounted, nodes)
        events = [json.loads(line[6:]) for line in verifier.responses_events([
            {"type": "tool_use", "id": "call_reify_bootstrap", "name": "mcp__reify.reify",
             "input": {"url": "http://127.0.0.1:12345/"}}])]
        item = events[1]["item"]
        self.assertEqual((item["namespace"], item["name"]), ("mcp__reify", "reify"))
        self.assertEqual(json.loads(item["arguments"]), {"url": "http://127.0.0.1:12345/"})

    def test_disposable_home_and_environment_exclude_other_provider_credentials(self):
        with tempfile.TemporaryDirectory(prefix="reify-client-env-") as directory:
            with patch.dict(os.environ, {"HOME": "/real/user", "GITHUB_TOKEN": "never-inherit",
                    "AWS_SECRET_ACCESS_KEY": "never-inherit", "GOOGLE_API_KEY": "never-inherit",
                    "OPENAI_API_KEY": "never-inherit", "HTTP_PROXY": "never-inherit"}):
                environment = verifier.isolated_environment(Path(directory))
            for key in ("GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY", "GOOGLE_API_KEY", "OPENAI_API_KEY", "HTTP_PROXY"):
                self.assertNotIn(key, environment)
            for key in ("HOME", "USERPROFILE", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "XDG_CONFIG_HOME"):
                self.assertTrue(Path(environment[key]).is_dir())
                self.assertTrue(Path(environment[key]).is_relative_to(directory))

    def test_bootstrap_or_error_marker_cannot_count_as_useful_dispatch(self):
        self.turn()
        bootstrap = self.bootstrap_result()
        bootstrap["content"].append({"type": "text", "text": verifier.MARKER})
        self.turn([bootstrap])
        self.assertFalse(self.evidence["useful_tool_result"])
        error = {"type": "tool_result", "tool_use_id": "call_reify_dispatch", "is_error": True,
                 "content": verifier.MARKER}
        blocks, reason = self.turn([bootstrap, error])
        self.assertEqual(reason, "end_turn")
        self.assertFalse(self.evidence["useful_tool_result"])
        self.assertNotIn(verifier.MARKER, blocks[0]["text"])

    def test_missing_schema_or_nonempty_required_arguments_cannot_be_guessed(self):
        for invalid in [{**self.mounted, "tools": []},
                        {**self.mounted, "tools": [{**self.definition, "inputSchema": {"type": "object", "required": ["query"]}}]}]:
            with self.subTest(mounted=invalid):
                self.evidence = verifier.client_evidence()
                result = {"type": "tool_result", "content": json.dumps(invalid)}
                with self.assertRaises(ValueError):
                    self.turn([result])
                self.assertFalse(self.evidence["dispatch_requested"])

    def test_model_request_limit_records_failure_and_stops_tool_requests(self):
        for _ in range(5):
            blocks, reason = self.turn()
        self.assertTrue(self.evidence["request_limit_exceeded"])
        self.assertEqual(reason, "end_turn")
        self.assertEqual(blocks[0]["type"], "text")

    def test_streaming_tool_input_contains_actual_bootstrap_arguments(self):
        import urllib.request
        with verifier.fixture_server(verifier.model_handler(self.evidence, "http://127.0.0.1:12345")) as endpoint:
            request = urllib.request.Request(endpoint + "/v1/messages", data=json.dumps({
                **self.message(), "stream": True}).encode(), headers={"Content-Type": "application/json"})
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(request, timeout=5) as response:
                events = [json.loads(line[5:]) for line in response.read().decode().splitlines() if line.startswith("data:")]
        delta = next(event["delta"] for event in events if event["type"] == "content_block_delta")
        self.assertEqual(json.loads(delta["partial_json"]), {"url": "http://127.0.0.1:12345/"})


if __name__ == "__main__":
    unittest.main()
