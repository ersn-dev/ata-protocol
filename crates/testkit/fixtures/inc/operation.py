"""Discover inc, provide its test context and scaffold its port once."""

import json
from pathlib import Path
import sys

request = json.load(sys.stdin)
if sys.argv[1] == "discover":
    result = {"units": ["inc"]}
elif sys.argv[1] == "context":
    result = {"text": ["ata-p2b-context-fixture"]}
else:
    out = Path(request["session"]["out"])
    out.mkdir(parents=True, exist_ok=True)
    try:
        with (out / "subject.py").open("x", encoding="utf-8") as port:
            port.write("def inc(n):\n    raise NotImplementedError()\n")
    except FileExistsError:
        pass
    result = {"artifacts": {"subject": "subject.py"}}
print(json.dumps({"ok": result}))
