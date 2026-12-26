#!/usr/bin/env python3
"""ATA Python function driver: `ata-driver-batch/0` over NDJSON JSON-RPC 2.0 on stdin/stdout.

Protocol: ADR-018 (`docs/spec/tool-protocol.md`); scenario and observation records: ADR-016;
usage and slots: README.md. Standard library only.
"""

import base64
import contextlib
import importlib
import importlib.util
import io
import json
import os
import re
import sys

PROTOCOL = "ata-driver-batch/0"
NAME = "python-function"
VERSION = "0.1.0"
SCHEMA = "urn:ata-protocol:schema:scenario:0"
COMPONENTS = ("result", "args_after", "x-kwargs-after", "stdout")
SIDES = ("original", "target")
SLOTS = ("module", "import_root", "value_codec", "observations")
BINDING_MAPS = ("files", "lock_files", "artifacts")
OPTIONAL_BINDING_MAPS = ("original_files", "shared_files")
OPTIONAL_BINDINGS = OPTIONAL_BINDING_MAPS + ("ignored_names",)
CODEC_FUNCTIONS = ("to_value", "from_value", "error_kind")

PARSE_ERROR = -32700
INVALID_REQUEST = -32600
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
SESSION_STATE = -32000
INFRASTRUCTURE = -32001

_NAME = re.compile(r"[a-z0-9][a-z0-9._-]*")
_EXTENSION = re.compile(r"x-[a-z0-9][a-z0-9._-]*")
_DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
_HERE = os.path.dirname(os.path.abspath(__file__))


def _load_file(path, module_name):
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None:
        raise ImportError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_DEFAULT_CODEC = _load_file(os.path.join(_HERE, "codecs", "default.py"), "ata_python_function_codec")
# Codec ABI: a value codec extends the default with `import ata_python_function_codec`.
sys.modules[_DEFAULT_CODEC.__name__] = _DEFAULT_CODEC
canonical_text = _DEFAULT_CODEC.canonical_text
_check_json = _DEFAULT_CODEC.check_json
_SAFE_INT = _DEFAULT_CODEC.SAFE_INT
_SURROGATE = re.compile("[\ud800-\udfff]")


# -- strict reader ---------------------------------------------------------------------------


class _DuplicateMember(ValueError):
    pass


def _object(pairs):
    out = {}
    for key, value in pairs:
        if key in out:
            raise _DuplicateMember(f"duplicate member {key!r}")
        out[key] = value
    return out


def _constant(name):
    raise ValueError(f"{name} is not JSON")


def _integer(token):
    # `-0` is not an integer value (ADR-015); as a float it is rejected wherever it lands.
    return -0.0 if token == "-0" else int(token)


_DECODER = json.JSONDecoder(
    object_pairs_hook=_object, parse_constant=_constant, parse_int=_integer, parse_float=float, strict=True
)


# -- errors -----------------------------------------------------------------------------------


class RpcError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


class Unrunnable(Exception):
    """The driver cannot run this scenario at all: a `failures` entry."""


def _is_name(text, pattern=_NAME):
    return isinstance(text, str) and pattern.fullmatch(text) is not None


def _check_members(obj, allowed, what, exc=Unrunnable):
    for key, payload in obj.items():
        if key in allowed:
            continue
        if not _is_name(key, _EXTENSION):
            raise exc(f"unknown {what} member {key!r}")
        try:
            _check_json(payload)
        except (ValueError, RecursionError) as err:
            raise exc(f"invalid {what} member {key!r}: {err}") from None


def _params_error(message):
    return RpcError(INVALID_PARAMS, message)


def _plain_message(exc):
    try:
        text = str(exc)
    except Exception:  # noqa: BLE001 - a broken __str__ only loses the optional message
        return None
    return _SURROGATE.sub("\ufffd", text)


# -- driver ----------------------------------------------------------------------------------


class Driver:
    def __init__(self):
        self.codec = None
        self.module = None
        self.finished = False

    def handle(self, line):
        """One request line -> reply text, or None for a notification."""
        try:
            message = _DECODER.decode(line.decode("utf-8"))
        except (ValueError, RecursionError) as exc:
            return _error_text(None, PARSE_ERROR, f"parse error: {exc}")
        if not isinstance(message, dict):
            return _error_text(None, INVALID_REQUEST, "a request is one JSON object")
        rid = message.get("id")
        if not _echoable_id(rid):
            return _error_text(None, INVALID_REQUEST, "id must be a string, an integer within 2^53-1 or null")
        unknown = set(message) - {"jsonrpc", "method", "params", "id"}
        if message.get("jsonrpc") != "2.0" or not isinstance(message.get("method"), str) or unknown:
            return _error_text(rid, INVALID_REQUEST, "not a JSON-RPC 2.0 request")
        if "id" not in message:
            return None
        params = message.get("params", {})
        try:
            if not isinstance(params, dict):
                raise _params_error("params must be an object")
            method = {"initialize": self.initialize, "execute": self.execute, "shutdown": self.shutdown}.get(
                message["method"]
            )
            if method is None:
                raise RpcError(METHOD_NOT_FOUND, f"unknown method {message['method']!r}")
            return method(rid, params)
        except RpcError as exc:
            return _error_text(rid, exc.code, exc.message)

    def initialize(self, rid, params):
        if self.module is not None:
            raise RpcError(SESSION_STATE, "already initialized")
        _check_members(params, ("protocols", "side", "root", "slots", "bindings"), "initialize", _params_error)
        protocols, side, root, slots, bindings = (
            params.get(k) for k in ("protocols", "side", "root", "slots", "bindings")
        )
        if not isinstance(protocols, list) or PROTOCOL not in protocols:
            raise _params_error(f"protocols must include {PROTOCOL}")
        if side not in SIDES:
            raise _params_error("side must be original or target")
        if not isinstance(root, str) or not os.path.isabs(root) or not os.path.isdir(root):
            raise _params_error("root must be an absolute directory")
        if not isinstance(slots, dict):
            raise _params_error("slots must be an object")
        _check_members(slots, SLOTS, "slot", _params_error)
        files = _bindings(bindings)
        if not _is_nonempty(slots.get("module")):
            raise _params_error("slot module must be a non-empty string")
        if "import_root" in slots and not _is_nonempty(slots["import_root"]):
            raise _params_error("slot import_root must be a non-empty string")
        codec_key = slots.get("value_codec")
        if "value_codec" in slots and not (isinstance(codec_key, str) and codec_key in files):
            raise _params_error("slot value_codec must name a key of bindings.files")
        if "observations" in slots:
            observations = slots["observations"]
            if (
                not isinstance(observations, list)
                or not all(isinstance(name, str) for name in observations)
                or len(set(observations)) != len(observations)
            ):
                raise _params_error("slot observations must be an array of distinct names")
            unsupported = [name for name in observations if name not in COMPONENTS]
            if unsupported:
                raise _params_error(f"unsupported observations {', '.join(map(repr, unsupported))}")
        try:
            codec = _DEFAULT_CODEC
            if "value_codec" in slots:
                codec = _load_file(files[slots["value_codec"]], "ata_python_function_value_codec")
            missing = [f for f in CODEC_FUNCTIONS if not callable(getattr(codec, f, None))]
            if missing:
                raise ImportError(f"value codec lacks {', '.join(missing)}")
            if "import_root" in slots:
                sys.path.insert(0, os.path.normpath(os.path.join(root, slots["import_root"])))
            module = importlib.import_module(slots["module"])
        except KeyboardInterrupt:
            raise
        except BaseException as exc:  # noqa: BLE001 - any import failure is infrastructure trouble
            raise RpcError(INFRASTRUCTURE, f"cannot load: {type(exc).__name__}: {_plain_message(exc)}") from None
        self.codec, self.module = codec, module
        return _reply_text(
            rid,
            {
                "protocol": PROTOCOL,
                "name": NAME,
                "version": VERSION,
                "execution": "batch",
                "observations": list(COMPONENTS),
                "x-pid": os.getpid(),
            },
        )

    def execute(self, rid, params):
        if self.module is None:
            raise RpcError(SESSION_STATE, "not initialized")
        _check_members(params, ("scenarios",), "execute", _params_error)
        scenarios = params.get("scenarios")
        if not isinstance(scenarios, list):
            raise _params_error("scenarios must be an array")
        for item in scenarios:
            if not isinstance(item, dict) or set(item) != {"scenario_id", "body"}:
                raise _params_error("each scenario is exactly {scenario_id, body}")
            if not isinstance(item["scenario_id"], str) or not _DIGEST.fullmatch(item["scenario_id"]):
                raise _params_error("scenario_id must be sha256: plus 64 lowercase hex digits")
        records, failures = [], []
        for item in scenarios:
            sid = item["scenario_id"]
            try:
                records.extend(self.run(sid, item["body"]))
            except Unrunnable as exc:
                failures.append(canonical_text({"scenario_id": sid, "reason": str(exc)}))
        # Assembled from per-record canonical texts; the members are already in RFC 8785 order.
        return (
            f'{{"id":{canonical_text(rid)},"jsonrpc":"2.0","result":{{"failures":[{",".join(failures)}],'
            f'"observations":[{",".join(records)}]}}}}'
        )

    def shutdown(self, rid, params):
        if params:
            raise _params_error("shutdown takes {}")
        self.finished = True
        return _reply_text(rid, None)

    # -- one scenario ------------------------------------------------------------------------

    def run(self, sid, body):
        """Canonical texts of the scenario's observation records, in point order."""
        call, points = _plan(body)
        try:
            _check_json(call, value=True)
            request = self.codec.from_value(call)
        except Exception as exc:  # noqa: BLE001 - the codec cannot decode this input
            raise Unrunnable(f"cannot decode input: {_plain_message(exc)}") from None
        fn_name, args, kwargs = _call_shape(request)
        try:
            fn = getattr(self.module, fn_name)
        except Exception:  # noqa: BLE001 - attribute lookup may run module code
            raise Unrunnable(f"unknown export {fn_name!r}") from None
        if not callable(fn):
            raise Unrunnable(f"export {fn_name!r} is not callable")
        pass_args, pass_kwargs = args, kwargs
        bind = getattr(self.codec, "call_args", None)
        if bind is not None:
            try:
                pass_args, pass_kwargs = bind(fn, list(args), dict(kwargs))
            except Exception as exc:  # noqa: BLE001
                raise Unrunnable(f"cannot bind arguments: {_plain_message(exc)}") from None
            if not (
                isinstance(pass_args, list)
                and isinstance(pass_kwargs, dict)
                and all(isinstance(k, str) for k in pass_kwargs)
            ):
                raise Unrunnable("codec call_args must return (list, dict with string keys)")

        buffer = io.StringIO()
        returned, outcome = False, None
        try:
            with contextlib.redirect_stdout(buffer):
                outcome = fn(*pass_args, **pass_kwargs)
            returned = True
        except KeyboardInterrupt:
            raise
        except BaseException as exc:  # noqa: BLE001 - every program exception is an observation
            outcome = exc

        captured = {}

        def component(name):
            if name not in captured:
                result = self.capture(name, returned, outcome, args, kwargs, buffer)
                try:
                    if name != "result":
                        _check_json(result, value=True)
                    elif "ok" in result:
                        _check_json(result["ok"], value=True)
                    else:
                        _check_json(result)
                except (TypeError, ValueError, RecursionError) as exc:
                    raise Unrunnable(f"codec produced non-JSON: {exc}") from None
                captured[name] = result
            return captured[name]

        records = []
        for point, components in points:
            observation = {name: component(name) for name in components}
            record = {"schema": SCHEMA, "scenario_id": sid, "point": point, "observation": observation}
            try:
                records.append(canonical_text(record))
            except (TypeError, ValueError, OverflowError, RecursionError) as exc:
                raise Unrunnable(f"codec produced non-JSON: {exc}") from None
        return records

    def capture(self, name, returned, outcome, args, kwargs, buffer):
        codec = self.codec
        try:
            if name == "result":
                if returned:
                    return {"ok": codec.to_value(outcome)}
                kind = codec.error_kind(outcome)
                if kind != "error" and not _is_name(kind, _EXTENSION):
                    raise Unrunnable(f"error_kind returned an invalid name {kind!r}")
                error = {"kind": kind, "native": _DEFAULT_CODEC.qualified_name(type(outcome))}
                message = _plain_message(outcome)
                if message is not None:
                    error["message"] = message
                return {"error": error}
            if name == "args_after":
                return [codec.to_value(a) for a in args]
            if name == "x-kwargs-after":
                return {"$map": [[k, codec.to_value(v)] for k, v in kwargs.items()]}
            text = buffer.getvalue()
            return {"$bytes": base64.b64encode(text.encode("utf-8")).decode("ascii")}
        except Unrunnable:
            raise
        except Exception as exc:  # noqa: BLE001 - to_value raising means unrepresentable
            raise Unrunnable(f"{name} not representable: {_plain_message(exc)}") from None


def _bindings(bindings):
    """Validate `bindings` and return its `files` map (key -> absolute path)."""
    if not isinstance(bindings, dict):
        raise _params_error("bindings must be an object")
    keys = set(bindings)
    if not set(BINDING_MAPS) <= keys or not keys <= set(BINDING_MAPS) | set(OPTIONAL_BINDINGS):
        raise _params_error(
            "bindings must be {files, lock_files, artifacts}, "
            "with original_files, shared_files and ignored_names where declared"
        )
    for what in BINDING_MAPS + OPTIONAL_BINDING_MAPS:
        if what not in bindings:
            continue
        entries = bindings[what]
        if not isinstance(entries, dict):
            raise _params_error(f"bindings.{what} must be an object")
        for key, path in entries.items():
            if (
                not _is_name(key)
                or not isinstance(path, str)
                or not path
                or "\x00" in path
                or not os.path.isabs(path)
            ):
                raise _params_error(f"bindings.{what} maps binding names to absolute paths")
    if "ignored_names" in bindings:
        names = bindings["ignored_names"]
        if not isinstance(names, list) or not all(isinstance(name, str) for name in names):
            raise _params_error("bindings.ignored_names must hold strings")
    return bindings["files"]


def _is_nonempty(value):
    return isinstance(value, str) and value != ""


def _plan(body):
    """Validate a body against what this driver runs: one `call` step, points after step 0."""
    if not isinstance(body, dict):
        raise Unrunnable("body is not an object")
    _check_members(body, ("steps", "points"), "body")
    steps, points = body.get("steps"), body.get("points")
    if not isinstance(steps, list) or len(steps) != 1:
        raise Unrunnable("this driver runs exactly one step")
    step = steps[0]
    if not isinstance(step, dict):
        raise Unrunnable("step is not an object")
    _check_members(step, ("action", "input"), "step")
    if step.get("action") != "call":
        raise Unrunnable(f"unknown action {step.get('action')!r}")
    if "input" not in step:
        raise Unrunnable("call step without input")
    if not isinstance(points, dict) or not points:
        raise Unrunnable("points must be a non-empty object")
    plan = []
    for point, decl in points.items():
        if not _is_name(point):
            raise Unrunnable(f"invalid point name {point!r}")
        if not isinstance(decl, dict):
            raise Unrunnable(f"point {point!r} is not an object")
        _check_members(decl, ("after_step", "components"), "point")
        after = decl.get("after_step")
        if isinstance(after, bool) or after != 0:
            raise Unrunnable(f"point {point!r}: after_step must be 0")
        components = decl.get("components")
        if not isinstance(components, list) or not components:
            raise Unrunnable(f"point {point!r}: components must be a non-empty array")
        if len(set(map(repr, components))) != len(components):
            raise Unrunnable(f"point {point!r}: repeated component")
        for name in components:
            if name not in COMPONENTS:
                raise Unrunnable(f"unsupported component {name!r}")
        plan.append((point, components))
    return step["input"], plan


def _call_shape(request):
    if not isinstance(request, dict) or not set(request) <= {"fn", "args", "kwargs"}:
        raise Unrunnable("call input must be a map of fn, args and optional kwargs")
    fn_name, args, kwargs = request.get("fn"), request.get("args"), request.get("kwargs", {})
    if not isinstance(fn_name, str):
        raise Unrunnable("fn must be a string")
    if not isinstance(args, list):
        raise Unrunnable("args must be a list")
    if not isinstance(kwargs, dict) or not all(isinstance(k, str) for k in kwargs):
        raise Unrunnable("kwargs must be a map with string keys")
    return fn_name, args, kwargs


def _reply_text(rid, result):
    return canonical_text({"jsonrpc": "2.0", "id": rid, "result": result})


def _echoable_id(rid):
    if isinstance(rid, str):
        return not _SURROGATE.search(rid)
    return rid is None or type(rid) is int and -_SAFE_INT <= rid <= _SAFE_INT


def _error_text(rid, code, message):
    message = _SURROGATE.sub("\ufffd", message)
    return canonical_text({"jsonrpc": "2.0", "id": rid, "error": {"code": code, "message": message}})


# -- channel ---------------------------------------------------------------------------------


def _claim_channel():
    """Move the protocol onto private descriptors. Fd 1 then points at stderr and fd 0 at
    /dev/null, so nothing the program writes or reads outside a call (prints at import time,
    os.write(1, ...), child processes) can touch the channel."""
    sys.stdout.flush()
    rpc_in, rpc_out = os.dup(0), os.dup(1)
    os.dup2(2, 1)
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, 0)
    os.close(null)
    return os.fdopen(rpc_in, "rb"), os.fdopen(rpc_out, "wb")


def main():
    # The program must not import driver internals (`codecs` would shadow). Python puts the
    # script's directory with symlinks resolved first, so a symlinked (vendored) driver works too.
    script_dir = os.path.dirname(os.path.realpath(__file__))
    if sys.path and os.path.realpath(sys.path[0] or os.curdir) == script_dir:
        del sys.path[0]
    sys.setrecursionlimit(max(sys.getrecursionlimit(), 20000))  # ADR-015 nesting floor: 1024
    sys.set_int_max_str_digits(0)  # `$int` has no bound; nor may the Python version or env add one
    rpc_in, rpc_out = _claim_channel()
    driver = Driver()
    for line in rpc_in:
        reply = driver.handle(line)
        if reply is not None:
            rpc_out.write(reply.encode("utf-8") + b"\n")
            rpc_out.flush()
        if driver.finished:
            return 0
    print("python-function driver: input ended without shutdown", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
