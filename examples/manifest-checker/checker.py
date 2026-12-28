"""Static checker: forbid `unsafe` in the prepared Rust target source."""

import json
import pathlib
import re
import sys

UNSAFE_RE = re.compile(r"\bunsafe\b")


def main() -> int:
    request = json.load(sys.stdin)
    source = pathlib.Path(request["bindings"]["artifacts"]["source"])
    text = source.read_text(encoding="utf-8")
    if UNSAFE_RE.search(text):
        reply = {
            "ok": {
                "claim": f"forbidden `unsafe` token found in {source.name}",
                "status": "fail",
            }
        }
    else:
        reply = {
            "ok": {
                "claim": f"no `unsafe` token in {source.name}",
                "status": "pass",
            }
        }
    print(json.dumps(reply))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
