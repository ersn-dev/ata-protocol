"""Unit tests of the Python function driver, run as a subprocess over its NDJSON channel.

python3 -m unittest discover -s drivers/python-function/tests -p 'test_driver.py'
"""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
DRIVER_DIR = os.path.dirname(HERE)
DRIVER = os.path.join(DRIVER_DIR, "driver.py")
sys.setrecursionlimit(10000)  # the nesting-floor test builds 1024-deep values

SAMPLE = textwrap.dedent(
    """
    import os
    import sys

    print("import-time noise")


    class Custom(Exception):
        pass


    NOT_CALLABLE = 3


    def add(a, b=10):
        return a + b


    def append_one(xs):
        print("appended")
        xs.append(1)
        return len(xs)


    def mutate_then_raise(xs):
        xs.append(2)
        print("before")
        raise ValueError("bad")


    def custom():
        raise Custom("x")


    def shout():
        print("h\\u00e9llo \\U0001f600")
        sys.stdout.write("no newline")


    def fd_write():
        os.write(1, b"raw fd write\\n")


    def touch(*, opts):
        opts["seen"] = True
        return len(opts)


    def pid():
        return os.getpid()


    def echo(x):
        return x


    def floats():
        return [1.5, -0.0, float("nan"), float("inf"), float("-inf"), 1e21, 100.0, 1e-7]


    def driver_importable():
        import importlib.util
        return importlib.util.find_spec("driver") is not None


    def big():
        return [2 ** 53 - 1, 2 ** 53, -(2 ** 64)]


    def blob():
        return b"\\x00\\xff"


    def a_set():
        return {3, 1, 2}


    def a_tuple():
        return (1, "a")


    def wide_extension_values():
        return ({"wide": [-(2 ** 54), 1e300, -0.0, float("inf")]}, {float.fromhex("0x1.0000000000001p+53")})


    def int_keys():
        return {2: "b", 1: "a"}


    def exits():
        raise SystemExit(3)


    def huge():
        return 10 ** 5000


    def nan_set():
        return {float("nan"), float("nan")}
    """
)

# A codec that breaks the ABI on purpose: its output and call_args shapes must become failures.
# It extends the driver's published default codec, as codecs outside the driver directory do.
BAD_CODEC = textwrap.dedent(
    """
    import ata_python_function_codec as _default

    from_value = _default.from_value
    error_kind = _default.error_kind


    def to_value(obj):
        if obj == "non-str key":
            return {1: 2}
        if obj == "opaque-wide":
            return {"$x-test": {"$list": [{"$float": 1e300}]}}
        if obj == "opaque-safe":
            return {"$x-test": {"$list": [{"$float": 1.5}, {"$int": "12"}, {"native": "kept"}]}}
        if obj == "surrogate":
            return {"$x-test": {"\\ud800": "bad key"}}
        if obj == "too deep":
            deep = 0
            for _ in range(100000):
                deep = [deep]
            return deep
        return _default.to_value(obj)


    def call_args(fn, args, kwargs):
        if fn.__name__ == "touch":
            return [], "not a mapping"
        return args, kwargs
    """
)


def load_default_codec():
    import importlib.util

    spec = importlib.util.spec_from_file_location("test_default_codec", os.path.join(DRIVER_DIR, "codecs", "default.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def digest(n):
    return "sha256:" + hashlib.sha256(str(n).encode()).hexdigest()


def call(fn, args=(), kwargs=None, components=("result",), points=None):
    entries = [["fn", fn], ["args", list(args)]]
    if kwargs is not None:
        entries.append(["kwargs", {"$map": [[k, v] for k, v in kwargs.items()]}])
    if points is None:
        points = {"after-call": {"after_step": 0, "components": list(components)}}
    return {"steps": [{"action": "call", "input": {"$map": entries}}], "points": points}


def strict_loads(text):
    def pairs(items):
        out = {}
        for k, v in items:
            assert k not in out, f"duplicate member {k}"
            out[k] = v
        return out

    return json.loads(text, object_pairs_hook=pairs)


class Session:
    def __init__(self, root, driver=DRIVER):
        env = dict(os.environ, PYTHONHASHSEED="0", PYTHONDONTWRITEBYTECODE="1")
        self.stderr = tempfile.TemporaryFile()
        self.proc = subprocess.Popen(
            [sys.executable, driver],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
            env=env,
            cwd=root,
        )
        self.next_id = 0

    def send_raw(self, data):
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def read_line(self):
        line = self.proc.stdout.readline()
        assert line.endswith(b"\n"), f"driver gave {line!r}; stderr: {self.log()}"
        return line

    def raw(self, data):
        self.send_raw(data)
        return strict_loads(self.read_line())

    def request(self, method, params=None):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        reply = self.raw(json.dumps(message).encode() + b"\n")
        assert reply["id"] == self.next_id, reply
        return reply

    def log(self):
        self.stderr.seek(0)
        return self.stderr.read().decode("utf-8", "replace")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()
        self.proc.stdin.close()
        self.proc.stdout.close()
        self.stderr.close()


class DriverTest(unittest.TestCase):
    codec = None

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        with open(os.path.join(cls.tmp.name, "sample.py"), "w", encoding="utf-8") as f:
            f.write(SAMPLE)
        with open(os.path.join(cls.tmp.name, "bad_codec.py"), "w", encoding="utf-8") as f:
            f.write(BAD_CODEC)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def setUp(self):
        self.session = Session(self.tmp.name)
        self.addCleanup(self.session.close)

    def init_params(self):
        slots = {"module": "sample", "import_root": os.path.relpath(self.tmp.name, DRIVER_DIR)}
        files = {"python-function": DRIVER}
        if self.codec:
            slots["value_codec"] = "value-codec"
            files["value-codec"] = self.codec
        bindings = {"files": files, "lock_files": {}, "artifacts": {}}
        return {
            "protocols": ["ata-driver-batch/0"],
            "side": "original",
            "root": DRIVER_DIR,
            "slots": slots,
            "bindings": bindings,
        }

    def initialize(self):
        reply = self.session.request("initialize", self.init_params())
        self.assertIn("result", reply, reply)
        return reply["result"]

    def execute(self, *bodies):
        reply = self.session.request(
            "execute", {"scenarios": [{"scenario_id": digest(i), "body": b} for i, b in enumerate(bodies)]}
        )
        self.assertIn("result", reply, reply)
        return reply["result"]

    def observe(self, body):
        result = self.execute(body)
        self.assertEqual(result["failures"], [], result)
        self.assertEqual(len(result["observations"]), 1)
        return result["observations"][0]["observation"]

    def fails(self, body):
        result = self.execute(body)
        self.assertEqual(result["observations"], [])
        self.assertEqual(len(result["failures"]), 1)
        self.assertEqual(result["failures"][0]["scenario_id"], digest(0))
        return result["failures"][0]["reason"]


class ProtocolTest(DriverTest):
    def test_program_cannot_import_driver_internals_even_through_a_symlink(self):
        self.initialize()
        self.assertEqual(self.observe(call("driver_importable")), {"result": {"ok": False}})
        if os.name == "nt":
            return  # creating symlinks needs a privilege on Windows
        # A tool may vendor the driver as a symlink: Python then puts the link target's
        # directory, not the link's, on sys.path.
        with tempfile.TemporaryDirectory() as vendor:
            link = os.path.join(vendor, "python-function")
            os.symlink(DRIVER_DIR, link)
            self.session = Session(self.tmp.name, os.path.join(link, "driver.py"))
            self.addCleanup(self.session.close)
            self.initialize()
            self.assertEqual(self.observe(call("driver_importable")), {"result": {"ok": False}})

    def test_batch_wire_transcript(self):
        fixture = Path(__file__).resolve().parent / "fixtures" / "driver-session"
        with (fixture / "session.requests.ndjson").open("rb") as stream:
            requests = list(stream)
        with (fixture / "session.responses.ndjson").open("rb") as stream:
            replies = list(stream)
        self.assertEqual(len(requests), 3)
        with ThreadPoolExecutor(max_workers=1) as reader:
            for request, reply in zip(requests, replies, strict=True):
                self.assertTrue(request.endswith(b"\n"))
                self.assertTrue(reply.endswith(b"\n"))
                expected = strict_loads(reply)
                if isinstance(expected["result"], dict) and expected["result"].get("x-pid") == "$pid":
                    expected["result"]["x-pid"] = self.session.proc.pid
                data = request.replace(b'"$root"', json.dumps(str(fixture)).encode())
                response = reader.submit(self.session.raw, data)
                try:
                    actual = response.result(timeout=10)
                except TimeoutError:
                    self.session.proc.kill()
                    self.session.proc.wait()
                    self.fail(f"Timed out waiting for a complete driver reply to {request!r}")
                self.assertEqual(
                    json.dumps(actual, sort_keys=True, allow_nan=False),
                    json.dumps(expected, sort_keys=True, allow_nan=False),
                )
        self.assertEqual(self.session.proc.wait(timeout=10), 0, self.session.log())
        self.assertEqual(self.session.proc.stdout.read(), b"")

    def test_initialize_and_shutdown(self):
        result = self.initialize()
        self.assertEqual(result["protocol"], "ata-driver-batch/0")
        self.assertEqual(result["execution"], "batch")
        self.assertEqual(result["observations"], ["result", "args_after", "x-kwargs-after", "stdout"])
        self.assertEqual(result["x-pid"], self.session.proc.pid)
        reply = self.session.request("shutdown", {})
        self.assertIsNone(reply["result"])
        self.assertEqual(self.session.proc.wait(timeout=10), 0)

    def test_parse_errors_keep_the_session(self):
        for data in (b"{not json\n", b"\xff\n", b'{"a": NaN}\n'):
            reply = self.session.raw(data)
            self.assertIsNone(reply["id"])
            self.assertEqual(reply["error"]["code"], -32700)
        self.initialize()

    def test_unechoable_request_ids_do_not_close_the_session(self):
        for token in (b"9007199254740992", rb'"\ud800"'):
            reply = self.session.raw(b'{"jsonrpc":"2.0","id":' + token + b',"method":"shutdown","params":{}}\n')
            self.assertEqual((reply["id"], reply["error"]["code"]), (None, -32600))
        self.initialize()

    def test_float_tag_in_metadata_does_not_exempt_its_number(self):
        self.initialize()
        body = call("echo", [{"$float": 1e300}])
        body["steps"][0]["x-test"] = {"nested": [{"$float": 1e300}]}
        self.assertIn("beyond 2^53-1", self.fails(body))
        del body["steps"][0]["x-test"]
        self.assertEqual(self.observe(body)["result"]["ok"], {"$float": 1e300})

    def test_duplicate_members_rejected(self):
        dup_envelope = b'{"jsonrpc":"2.0","id":1,"id":2,"method":"shutdown","params":{}}\n'
        self.assertEqual(self.session.raw(dup_envelope)["error"]["code"], -32700)
        self.initialize()
        body = json.dumps(call("echo", [{"$int": "1"}]))
        dup_value = body.replace('{"$int": "1"}', '{"$int": "1", "$int": "2"}')
        line = '{"jsonrpc":"2.0","id":9,"method":"execute","params":{"scenarios":[{"scenario_id":"%s","body":%s}]}}\n'
        reply = self.session.raw((line % (digest(0), dup_value)).encode())
        self.assertEqual(reply["error"]["code"], -32700)
        self.assertIsNone(reply["id"])

    def test_request_errors(self):
        s = self.session
        self.assertEqual(s.request("execute", {"scenarios": []})["error"]["code"], -32000)
        self.assertEqual(s.request("nope", {})["error"]["code"], -32601)
        self.assertEqual(s.request("initialize", {"protocols": ["other/1"]})["error"]["code"], -32602)
        bad = s.raw(b'{"jsonrpc":"1.0","id":5,"method":"shutdown"}\n')
        self.assertEqual((bad["id"], bad["error"]["code"]), (5, -32600))
        self.assertEqual(s.raw(b"[1]\n")["error"]["code"], -32600)
        self.initialize()
        self.assertEqual(s.request("initialize", self.init_params())["error"]["code"], -32000)
        self.assertEqual(s.request("execute", {"scenarios": [{"body": {}}]})["error"]["code"], -32602)
        s.send_raw(b'{"jsonrpc":"2.0","method":"shutdown","params":{}}\n')  # notification: no reply
        self.assertEqual(self.execute()["observations"], [])

    def test_import_failure_is_an_rpc_error(self):
        params = self.init_params()
        params["slots"]["module"] = "no_such_module_here"
        self.assertEqual(self.session.request("initialize", params)["error"]["code"], -32001)

    def test_bindings_are_validated(self):
        cases = []
        params = self.init_params()
        del params["bindings"]
        cases.append(params)
        params = self.init_params()
        params["bindings"]["files"]["relative"] = "codecs/default.py"
        cases.append(params)
        params = self.init_params()
        del params["bindings"]["artifacts"]
        cases.append(params)
        params = self.init_params()
        params["slots"]["value_codec"] = "unbound"
        cases.append(params)
        params = self.init_params()
        params["slots"]["value_codec"] = "codecs/default.py"
        cases.append(params)
        params = self.init_params()
        params["slots"]["observations"] = ["result", "x-unknown"]
        cases.append(params)
        for bad_bindings in (
            {"extra": {}},
            {"x-extra": {}},
            {"original_files": []},
            {"shared_files": "nope"},
            {"original_files": {"Bad Name": DRIVER}},
            {"shared_files": {"Bad Name": DRIVER}},
            {"original_files": {"src": "relative/path"}},
            {"shared_files": {"data": "relative/path"}},
            {"original_files": {"src": ""}},
            {"shared_files": {"data": ""}},
            {"original_files": {"src": DRIVER + "\x00bad"}},
            {"shared_files": {"data": DRIVER + "\x00bad"}},
            {"ignored_names": {}},
            {"ignored_names": "__pycache__"},
            {"ignored_names": ["__pycache__", 1]},
            {"ignored_names": [None]},
        ):
            params = self.init_params()
            params["bindings"].update(bad_bindings)
            cases.append(params)
        for params in cases:
            self.assertEqual(self.session.request("initialize", params)["error"]["code"], -32602, params)
        params = self.init_params()
        params["slots"]["observations"] = ["result", "stdout"]
        params["bindings"]["original_files"] = {"src": DRIVER_DIR}
        params["bindings"]["shared_files"] = {"data": DRIVER}
        params["bindings"]["ignored_names"] = ["__pycache__", ".venv"]
        self.assertIn("result", self.session.request("initialize", params))

    def test_bindings_accept_empty_optional_members(self):
        params = self.init_params()
        params["bindings"]["original_files"] = {}
        params["bindings"]["shared_files"] = {}
        params["bindings"]["ignored_names"] = []
        self.assertIn("result", self.session.request("initialize", params))

    def test_noise_outside_calls_stays_off_the_channel(self):
        self.initialize()
        obs = self.observe(call("fd_write", components=("result", "stdout")))
        self.assertEqual(obs, {"result": {"ok": None}, "stdout": {"$bytes": ""}})
        self.session.request("shutdown", {})
        self.session.proc.wait(timeout=10)
        self.assertIn("import-time noise", self.session.log())
        self.assertIn("raw fd write", self.session.log())

    def test_batch_runs_in_one_process_in_order(self):
        pid = self.initialize()["x-pid"]
        result = self.execute(call("pid"), call("add", [1, 2]), call("pid"))
        self.assertEqual(result["failures"], [])
        self.assertEqual([o["scenario_id"] for o in result["observations"]], [digest(i) for i in range(3)])
        oks = [o["observation"]["result"]["ok"] for o in result["observations"]]
        self.assertEqual(oks, [pid, 3, pid])
        self.assertEqual(result["observations"][0]["schema"], "urn:ata-protocol:schema:scenario:0")

    def test_scenario_id_is_echoed(self):
        self.initialize()
        sid = "sha256:" + "ab" * 32
        reply = self.session.request("execute", {"scenarios": [{"scenario_id": sid, "body": call("add", [1])}]})
        self.assertEqual(reply["result"]["observations"][0]["scenario_id"], sid)


class CallTest(DriverTest):
    ALL = ("result", "args_after", "stdout", "x-kwargs-after")

    def setUp(self):
        super().setUp()
        self.initialize()

    def test_print_is_captured_not_leaked(self):
        obs = self.observe(call("append_one", [[0]], components=self.ALL))
        self.assertEqual(
            obs,
            {
                "result": {"ok": 2},
                "args_after": [[0, 1]],
                "stdout": {"$bytes": "YXBwZW5kZWQK"},
                "x-kwargs-after": {"$map": []},
            },
        )

    def test_stdout_is_utf8_without_normalization(self):
        obs = self.observe(call("shout", components=("stdout",)))
        import base64

        text = base64.b64decode(obs["stdout"]["$bytes"]).decode("utf-8")
        self.assertEqual(text, "h\u00e9llo \U0001f600\nno newline")

    def test_exception_is_an_observation_with_effects(self):
        obs = self.observe(call("mutate_then_raise", [[0]], components=self.ALL))
        self.assertEqual(
            obs["result"], {"error": {"kind": "error", "message": "bad", "native": "ValueError"}}
        )
        self.assertEqual(obs["args_after"], [[0, 2]])
        self.assertEqual(obs["stdout"], {"$bytes": "YmVmb3JlCg=="})

    def test_custom_and_system_exit(self):
        obs = self.observe(call("custom"))
        self.assertEqual(obs["result"]["error"]["native"], "sample.Custom")
        self.assertEqual(obs["result"]["error"]["kind"], "error")
        obs = self.observe(call("exits"))
        self.assertEqual(obs["result"]["error"]["kind"], "error")
        self.assertEqual(obs["result"]["error"]["native"], "SystemExit")

    def test_custom_codec_can_emit_extension_error_kind(self):
        custom_codec = os.path.join(self.tmp.name, "custom_kind_codec.py")
        with open(custom_codec, "w", encoding="utf-8") as f:
            f.write(
                "import ata_python_function_codec as _default\n"
                "to_value = _default.to_value\n"
                "from_value = _default.from_value\n"
                "def error_kind(exc):\n"
                "    return 'x-custom' if type(exc).__name__ == 'Custom' else 'error'\n"
            )
        session = Session(self.tmp.name)
        self.addCleanup(session.close)
        init = session.request(
            "initialize",
            {
                "protocols": ["ata-driver-batch/0"],
                "side": "original",
                "root": DRIVER_DIR,
                "slots": {
                    "module": "sample",
                    "import_root": os.path.relpath(self.tmp.name, DRIVER_DIR),
                    "value_codec": "value-codec",
                },
                "bindings": {
                    "files": {"python-function": DRIVER, "value-codec": custom_codec},
                    "lock_files": {},
                    "artifacts": {},
                },
            },
        )
        self.assertIn("result", init, init)
        reply = session.request("execute", {"scenarios": [{"scenario_id": digest(0), "body": call("custom")}]})
        obs = reply["result"]["observations"][0]["observation"]
        self.assertEqual(obs["result"]["error"], {"kind": "x-custom", "message": "x", "native": "sample.Custom"})

    def test_function_call_conformance_invalid_calls_are_failures(self):
        repo_root = Path(DRIVER_DIR).resolve().parents[1]
        cases = json.loads((repo_root / "conformance" / "function-call" / "cases.json").read_text(encoding="utf-8"))
        for vector in cases["calls"]:
            if not vector["valid"]:
                with self.subTest(vector["name"]):
                    self.assertTrue(self.fails(vector["body"]))

    def test_kwargs_after(self):
        obs = self.observe(call("touch", kwargs={"opts": {"$map": []}}, components=("result", "x-kwargs-after")))
        self.assertEqual(obs["result"], {"ok": 1})
        self.assertEqual(obs["x-kwargs-after"], {"$map": [["opts", {"$map": [["seen", True]]}]]})

    def test_components_exactly_as_declared(self):
        points = {
            "only-out": {"after_step": 0, "components": ["stdout"]},
            "both": {"after_step": 0, "components": ["args_after", "result"]},
        }
        result = self.execute(call("append_one", [[5]], points=points))
        self.assertEqual([o["point"] for o in result["observations"]], ["only-out", "both"])
        self.assertEqual(set(result["observations"][0]["observation"]), {"stdout"})
        self.assertEqual(result["observations"][1]["observation"], {"args_after": [[5, 1]], "result": {"ok": 2}})

    def test_unrunnable_scenarios_are_failures(self):
        bad_action = call("add", [1])
        bad_action["steps"][0]["action"] = "poke"
        bodies = {
            "unknown export": call("missing"),
            "not callable": call("NOT_CALLABLE"),
            "unknown action": bad_action,
            "component": call("add", [1], components=("result", "x-heap")),
            "after_step": call("add", [1], points={"p": {"after_step": 1, "components": ["result"]}}),
            "float short form": call("echo", [1.5]),
            "extension tag": call("echo", [{"$x-foo": 1}]),
            "unhashable key": call("echo", [{"$map": [[[1], 2]]}]),
            "unrepresentable result": call("a_set"),
            "bad bytes": call("echo", [{"$bytes": "YQ"}]),
        }
        for label, body in bodies.items():
            with self.subTest(label):
                self.assertTrue(self.fails(body))
        result = self.execute(call("missing"), call("add", [1]))
        self.assertEqual([f["scenario_id"] for f in result["failures"]], [digest(0)])
        self.assertEqual([o["scenario_id"] for o in result["observations"]], [digest(1)])

    def test_canonical_values(self):
        obs = self.observe(call("floats"))
        self.assertEqual(
            obs["result"]["ok"],
            [{"$float": 1.5}, {"$float": "-0"}, {"$float": "NaN"}, {"$float": "inf"}, {"$float": "-inf"},
             {"$float": 1e21}, {"$float": 100}, {"$float": 1e-7}],
        )
        self.assertEqual(
            self.observe(call("big"))["result"]["ok"],
            [9007199254740991, {"$int": "9007199254740992"}, {"$int": "-18446744073709551616"}],
        )
        self.assertEqual(self.observe(call("blob"))["result"]["ok"], {"$bytes": "AP8="})
        self.assertEqual(self.observe(call("int_keys"))["result"]["ok"], {"$map": [[2, "b"], [1, "a"]]})
        tagged = [{"$int": "5"}, {"$string": "s"}, {"$list": [{"$null": None}]}, {"$float": 2}, {"$bool": True}]
        self.assertEqual(self.observe(call("echo", [tagged]))["result"]["ok"], [5, "s", [None], {"$float": 2}, True])

    def test_wire_text_is_rfc8785(self):
        self.session.send_raw(
            json.dumps(
                {"jsonrpc": "2.0", "id": 77, "method": "execute",
                 "params": {"scenarios": [{"scenario_id": digest(0), "body": call("floats")}]}}
            ).encode() + b"\n"
        )
        line = self.session.read_line().decode()
        self.assertTrue(line.startswith('{"id":77,"jsonrpc":"2.0","result":{"failures":[],"observations":[{'))
        self.assertIn('{"$float":1e+21},{"$float":100},{"$float":1e-7}', line)

    def test_nesting_floor(self):
        deep = 0
        for _ in range(1024):
            deep = [deep]
        self.assertEqual(self.observe(call("echo", [deep]))["result"]["ok"], deep)

    def test_integers_beyond_4300_digits(self):
        self.assertEqual(self.observe(call("huge"))["result"]["ok"], {"$int": "1" + "0" * 5000})
        digits = "9" * 6000
        self.assertEqual(self.observe(call("echo", [{"$int": digits}]))["result"]["ok"], {"$int": digits})


class BrokenCodecTest(DriverTest):
    def setUp(self):
        self.codec = os.path.join(self.tmp.name, "bad_codec.py")
        super().setUp()
        self.initialize()

    def test_codec_output_errors_are_failures(self):
        result = self.execute(call("echo", ["non-str key"]), call("echo", ["too deep"]), call("add", [1, 2]))
        self.assertEqual([f["scenario_id"] for f in result["failures"]], [digest(0), digest(1)])
        self.assertEqual([o["observation"]["result"] for o in result["observations"]], [{"ok": 3}])

    def test_opaque_codec_payloads_are_only_plain_json(self):
        self.assertIn("beyond 2^53-1", self.fails(call("echo", ["opaque-wide"])))
        self.assertIn("surrogate", self.fails(call("echo", ["surrogate"])))
        self.assertEqual(self.observe(call("echo", ["opaque-safe"]))["result"]["ok"], {
            "$x-test": {"$list": [{"$float": 1.5}, {"$int": "12"}, {"native": "kept"}]},
        })

    def test_malformed_call_args_is_a_failure(self):
        reason = self.fails(call("touch", kwargs={"opts": {"$map": []}}))
        self.assertIn("call_args", reason)


class CanonicalWriterTest(unittest.TestCase):
    """RFC 8785 vectors against the driver's own writer (codecs/default.py)."""

    @classmethod
    def setUpClass(cls):
        cls.codec = load_default_codec()

    def test_rfc8785_numbers(self):
        # RFC 8785 Appendix B: IEEE 754 bit pattern -> ECMAScript text.
        vectors = {
            0x0000000000000000: "0",
            0x8000000000000000: "0",
            0x0000000000000001: "5e-324",
            0x8000000000000001: "-5e-324",
            0x7FEFFFFFFFFFFFFF: "1.7976931348623157e+308",
            0xFFEFFFFFFFFFFFFF: "-1.7976931348623157e+308",
            0x4340000000000000: "9007199254740992",
            0xC340000000000000: "-9007199254740992",
            0x4430000000000000: "295147905179352830000",
            0x44B52D02C7E14AF5: "9.999999999999997e+22",
            0x44B52D02C7E14AF6: "1e+23",
            0x44B52D02C7E14AF7: "1.0000000000000001e+23",
            0x444B1AE4D6E2EF4E: "999999999999999700000",
            0x444B1AE4D6E2EF4F: "999999999999999900000",
            0x444B1AE4D6E2EF50: "1e+21",
            0x3EB0C6F7A0B5ED8C: "9.999999999999997e-7",
            0x3EB0C6F7A0B5ED8D: "0.000001",
            0x41B3DE4355555553: "333333333.3333332",
            0x41B3DE4355555554: "333333333.33333325",
            0x41B3DE4355555555: "333333333.3333333",
            0x41B3DE4355555556: "333333333.3333334",
            0x41B3DE4355555557: "333333333.33333343",
            0xBECBF647612F3696: "-0.0000033333333333333333",
            0x43143FF3C1CB0959: "1424953923781206.2",
        }
        import struct

        for bits, text in vectors.items():
            with self.subTest(hex(bits)):
                x = struct.unpack(">d", bits.to_bytes(8, "big"))[0]
                self.assertEqual(self.codec.es_number(x), text)
        for x in (float("nan"), float("inf"), float("-inf")):
            with self.assertRaises(ValueError):
                self.codec.canonical_text(x)

    def test_rfc8785_document(self):
        # RFC 8785 section 3.2.4 example input and its canonical output.
        source = (
            '{"numbers": [333333333.33333329, 1E30, 4.50, 2e-3, 0.000000000000000000000000001],'
            ' "string": "\\u20ac$\\u000F\\u000aA\'\\u0042\\u0022\\u005c\\\\\\"\\/",'
            ' "literals": [null, true, false]}'
        )
        expected = (
            '{"literals":[null,true,false],"numbers":[333333333.3333333,1e+30,4.5,0.002,1e-27],'
            '"string":"\u20ac$\\u000f\\nA\'B\\"\\\\\\\\\\"/"}'
        )
        self.assertEqual(self.codec.canonical_text(json.loads(source)), expected)

    def test_rfc8785_member_order(self):
        # RFC 8785 section 3.2.3: sorted by UTF-16 code units, so U+1F600 precedes U+FB33.
        keys = ["\u20ac", "\r", "\ufb33", "1", "\U0001f600", "\u0080", "\u00f6"]
        text = self.codec.canonical_text({k: i for i, k in enumerate(keys)})
        order = [k for k, _ in json.loads(text, object_pairs_hook=list)]
        self.assertEqual(order, ["\r", "1", "\u0080", "\u00f6", "\u20ac", "\U0001f600", "\ufb33"])

    def test_non_string_member_name_is_a_type_error(self):
        with self.assertRaises(TypeError):
            self.codec.canonical_text({1: 2, "a": 3})


class RustAnythingCodecTest(DriverTest):
    codec = os.path.join(DRIVER_DIR, "codecs", "rust_anything.py")
    UNDEFINED = {"$x-rust-anything-undefined": True}

    def setUp(self):
        super().setUp()
        self.initialize()

    def test_trailing_undefined_is_omitted(self):
        obs = self.observe(call("add", [1, self.UNDEFINED], components=("result", "args_after")))
        self.assertEqual(obs, {"result": {"ok": 11}, "args_after": [1, self.UNDEFINED]})

    def test_undefined_at_required_position_is_none(self):
        obs = self.observe(call("echo", [self.UNDEFINED]))
        self.assertEqual(obs["result"], {"ok": None})

    def test_nested_undefined_is_unrunnable(self):
        self.fails(call("echo", [[self.UNDEFINED]]))

    def test_extension_values(self):
        self.assertEqual(self.observe(call("a_set"))["result"]["ok"], {"$x-rust-anything-set": [1, 2, 3]})
        self.assertEqual(self.observe(call("a_tuple"))["result"]["ok"], {"$x-rust-anything-tuple": [1, "a"]})
        tup = {"$x-rust-anything-tuple": [1, {"$x-rust-anything-set": ["b", "a"]}]}
        self.assertEqual(
            self.observe(call("echo", [tup]))["result"]["ok"],
            {"$x-rust-anything-tuple": [1, {"$x-rust-anything-set": ["a", "b"]}]},
        )

    def test_wide_floats_in_tuple_and_set_payloads(self):
        expected = {"$x-rust-anything-tuple": [
            {"$map": [["wide", [
                {"$int": "-18014398509481984"},
                {"$x-rust-anything-float": "0x1.7e43c8800759cp+996"},
                {"$float": "-0"},
                {"$float": "inf"},
            ]]]},
            {"$x-rust-anything-set": [{"$x-rust-anything-float": "0x1.0000000000001p+53"}]},
        ]}
        self.assertEqual(self.observe(call("wide_extension_values"))["result"]["ok"], expected)
        self.assertEqual(self.observe(call("echo", [expected]))["result"]["ok"], expected)
        legacy = {"$x-rust-anything-tuple": [{"$float": 1e300}]}
        self.assertIn("beyond 2^53-1", self.fails(call("echo", [legacy])))

    def test_error_kind_is_neutral_and_native_is_class_name(self):
        error = self.observe(call("custom"))["result"]["error"]
        self.assertEqual((error["kind"], error["native"]), ("error", "sample.Custom"))

    def test_distinct_nan_objects_in_a_set_are_unrepresentable(self):
        self.assertIn("encode as", self.fails(call("nan_set")))
        self.assertEqual(
            self.observe(call("echo", [{"$x-rust-anything-set": [{"$float": "NaN"}]}]))["result"]["ok"],
            {"$x-rust-anything-set": [{"$float": "NaN"}]},
        )


if __name__ == "__main__":
    unittest.main()
