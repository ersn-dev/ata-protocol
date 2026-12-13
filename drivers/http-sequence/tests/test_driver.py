"""Unit tests of the http-sequence driver, run as a subprocess over its NDJSON channel.

python3 -m unittest discover -s drivers/http-sequence/tests -p 'test_*.py'
"""

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

DRIVER = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "driver.py")
SID_A = "sha256:" + "a" * 64
SID_B = "sha256:" + "b" * 64

# A counter service: POST /items creates {"id": n}; GET /items/<n> reads it; GET /text is plain
# text; GET /drop closes the connection without a response. State lives in the process.
APP = textwrap.dedent(
    """
    from http.server import BaseHTTPRequestHandler, HTTPServer
    import json
    import time

    ITEMS = {}

    class H(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def send(self, status, data, kind="application/json"):
            raw = data if isinstance(data, bytes) else json.dumps(data).encode()
            self.send_response(status)
            self.send_header("content-type", kind)
            self.send_header("content-length", str(len(raw)))
            self.send_header("x-trace", "t")
            self.send_header("set-cookie", "a=1")
            self.send_header("set-cookie", "b=2")
            self.end_headers()
            self.wfile.write(raw)

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get("content-length") or 0))
            item = {"id": len(ITEMS) + 1, "got": json.loads(raw) if raw else None,
                    "type": self.headers.get("content-type"), "x": 1.5}
            ITEMS[item["id"]] = item
            self.send(201, item)

        def do_GET(self):
            if self.path == "/text":
                return self.send(200, b"plain", "text/plain")
            if self.path == "/drop":
                self.close_connection = True
                return
            if self.path == "/wide":
                return self.send(200, b'{"n":1e300,"z":-0}')
            if self.path == "/drip":
                self.send_response(200)
                self.send_header("content-length", "100")
                self.end_headers()
                for _ in range(100):
                    self.wfile.write(b".")
                    self.wfile.flush()
                    time.sleep(0.02)
                return
            item = ITEMS.get(int(self.path.rsplit("/", 1)[1]))
            self.send(200 if item else 404, item or {"error": "none"})

    server = HTTPServer(("127.0.0.1", 0), H)
    print(server.server_address[1], flush=True)
    server.serve_forever()
    """
)


def value(data):
    if isinstance(data, dict):
        return {"$map": [[k, value(v)] for k, v in data.items()]}
    if isinstance(data, list):
        return [value(x) for x in data]
    return data


def request(method, path, **extra):
    return {"action": "request", "input": value({"method": method, "path": path, **extra})}


def result(observation):
    """`result.ok` of an observation as (status, headers dict, body value)."""
    entries = dict(observation["result"]["ok"]["$map"])
    return entries["status"], dict(entries["headers"]["$map"]), entries["body"]


class AppStartupTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location("test_http_app", DRIVER)
        cls.driver = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.driver)

    def assert_start_timeout(self, setup):
        processes = []
        popen = subprocess.Popen

        def capture(*args, **kwargs):
            child = popen(*args, **kwargs)
            processes.append(child)
            return child

        with (
            tempfile.TemporaryDirectory() as root,
            tempfile.TemporaryFile() as log,
            patch.object(subprocess, "Popen", side_effect=capture),
            patch.object(self.driver, "sys", stderr_for(log)),
        ):
            started = time.monotonic()
            try:
                with self.assertRaisesRegex(self.driver.ScenarioFailure, "did not report its port within"):
                    self.driver.App([sys.executable, "-c", setup + "\nimport time; time.sleep(4)"], root, 0.2)
                self.assertLess(time.monotonic() - started, 3)
                self.assertIsNotNone(processes[0].returncode)
            finally:
                for child in processes:
                    if child.poll() is None:
                        child.kill()
                        child.wait(timeout=1)

    def test_silent_app_times_out_and_is_reaped(self):
        self.assert_start_timeout("")

    def test_partial_port_line_times_out_and_is_reaped(self):
        self.assert_start_timeout("print(12345, end='', flush=True)")

    def test_complete_port_line_and_post_ready_diagnostics(self):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryFile() as log:
            with patch.object(self.driver, "sys", stderr_for(log)):
                app = self.driver.App(
                    [sys.executable, "-c", "print(12345); print('app diagnostic', end='', flush=True)"], root, 2
                )
                try:
                    self.assertEqual(app.port, 12345)
                    deadline = time.monotonic() + 2
                    while os.fstat(log.fileno()).st_size < len(b"app diagnostic") and time.monotonic() < deadline:
                        time.sleep(0.01)
                    log.seek(0)
                    self.assertEqual(log.read(), b"app diagnostic")
                finally:
                    app.stop()


def stderr_for(log):
    return SimpleNamespace(stderr=SimpleNamespace(buffer=log, flush=log.flush, fileno=log.fileno))


class DriverTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = self.temp.name
        with open(os.path.join(self.root, "app.py"), "w", encoding="utf-8") as handle:
            handle.write(APP)
        with open(os.path.join(self.root, "silent.py"), "w", encoding="utf-8") as handle:
            handle.write("print('not a port', flush=True)\n")
        self.process = subprocess.Popen(
            [sys.executable, DRIVER], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        self.next_id = 0

    def tearDown(self):
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        self.process.stdin.close()
        self.process.stdout.close()
        self.temp.cleanup()

    def send(self, method, params):
        self.next_id += 1
        line = json.dumps({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        self.process.stdin.write(line.encode() + b"\n")
        self.process.stdin.flush()
        reply = json.loads(self.process.stdout.readline())
        self.assertEqual(reply["id"], self.next_id)
        return reply

    def call(self, method, params):
        reply = self.send(method, params)
        self.assertNotIn("error", reply, reply)
        return reply["result"]

    def initialize(self, **slots):
        slots = {"app": "app.py", "launch": [sys.executable], "headers": ["content-type", "set-cookie"],
                 "observations": ["result"], **slots}
        return self.send("initialize", {
            "protocols": ["ata-driver-batch/0", "ata-driver-sequence/0"], "side": "target", "root": self.root,
            "slots": slots, "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
        })

    def step(self, sid, index, step, points=None):
        return self.call("step", {"scenario_id": sid, "index": index, "step": step, "points": points or {}})

    def test_negotiates_the_sequence_protocol(self):
        reply = self.initialize()["result"]
        self.assertEqual(
            reply,
            {"protocol": "ata-driver-sequence/0", "name": "http-sequence", "version": "0.1.0",
             "execution": "sequence", "observations": ["result"]},
        )
        self.assertEqual(self.send("initialize", {})["error"]["code"], -32000)

    def test_refuses_bad_initialize(self):
        refused = [
            {"protocols": ["ata-driver-batch/0"]},
            {"app": "/abs/app.py"},
            {"headers": ["Content-Type"]},
            {"observations": ["stdout"]},
            {"unknown": 1},
        ]
        for change in refused:
            protocols = change.pop("protocols", ["ata-driver-sequence/0"])
            slots = {"app": "app.py", **change}
            reply = self.send("initialize", {"protocols": protocols, "side": "target", "root": self.root,
                                             "slots": slots, "bindings": {"files": {}, "lock_files": {}, "artifacts": {}}})
            self.assertIn("error", reply, change)

    def test_keeps_state_between_steps_and_captures_declared_points(self):
        self.initialize()
        self.assertIsNone(self.call("begin", {"scenario_id": SID_A, "step_count": 3}))
        first = self.step(SID_A, 0, request("POST", "/items", body={"n": 1}, bind={"item": ["id"]}),
                          {"made": ["result"], "made-again": ["result"]})
        self.assertEqual([r["point"] for r in first["observations"]], ["made", "made-again"])
        record = first["observations"][0]
        self.assertEqual(set(record), {"schema", "scenario_id", "point", "observation"})
        self.assertEqual(record["schema"], "urn:ata-protocol:schema:scenario:0")
        status, headers, body = result(record["observation"])
        self.assertEqual(status, 201)
        # Only selected headers, repeated ones joined; JSON bodies become ADR-015 maps.
        self.assertEqual(headers, {"content-type": "application/json", "set-cookie": "a=1, b=2"})
        self.assertEqual(body, {"$map": [["id", 1], ["got", {"$map": [["n", 1]]}],
                                         ["type", "application/json"], ["x", {"$float": 1.5}]]})
        self.assertEqual(self.step(SID_A, 1, request("POST", "/items")), {"observations": []})
        last = self.step(SID_A, 2, request("GET", "/items/{item}"), {"read": ["result"]})
        self.assertEqual(result(last["observations"][0]["observation"])[2]["$map"][0], ["id", 1])

    def test_resets_state_between_scenarios(self):
        self.initialize()
        for sid in (SID_A, SID_B):
            self.call("begin", {"scenario_id": sid, "step_count": 2})
            self.step(sid, 0, request("POST", "/items"))
            reply = self.step(sid, 1, request("GET", "/items/2"), {"p": ["result"]})
            self.assertEqual(result(reply["observations"][0]["observation"])[0], 404)

    def test_non_json_body_is_bytes(self):
        self.initialize()
        self.call("begin", {"scenario_id": SID_A, "step_count": 1})
        reply = self.step(SID_A, 0, request("GET", "/text"), {"p": ["result"]})
        self.assertEqual(result(reply["observations"][0]["observation"])[2], {"$bytes": "cGxhaW4="})

    def test_float_in_step_metadata_is_not_a_value(self):
        self.initialize()
        step = request("GET", "/wide")
        self.call("begin", {"scenario_id": SID_A, "step_count": 1})
        bad = self.step(SID_A, 0, {**step, "x-test": {"nested": [{"$float": 1e300}]}})
        self.assertIn("beyond 2^53-1", bad["failure"]["reason"])
        self.call("begin", {"scenario_id": SID_A, "step_count": 1})
        good = self.step(SID_A, 0, step, {"p": ["result"]})
        self.assertEqual(result(good["observations"][0]["observation"])[2], {
            "$map": [["n", {"$float": 1e300}], ["z", {"$float": "-0"}]],
        })

    def test_slow_drip_cannot_extend_request_deadline(self):
        self.initialize(timeout_seconds=0.8)
        self.call("begin", {"scenario_id": SID_A, "step_count": 2})
        self.step(SID_A, 0, request("GET", "/wide"))
        reply = self.step(SID_A, 1, request("GET", "/drip"), {"p": ["result"]})
        self.assertIn("GET /drip: HTTP request deadline exceeded", reply["failure"]["reason"])

    def test_scenario_failures_end_the_scenario(self):
        self.initialize()
        cases = [
            (request("GET", "/drop"), "/drop"),
            ({"action": "call", "input": 1}, "unknown action"),
            (request("GET", "/items/{nope}"), "unbound variable"),
            (request("get", "/items/1"), "method"),
        ]
        for step, reason in cases:
            self.call("begin", {"scenario_id": SID_A, "step_count": 2})
            reply = self.step(SID_A, 0, step, {"p": ["result"]})
            self.assertIn(reason, reply["failure"]["reason"])
            # The scenario is gone: its next step is a protocol error, and a new one can begin.
            self.assertEqual(self.send("step", {"scenario_id": SID_A, "index": 1, "step": step,
                                                "points": {}})["error"]["code"], -32000)
        self.call("begin", {"scenario_id": SID_A, "step_count": 1})
        reply = self.step(SID_A, 0, request("GET", "/items/1"), {"p": ["stdout"]})
        self.assertIn("unsupported component", reply["failure"]["reason"])

    def test_app_without_port_line_fails_the_scenario(self):
        self.initialize(app="silent.py")
        self.call("begin", {"scenario_id": SID_A, "step_count": 1})
        self.assertIn("did not report its port", self.step(SID_A, 0, request("GET", "/x"))["failure"]["reason"])

    def test_protocol_order_errors(self):
        self.assertEqual(self.send("begin", {"scenario_id": SID_A, "step_count": 1})["error"]["code"], -32000)
        self.initialize()
        self.assertEqual(self.send("step", {"scenario_id": SID_A, "index": 0, "step": request("GET", "/x"),
                                            "points": {}})["error"]["code"], -32000)
        self.assertIn("error", self.send("begin", {"scenario_id": SID_A, "step_count": 0}))
        self.call("begin", {"scenario_id": SID_A, "step_count": 2})
        self.assertEqual(self.send("begin", {"scenario_id": SID_B, "step_count": 1})["error"]["code"], -32000)
        self.assertEqual(self.send("step", {"scenario_id": SID_A, "index": 1, "step": request("GET", "/x"),
                                            "points": {}})["error"]["code"], -32000)
        self.assertEqual(self.send("step", {"scenario_id": SID_B, "index": 0, "step": request("GET", "/x"),
                                            "points": {}})["error"]["code"], -32000)

    def test_shutdown_exits(self):
        self.initialize()
        self.call("begin", {"scenario_id": SID_A, "step_count": 2})
        self.step(SID_A, 0, request("POST", "/items"))
        self.assertIsNone(self.call("shutdown", {}))
        self.assertEqual(self.process.wait(10), 0)


if __name__ == "__main__":
    unittest.main()
