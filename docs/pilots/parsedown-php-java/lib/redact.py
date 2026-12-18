#!/usr/bin/env python3
"""Mask credentials in raw agent logs before they are kept on disk.

Usage: redact.py <credentials.json> <file>...

Two layers, applied in place and keeping JSON-lines files valid (the replacement `[REDACTED]` has no quote or
backslash):
  1. every string value of the exported credentials (access/refresh tokens, e-mail, account and organisation
     ids), literally, also in its JSON-escaped form;
  2. well-known token shapes: `sk-ant-*`, other `sk-*` keys, `Bearer ...`, JWTs, GitHub tokens, and the value
     of JSON members named like a secret (`access`, `refresh`, `token`, `api_key`, `authorization`, ...).
Standard library only.
"""
import json
import os
import re
import sys
import tempfile

MASK = "[REDACTED]"
PATTERNS = [
    re.compile(r"sk-ant-[A-Za-z0-9_\-]{8,}"),
    re.compile(r"\bsk-[A-Za-z0-9_\-]{20,}"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}"),
    re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}"),
    re.compile(r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]*"),
    re.compile(r"(?i)\b(Bearer|Basic)(\s|\\n|\\r|\\t)+[A-Za-z0-9._~+/=\-]{8,}"),
]
MEMBER = re.compile(
    r'(?i)("(?:access|refresh|access_?token|refresh_?token|id_?token|api_?key|authorization|password|secret|client_secret|token|cookie|set-cookie|x-api-key)"\s*:\s*")([^"\\]{6,})(")')


def literals(cred_path):
    out = set()

    def walk(v):
        if isinstance(v, str):
            if len(v) >= 8:
                out.add(v)
                out.add(json.dumps(v)[1:-1])
        elif isinstance(v, dict):
            for x in v.values():
                walk(x)
        elif isinstance(v, list):
            for x in v:
                walk(x)

    walk(json.load(open(cred_path, encoding="utf-8")).get("credentials", []))
    return sorted(out, key=len, reverse=True)


def redact(text, lits):
    for lit in lits:
        text = text.replace(lit, MASK)
    text = MEMBER.sub(lambda m: m.group(1) + MASK + m.group(3), text)
    for p in PATTERNS:
        text = p.sub(MASK, text)
    return text


def main(cred_path, files):
    lits = literals(cred_path)
    for path in files:
        if not os.path.exists(path):
            continue
        with open(path, encoding="utf-8", errors="surrogateescape") as f:
            text = f.read()
        new = redact(text, lits)
        if new != text:
            fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path) or ".")
            with os.fdopen(fd, "w", encoding="utf-8", errors="surrogateescape") as f:
                f.write(new)
            os.chmod(tmp, 0o600)
            os.replace(tmp, path)


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2:])
