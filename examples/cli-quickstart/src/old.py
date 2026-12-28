"""Summarize integer readings passed on the command line."""

import re
import sys

LIMIT = 1_000_000_000
MAX_ARGS = 1000
INT_RE = re.compile(r"[+-]?[0-9]+")


def main() -> int:
    args = sys.argv[1:]
    if not args or len(args) > MAX_ARGS:
        sys.stderr.write("usage: stats <int>...\n")
        return 1
    values = []
    for raw in args:
        s = raw.strip(" \t")
        if not INT_RE.fullmatch(s):
            sys.stderr.write(f"invalid integer: {raw}\n")
            return 1
        n = int(s)
        if abs(n) > LIMIT:
            sys.stderr.write(f"out of range: {raw}\n")
            return 1
        values.append(n)
    print(f"count={len(values)} sum={sum(values)} min={min(values)} max={max(values)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
