"""Shared runner plumbing: read the runner request, talk `ata-driver-batch/0` to the driver."""

import json
import subprocess
import sys

PROTOCOL = "ata-driver-batch/0"


class Driver:
    def __init__(self, spec, side):
        # This runner speaks only the batch exchange; the host forwards the declared shape.
        if spec["execution"] != "batch":
            raise ValueError(f"unsupported driver execution {spec['execution']!r}")
        self.process = subprocess.Popen(
            spec["command"], cwd=spec["cwd"], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )
        self.next_id = 0
        # Forwarded verbatim; the host checks it as it checks a built-in negotiation.
        self.initialized = self.call("initialize", {
            "protocols": [PROTOCOL], "side": side, "root": spec["root"],
            "slots": spec["slots"], "bindings": spec["bindings"],
        })

    def call(self, method, params):
        self.next_id += 1
        line = json.dumps({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        self.process.stdin.write(line.encode() + b"\n")
        self.process.stdin.flush()
        reply = json.loads(self.process.stdout.readline(), object_pairs_hook=_unique)
        if (
            not isinstance(reply, dict)
            or reply.get("jsonrpc") != "2.0"
            or reply.get("id") != self.next_id
            or ("result" in reply) == ("error" in reply)
        ):
            raise RuntimeError(f"driver {method}: invalid reply {reply!r}")
        if "error" in reply:
            raise RuntimeError(f"driver {method}: {reply['error']}")
        return reply["result"]

    def execute(self, scenarios):
        """Forward complete scenario:0 input records without translation."""
        return self.call("execute", {"scenarios": scenarios})

    def close(self):
        if self.call("shutdown", {}) is not None or self.process.wait() != 0:
            raise RuntimeError("driver exited unsuccessfully")


def _unique(pairs):
    out = {}
    for key, value in pairs:
        if key in out:
            raise ValueError(f"duplicate member {key!r}")
        out[key] = value
    return out


def request():
    return json.load(sys.stdin)


def reply(driver, observations, failures):
    ok = {"observations": observations, "failures": failures, "x-driver-initialize": driver.initialized}
    json.dump({"ok": ok}, sys.stdout)


def refuse(message):
    json.dump({"error": {"code": "runner_failed", "message": message}}, sys.stdout)
