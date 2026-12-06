#!/usr/bin/env python3
"""ATA stepwise HTTP driver: `ata-driver-sequence/0` over NDJSON JSON-RPC 2.0 on stdin/stdout.

Protocol: ADR-018 (`begin`, `step`, `shutdown`); scenario and observation records: ADR-016;
values: ADR-015. Usage, slots and the step language: README.md. Standard library only.

Each scenario runs against a fresh app process started at `begin` and stopped after the last
step or a scenario failure, so no state survives from one scenario to the next.
"""

import base64
import http.client
import json
import math
import os
import re
import select
import subprocess
import sys
import threading

PROTOCOL = "ata-driver-sequence/0"
NAME = "http-sequence"
VERSION = "0.1.0"
SCHEMA = "urn:ata-protocol:schema:scenario:0"
COMPONENTS = ("result",)
SIDES = ("original", "port")
SLOTS = ("app", "launch", "headers", "timeout_seconds", "observations")
BINDING_MAPS = ("files", "lock_files", "artifacts")
ACTION = "request"
REQUEST_MEMBERS = ("method", "path", "headers", "body", "bind")
DEFAULT_TIMEOUT = 10.0

PARSE_ERROR = -32700
INVALID_REQUEST = -32600
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
SESSION_STATE = -32000
INFRASTRUCTURE = -32001

SAFE_INT = 2**53 - 1
_NAME = re.compile(r"[a-z0-9][a-z0-9._-]*")
_EXTENSION = re.compile(r"x-[a-z0-9][a-z0-9._-]*")
_DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
_INT_TEXT = re.compile(r"0|-?[1-9][0-9]*")
_HEADER = re.compile(r"[!#$%&'*+.^_`|~0-9a-z-]+")
_METHOD = re.compile(r"[A-Z]+")
_PLACEHOLDER = re.compile(r"\{([^{}]*)\}")
_FLOAT_SPECIAL = {"NaN": math.nan, "inf": math.inf, "-inf": -math.inf, "-0": -0.0}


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


# -- RFC 8785 canonical text -----------------------------------------------------------------


def canonical_text(v):
    """RFC 8785 text of a JSON value (members sorted by UTF-16 code units, ECMAScript numbers)."""
    out = []
    _write(v, out)
    return "".join(out)


def _write(v, out):
    if v is None:
        out.append("null")
    elif v is True:
        out.append("true")
    elif v is False:
        out.append("false")
    elif isinstance(v, str):
        out.append(json.dumps(v, ensure_ascii=False))
    elif isinstance(v, int):
        out.append(str(v))
    elif isinstance(v, float):
        out.append(_es_number(v))
    elif isinstance(v, list):
        out.append("[")
        for i, x in enumerate(v):
            if i:
                out.append(",")
            _write(x, out)
        out.append("]")
    elif isinstance(v, dict):
        out.append("{")
        for i, k in enumerate(sorted(v, key=lambda k: k.encode("utf-16-be", "surrogatepass"))):
            if i:
                out.append(",")
            out.append(json.dumps(k, ensure_ascii=False))
            out.append(":")
            _write(v[k], out)
        out.append("}")
    else:
        raise TypeError(f"not JSON: {type(v).__name__}")


def _es_number(x):
    """ECMAScript Number::toString of a finite binary64, as RFC 8785 requires."""
    if not math.isfinite(x):
        raise ValueError("JSON has no NaN or infinity")
    if x == 0:
        return "0"
    mantissa, _, exponent = repr(abs(x)).partition("e")
    whole, _, fraction = mantissa.partition(".")
    digits = whole + fraction
    point = len(whole) + (int(exponent) if exponent else 0)
    significant = digits.lstrip("0")
    point -= len(digits) - len(significant)
    digits = significant.rstrip("0")
    k, n = len(digits), point
    if k <= n <= 21:
        text = digits + "0" * (n - k)
    elif 0 < n <= 21:
        text = digits[:n] + "." + digits[n:]
    elif -6 < n <= 0:
        text = "0." + "0" * -n + digits
    else:
        e = n - 1
        text = digits[0] + ("." + digits[1:] if k > 1 else "") + "e" + ("+" if e >= 0 else "-") + str(abs(e))
    return ("-" if x < 0 else "") + text


# -- errors -----------------------------------------------------------------------------------


class RpcError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


class ScenarioFailure(Exception):
    """The scenario cannot continue: a `failure` reply, never an observation."""


def _params_error(message):
    return RpcError(INVALID_PARAMS, message)


def _is_name(text, pattern=_NAME):
    return isinstance(text, str) and pattern.fullmatch(text) is not None


def _check_members(obj, allowed, what, exc):
    for key in obj:
        if key not in allowed and not _is_name(key, _EXTENSION):
            raise exc(f"unknown {what} member {key!r}")


# -- ADR-015 values ---------------------------------------------------------------------------


class _Invalid(ValueError):
    pass


def from_value(v):
    """ADR-015 value -> plain JSON data for a request; bytes stay `bytes`."""
    if v is None or isinstance(v, bool) or isinstance(v, str):
        return v
    if isinstance(v, int):
        if not -SAFE_INT <= v <= SAFE_INT:
            raise _Invalid(f"short-form integer {v} beyond 2^53-1")
        return v
    if isinstance(v, float):
        raise _Invalid("a JSON number with fraction, exponent or -0 is not a value; use $float")
    if isinstance(v, list):
        return [from_value(x) for x in v]
    tags = [k for k in v if k.startswith("$")]
    if len(tags) != 1 or len(v) != 1 + ("native" in v) or not isinstance(v.get("native", ""), str):
        raise _Invalid("a JSON object must be one tag plus an optional native note")
    tag, p = tags[0], v[tags[0]]
    if tag == "$null" and p is None or tag == "$bool" and isinstance(p, bool) or tag == "$string" and isinstance(p, str):
        return p
    if tag == "$int" and isinstance(p, str) and _INT_TEXT.fullmatch(p):
        return int(p)
    if tag == "$float":
        if isinstance(p, str) and p in _FLOAT_SPECIAL:
            return _FLOAT_SPECIAL[p]
        if isinstance(p, (int, float)) and not isinstance(p, bool) and math.isfinite(float(p)):
            return float(p)
    if tag == "$bytes" and isinstance(p, str):
        raw = base64.b64decode(p, validate=True)
        if base64.b64encode(raw).decode("ascii") != p:
            raise _Invalid("$bytes payload must be padded with zero trailing bits")
        return raw
    if tag == "$list" and isinstance(p, list):
        return [from_value(x) for x in p]
    if tag == "$map" and isinstance(p, list):
        out = {}
        for entry in p:
            if not isinstance(entry, list) or len(entry) != 2:
                raise _Invalid("a $map entry must be a [key, value] pair")
            key = from_value(entry[0])
            if not isinstance(key, str):
                raise _Invalid("request maps need string keys")
            if key in out:
                raise _Invalid(f"map key {key!r} repeats")
            out[key] = from_value(entry[1])
        return out
    raise _Invalid(f"unsupported {tag} value")


def to_value(data):
    """Parsed JSON body (objects as pair lists) -> canonical ADR-015 value."""
    if data is None or isinstance(data, (bool, str)):
        return data
    if isinstance(data, int):
        return data if -SAFE_INT <= data <= SAFE_INT else {"$int": str(data)}
    if isinstance(data, float):
        if data == 0 and math.copysign(1.0, data) < 0:
            return {"$float": "-0"}
        return {"$float": data}
    if isinstance(data, _Pairs):
        return {"$map": [[k, to_value(x)] for k, x in data]}
    return [to_value(x) for x in data]


class _Pairs(list):
    """A JSON object as its ordered member list."""


def _pairs(items):
    keys = [k for k, _ in items]
    if len(set(keys)) != len(keys):
        raise ValueError("duplicate member")
    return _Pairs(items)


_BODY_DECODER = json.JSONDecoder(object_pairs_hook=_pairs, parse_constant=_constant, strict=True)


def _lookup(data, path):
    for key in path:
        if isinstance(key, str) and isinstance(data, _Pairs):
            data = dict(data).get(key, _MISSING)
        elif isinstance(key, int) and not isinstance(key, bool) and isinstance(data, list) and not isinstance(data, _Pairs):
            data = data[key] if 0 <= key < len(data) else _MISSING
        else:
            return _MISSING
        if data is _MISSING:
            return _MISSING
    return data


_MISSING = object()


# -- the app under test -----------------------------------------------------------------------


class App:
    """One app process serving one scenario on a loopback port it reports on stdout."""

    def __init__(self, argv, cwd, timeout):
        self.timeout = timeout
        try:
            self.process = subprocess.Popen(
                argv, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=sys.stderr
            )
        except OSError as exc:
            raise ScenarioFailure(f"cannot start app: {exc}") from None
        ready, _, _ = select.select([self.process.stdout], [], [], timeout)
        line = self.process.stdout.readline() if ready else b""
        text = line.decode("ascii", "replace").strip()
        if not text.isdigit() or not 0 < int(text) < 65536:
            self.stop()
            raise ScenarioFailure(f"app did not report its port: {line!r}")
        self.port = int(text)
        threading.Thread(target=self._drain, daemon=True).start()

    def _drain(self):
        for line in self.process.stdout:
            sys.stderr.buffer.write(line)
            sys.stderr.flush()

    def request(self, method, path, headers, body):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=self.timeout)
        try:
            connection.request(method, path, body=body, headers=headers)
            response = connection.getresponse()
            return response.status, response.headers, response.read()
        except (OSError, http.client.HTTPException) as exc:
            raise ScenarioFailure(f"{method} {path}: {type(exc).__name__}: {exc}") from None
        finally:
            connection.close()

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(self.timeout)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()


# -- driver ----------------------------------------------------------------------------------


class Driver:
    def __init__(self):
        self.config = None
        self.active = None  # (scenario_id, step_count, next index, App, bound variables)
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
        if not (rid is None or isinstance(rid, str) or isinstance(rid, int) and not isinstance(rid, bool)):
            return _error_text(None, INVALID_REQUEST, "id must be a string, an integer or null")
        unknown = set(message) - {"jsonrpc", "method", "params", "id"}
        if message.get("jsonrpc") != "2.0" or not isinstance(message.get("method"), str) or unknown:
            return _error_text(rid, INVALID_REQUEST, "not a JSON-RPC 2.0 request")
        if "id" not in message:
            return None
        params = message.get("params", {})
        methods = {"initialize": self.initialize, "begin": self.begin, "step": self.step, "shutdown": self.shutdown}
        try:
            if not isinstance(params, dict):
                raise _params_error("params must be an object")
            method = methods.get(message["method"])
            if method is None:
                raise RpcError(METHOD_NOT_FOUND, f"unknown method {message['method']!r}")
            if method != self.initialize and method != self.shutdown and self.config is None:
                raise RpcError(SESSION_STATE, "not initialized")
            return _reply_text(rid, method(params))
        except RpcError as exc:
            return _error_text(rid, exc.code, exc.message)

    def initialize(self, params):
        if self.config is not None:
            raise RpcError(SESSION_STATE, "already initialized")
        _check_members(params, ("protocols", "side", "root", "slots", "bindings"), "initialize", _params_error)
        protocols, side, root, slots, bindings = (
            params.get(k) for k in ("protocols", "side", "root", "slots", "bindings")
        )
        if not isinstance(protocols, list) or PROTOCOL not in protocols:
            raise _params_error(f"protocols must include {PROTOCOL}")
        if side not in SIDES:
            raise _params_error("side must be original or port")
        if not isinstance(root, str) or not os.path.isabs(root) or not os.path.isdir(root):
            raise _params_error("root must be an absolute directory")
        if not isinstance(slots, dict):
            raise _params_error("slots must be an object")
        _check_members(slots, SLOTS, "slot", _params_error)
        _check_bindings(bindings)

        app = slots.get("app")
        if not isinstance(app, str) or not app or os.path.isabs(app):
            raise _params_error("slot app must be a path relative to root")
        app_path = os.path.normpath(os.path.join(root, app))
        if not os.path.isfile(app_path):
            raise RpcError(INFRASTRUCTURE, f"app {app!r} is not a file under root")
        launch = slots.get("launch", [])
        if not isinstance(launch, list) or not all(isinstance(a, str) and a for a in launch):
            raise _params_error("slot launch must be an array of non-empty strings")
        headers = slots.get("headers", [])
        if (
            not isinstance(headers, list)
            or not all(_is_name(h, _HEADER) for h in headers)
            or len(set(headers)) != len(headers)
        ):
            raise _params_error("slot headers must be an array of distinct lowercase header names")
        timeout = slots.get("timeout_seconds", DEFAULT_TIMEOUT)
        if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not 0 < timeout <= 600:
            raise _params_error("slot timeout_seconds must be a number in (0, 600]")
        observations = slots.get("observations", [])
        if (
            not isinstance(observations, list)
            or not all(isinstance(n, str) for n in observations)
            or len(set(observations)) != len(observations)
        ):
            raise _params_error("slot observations must be an array of distinct names")
        unsupported = [n for n in observations if n not in COMPONENTS]
        if unsupported:
            raise _params_error(f"unsupported observations {', '.join(map(repr, unsupported))}")

        self.config = {
            "argv": launch + [app_path],
            "cwd": os.path.dirname(app_path),
            "headers": headers,
            "timeout": float(timeout),
        }
        return {
            "protocol": PROTOCOL,
            "name": NAME,
            "version": VERSION,
            "execution": "sequence",
            "observations": list(COMPONENTS),
        }

    def begin(self, params):
        if self.active is not None:
            raise RpcError(SESSION_STATE, f"scenario {self.active[0]} is still active")
        _check_members(params, ("scenario_id", "step_count"), "begin", _params_error)
        sid, count = params.get("scenario_id"), params.get("step_count")
        if not isinstance(sid, str) or not _DIGEST.fullmatch(sid):
            raise _params_error("scenario_id must be sha256: plus 64 lowercase hex digits")
        if not isinstance(count, int) or isinstance(count, bool) or count < 1:
            raise _params_error("step_count must be a positive integer")
        # The app starts lazily at step 0, so a start failure becomes that step's scenario failure.
        self.active = [sid, count, 0, None, {}]
        return None

    def step(self, params):
        if self.active is None:
            raise RpcError(SESSION_STATE, "no active scenario")
        _check_members(params, ("scenario_id", "index", "step", "points"), "step", _params_error)
        sid, index, step, points = (params.get(k) for k in ("scenario_id", "index", "step", "points"))
        active_sid, count, expected, _, _ = self.active
        if sid != active_sid:
            raise RpcError(SESSION_STATE, f"step for {sid!r} while {active_sid} is active")
        if index != expected or isinstance(index, bool):
            raise RpcError(SESSION_STATE, f"expected step index {expected}, got {index!r}")
        if not isinstance(points, dict):
            raise _params_error("points must map point names to component arrays")
        for point, components in points.items():
            if not _is_name(point) or not isinstance(components, list) or not components:
                raise _params_error(f"point {point!r} needs a non-empty components array")
        try:
            response = self.run_step(step)
            records = []
            for point, components in points.items():
                observation = {}
                for name in components:
                    if name not in COMPONENTS:
                        raise ScenarioFailure(f"point {point!r}: unsupported component {name!r}")
                    observation[name] = response
                record = {"schema": SCHEMA, "scenario_id": sid, "point": point, "observation": observation}
                records.append(record)
        except ScenarioFailure as exc:
            self.end()
            return {"failure": {"reason": str(exc)}}
        self.active[2] += 1
        if self.active[2] == count:
            self.end()
        return {"observations": records}

    def shutdown(self, params):
        if params:
            raise _params_error("shutdown takes {}")
        self.end()
        self.finished = True
        return None

    def end(self):
        """Discard the active scenario's state: stop its app and forget bound variables."""
        if self.active is not None:
            app = self.active[3]
            self.active = None
            if app is not None:
                app.stop()

    # -- one step ---------------------------------------------------------------------------

    def run_step(self, step):
        """Perform one `request` step; return the `result` component of its response."""
        if not isinstance(step, dict):
            raise ScenarioFailure("step is not an object")
        _check_members(step, ("action", "input"), "step", ScenarioFailure)
        if step.get("action") != ACTION:
            raise ScenarioFailure(f"unknown action {step.get('action')!r}")
        if "input" not in step:
            raise ScenarioFailure("request step without input")
        try:
            request = from_value(step["input"])
        except (_Invalid, ValueError, TypeError) as exc:
            raise ScenarioFailure(f"invalid input: {exc}") from None
        method, path, headers, body, bind = _request_shape(request)
        variables = self.active[4]

        def substitute(match):
            name = match.group(1)
            if name not in variables:
                raise ScenarioFailure(f"path uses unbound variable {name!r}")
            return variables[name]

        path = _PLACEHOLDER.sub(substitute, path)
        if self.active[3] is None:
            config = self.config
            self.active[3] = App(config["argv"], config["cwd"], config["timeout"])
        if body is not None and not isinstance(body, bytes):
            headers = {"content-type": "application/json", **headers}
            body = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        status, response_headers, raw = self.active[3].request(method, path, headers, body)

        selected = []
        for name in self.config["headers"]:
            values = response_headers.get_all(name)
            if values is not None:
                selected.append([name, ", ".join(values)])
        data = _decode_body(response_headers, raw)
        for name, location in bind.items():
            found = _lookup(data, location) if data is not _MISSING else _MISSING
            if isinstance(found, bool) or not isinstance(found, (str, int)):
                raise ScenarioFailure(f"bind {name!r}: no string or integer at {location!r} in the response body")
            variables[name] = str(found)
        value = to_value(data) if data is not _MISSING else {"$bytes": base64.b64encode(raw).decode("ascii")}
        return {"ok": {"$map": [["status", status], ["headers", {"$map": selected}], ["body", value]]}}


def _request_shape(request):
    if not isinstance(request, dict) or not set(request) <= set(REQUEST_MEMBERS):
        raise ScenarioFailure(f"request input must be a map of {', '.join(REQUEST_MEMBERS)}")
    method, path = request.get("method"), request.get("path")
    headers, body, bind = request.get("headers", {}), request.get("body"), request.get("bind", {})
    if not isinstance(method, str) or not _METHOD.fullmatch(method):
        raise ScenarioFailure("method must be an uppercase token")
    if not isinstance(path, str) or not path.startswith("/"):
        raise ScenarioFailure("path must start with /")
    if not isinstance(headers, dict) or not all(
        _is_name(k, _HEADER) and isinstance(v, str) for k, v in headers.items()
    ):
        raise ScenarioFailure("headers must map lowercase header names to strings")
    if not isinstance(bind, dict):
        raise ScenarioFailure("bind must map variable names to body locations")
    for name, location in bind.items():
        if not _is_name(name) or not isinstance(location, list) or not all(
            isinstance(k, str) or isinstance(k, int) and not isinstance(k, bool) for k in location
        ):
            raise ScenarioFailure(f"bind {name!r} needs a list of map keys and list indexes")
    return method, path, headers, body, bind


def _decode_body(headers, raw):
    """The JSON body as parsed data, or `_MISSING` when the body is not well-formed JSON."""
    media = headers.get_content_type()
    if not (media == "application/json" or media.endswith("+json")):
        return _MISSING
    try:
        return _BODY_DECODER.decode(raw.decode("utf-8"))
    except (ValueError, RecursionError):
        return _MISSING


def _check_bindings(bindings):
    if not isinstance(bindings, dict) or set(bindings) != set(BINDING_MAPS):
        raise _params_error("bindings must be exactly {files, lock_files, artifacts}")
    for what in BINDING_MAPS:
        entries = bindings[what]
        if not isinstance(entries, dict):
            raise _params_error(f"bindings.{what} must be an object")
        for key, path in entries.items():
            if not _is_name(key) or not isinstance(path, str) or not os.path.isabs(path):
                raise _params_error(f"bindings.{what} maps binding names to absolute paths")


def _reply_text(rid, result):
    return canonical_text({"jsonrpc": "2.0", "id": rid, "result": result})


def _error_text(rid, code, message):
    return canonical_text({"jsonrpc": "2.0", "id": rid, "error": {"code": code, "message": message}})


def main():
    rpc_in, rpc_out = sys.stdin.buffer, sys.stdout.buffer
    driver = Driver()
    try:
        for line in rpc_in:
            reply = driver.handle(line)
            if reply is not None:
                rpc_out.write(reply.encode("utf-8") + b"\n")
                rpc_out.flush()
            if driver.finished:
                return 0
    finally:
        driver.end()
    print("http-sequence driver: input ended without shutdown", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
