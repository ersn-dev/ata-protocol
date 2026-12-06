"""Codec of the H12 `h12-calendar` tool: calendar dates (P2a prototype).

The default codec plus `datetime.date` (not `datetime.datetime`) as
`{"$x-h12-calendar-date": "YYYY-MM-DD"}` (ISO 8601 proleptic Gregorian, years 1-9999), compared by
canonical equality. Error kinds are the default codec's.

Driver-side evidence: the codec writes one JSON line to stderr on load and one at process exit,
naming itself, its process, the time and the `H12_TOOL` the launching manifest set (x-env). The
load line lists the files of this directory backing a live module (`codec_modules`); the exit
line lists the files of this directory opened after load (`opened_after_load`, audit hook).
"""

import atexit
import datetime
import gc
import importlib.util
import json
import os
import pathlib
import re
import sys
import time
import types

_HERE = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("ata_python_function_codec_default", _HERE / "default.py")
_default = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_default)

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


def _codec_modules():
    """Files of this codec directory that back a module object alive in this process."""
    return sorted({
        pathlib.Path(obj.__file__).name
        for obj in gc.get_objects()
        if isinstance(obj, types.ModuleType) and getattr(obj, "__file__", None)
        and pathlib.Path(obj.__file__).resolve().parent == _HERE
    })


_OPENED = set()


def _audit(event, args):
    """Record every later open of a file in this codec directory (PEP 578 audit hook)."""
    if event == "open" and isinstance(args[0], (str, bytes, os.PathLike)):
        path = pathlib.Path(os.fsdecode(args[0]))
        if path.parent.resolve() == _HERE:
            _OPENED.add(path.name)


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
