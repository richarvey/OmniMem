"""The Hermes memory provider plugin, run against a stand-in for the parts
of Hermes it imports. Run by tests/hermes_plugin.rs, or by hand:

    python3 crates/omnimem-app/tests/hermes_plugin_test.py
"""

import importlib.util
import json
import sys
import tempfile
import threading
import types
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

PLUGIN = Path(__file__).resolve().parent.parent / "src" / "hermes-plugin" / "__init__.py"

# Hermes's MemoryProvider, as little of it as the plugin needs.
agent = types.ModuleType("agent")
provider = types.ModuleType("agent.memory_provider")
provider.MemoryProvider = type("MemoryProvider", (), {})
sys.modules["agent"] = agent
sys.modules["agent.memory_provider"] = provider

spec = importlib.util.spec_from_file_location("omnimem_plugin", PLUGIN)
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)


class ProjectNames(unittest.TestCase):
    def test_a_name_omnimem_takes_is_kept_and_any_other_is_dropped_not_changed(self):
        self.assertEqual(plugin._project_name("signal-box"), "signal-box")
        self.assertEqual(plugin._project_name(" my project.v2 "), "my project.v2")
        for bad in ["", "a/b", "café", "x" * 201, "rm -rf; *", None]:
            self.assertEqual(plugin._project_name(bad), "", bad)

    def test_a_session_in_a_folder_with_an_odd_name_files_under_no_project(self):
        home = tempfile.mkdtemp()
        one = plugin.OmniMemProvider()
        one.initialize("s", hermes_home=home, cwd="/work/signal-box")
        self.assertEqual(one._project, "signal-box")
        two = plugin.OmniMemProvider()
        two.initialize("s", hermes_home=home, cwd="/work/projet été")
        self.assertEqual(two._project, "")


class Clipping(unittest.TestCase):
    def test_text_is_cut_where_a_word_ends(self):
        self.assertEqual(plugin._clip("short", 10), "short")
        self.assertEqual(plugin._clip("one two three four", 10), "one two […]")

    def test_an_unbroken_run_is_left_out_rather_than_cut(self):
        token = "sk-" + "a" * 80
        clipped = plugin._clip(token, 40)
        self.assertNotIn("sk-", clipped)
        self.assertEqual(clipped, "[…]")
        # After words, the run is left out and the words kept.
        clipped = plugin._clip("the key is " + token, 40)
        self.assertEqual(clipped, "the key is […]")


class ToolResults(unittest.TestCase):
    def test_a_call_and_a_result_without_ids_are_not_paired(self):
        turns = plugin.session_turns(
            [
                {"role": "user", "content": "go"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{"function": {"name": "terminal", "arguments": '{"command": "ls"}'}}],
                },
                {"role": "tool", "content": "someone else's output"},
                {"role": "tool", "tool_call_id": None, "content": "and another's"},
            ]
        )
        calls = [turn for turn in turns if turn.get("tool")]
        self.assertEqual(len(calls), 1)
        self.assertNotIn("output", calls[0])

    def test_a_result_is_paired_with_its_call_by_id(self):
        turns = plugin.session_turns(
            [
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [
                        {"id": "c1", "function": {"name": "terminal", "arguments": '{"command": "ls"}'}}
                    ],
                },
                {"role": "tool", "tool_call_id": "c1", "content": '{"output": "a", "exit_code": 0}'},
            ]
        )
        self.assertEqual(turns[0]["output"], '{"output": "a", "exit_code": 0}')
        self.assertEqual(turns[0]["outcome"], "ok")


class Stream(BaseHTTPRequestHandler):
    """An MCP server that answers in an event stream whose last event has no
    blank line after it."""

    def do_POST(self):  # noqa: N802 - the http.server name
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        answer = {"jsonrpc": "2.0", "id": body["id"], "result": {"ok": True}}
        data = ("data: " + json.dumps(answer)).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_args):
        pass


class Streams(unittest.TestCase):
    def test_the_last_event_is_read_when_the_stream_ends_on_it(self):
        server = HTTPServer(("127.0.0.1", 0), Stream)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            client = plugin.McpClient(f"http://127.0.0.1:{server.server_port}/mcp")
            answer = client._post({"jsonrpc": "2.0", "id": 7, "method": "x"}, 5)
            self.assertEqual(answer["result"], {"ok": True})
        finally:
            server.shutdown()
            server.server_close()


class Housekeeping(unittest.TestCase):
    def test_saving_the_config_makes_its_folder(self):
        home = Path(tempfile.mkdtemp()) / "not" / "there" / "yet"
        plugin.OmniMemProvider().save_config({"project": "signal-box"}, str(home))
        saved = json.loads((home / plugin.CONFIG_FILE).read_text())
        self.assertEqual(saved["project"], "signal-box")

    def test_background_work_from_many_threads_is_all_waited_for(self):
        one = plugin.OmniMemProvider()
        done = []
        lock = threading.Lock()

        def work():
            with lock:
                done.append(1)

        starters = [
            threading.Thread(target=lambda: [one._background("x", work) for _ in range(20)])
            for _ in range(8)
        ]
        for starter in starters:
            starter.start()
        for starter in starters:
            starter.join()
        one.shutdown()
        self.assertEqual(len(done), 160)
        self.assertEqual(one._threads, [])


if __name__ == "__main__":
    unittest.main()
