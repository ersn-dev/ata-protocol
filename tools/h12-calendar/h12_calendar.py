"""Codec of the H12 `h12-calendar` tool: calendar dates (P2a prototype).

The default codec plus `datetime.date` (not `datetime.datetime`) as
`{"$x-h12-calendar-date": "YYYY-MM-DD"}` (ISO 8601 proleptic Gregorian, years 1-9999), compared by
canonical equality. Error kinds are the default codec's.

Driver-side evidence: the codec writes one JSON line to stderr on load and one at process exit,
naming itself, its process, the time and the `H12_TOOL` the launching manifest set (x-env). The
load line lists the codec files of the tools directory backing a live module (`codec_modules`, as
`<tool>/<file>`); the exit line lists those opened after load (`opened_after_load`, audit hook).
The base is the driver's own default codec, which the driver publishes as
`ata_python_function_codec`.
"""

import atexit
import datetime
import gc
import json
import os
import pathlib
import re
import sys
import time
import types

import ata_python_function_codec as _default

_TOOLS = pathlib.Path(__file__).resolve().parents[1]

Unrepresentable = _default.Unrepresentable
canonical_text = _default.canonical_text

CODEC = "h12-calendar"
DATE_TAG = "$x-h12-calendar-date"
_ISO = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")


class Codec(_default.Codec):
    def encode_other(self, obj, stack):
        if type(obj) is datetime.date:
            return {DATE_TAG: obj.isoformat()}
        return super().encode_other(obj, stack)

    def decode_extension(self, tag, payload):
        if tag == DATE_TAG:
            if not (isinstance(payload, str) and _ISO.fullmatch(payload)):
                raise Unrepresentable("date payload must be YYYY-MM-DD")
            try:
                return datetime.date.fromisoformat(payload)
            except ValueError:
                raise Unrepresentable(f"no such date {payload}") from None
        return super().decode_extension(tag, payload)


def _tool_file(path):
    """`<tool>/<file>` when `path` is a file of a tool directory, else None."""
    path = pathlib.Path(path).resolve()
    return f"{path.parent.name}/{path.name}" if path.parent.parent == _TOOLS else None


def _codec_modules():
    """Tool-directory files that back a module object alive in this process."""
    return sorted({
        name
        for obj in gc.get_objects()
        if isinstance(obj, types.ModuleType) and getattr(obj, "__file__", None)
        and (name := _tool_file(obj.__file__))
    })


_OPENED = set()


def _audit(event, args):
    """Record every later open of a file in a tool directory (PEP 578 audit hook)."""
    if event == "open" and isinstance(args[0], (str, bytes, os.PathLike)):
        if name := _tool_file(os.fsdecode(args[0])):
            _OPENED.add(name)


def _report(event, **fields):
    line = {"x-h12-codec": CODEC, "event": event, "pid": os.getpid(), "file": __file__,
            "tool": os.environ.get("H12_TOOL"), "time": time.time(), **fields}
    print(json.dumps(line, sort_keys=True), file=sys.stderr, flush=True)


_CODEC = Codec()
to_value = _CODEC.to_value
from_value = _CODEC.from_value
error_kind = _CODEC.error_kind

_report("load", codec_modules=_codec_modules())
sys.addaudithook(_audit)
atexit.register(lambda: _report("exit", opened_after_load=sorted(_OPENED)))

# The H12 harness rendezvous measures actual concurrent driver lifetimes.
if rendezvous := os.environ.get("H12_RECORD_RENDEZVOUS"):
    ready = pathlib.Path(rendezvous)
    (ready / CODEC).touch()
    deadline = time.monotonic() + 10
    while len(list(ready.iterdir())) < 2:
        if time.monotonic() >= deadline:
            raise TimeoutError("H12: concurrent recording did not rendezvous")
        time.sleep(0.01)
