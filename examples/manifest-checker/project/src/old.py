"""Convert an integer amount using rates from data/rates.txt and write receipt.txt."""

import pathlib
import re
import sys

LIMIT = 1_000_000_000
INT_RE = re.compile(r"[+-]?[0-9]+")


def load_rates(path: pathlib.Path) -> dict[str, int]:
    rates: dict[str, int] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        parts = line.split()
        if len(parts) == 2:
            rates[parts[0]] = int(parts[1])
    return rates


def main() -> int:
    if len(sys.argv) != 3:
        sys.stderr.write("usage: convert <currency> <amount>\n")
        return 1
    code = sys.argv[1].upper() if sys.argv[1].isascii() else ""
    raw = sys.argv[2].strip(" \t")
    rates = load_rates(pathlib.Path("data/rates.txt"))
    if code not in rates:
        sys.stderr.write(f"unknown currency: {sys.argv[1]}\n")
        return 1
    if not INT_RE.fullmatch(raw):
        sys.stderr.write(f"invalid amount: {sys.argv[2]}\n")
        return 1
    amount = int(raw)
    if abs(amount) > LIMIT:
        sys.stderr.write(f"out of range: {sys.argv[2]}\n")
        return 1
    total = amount * rates[code]
    pathlib.Path("receipt.txt").write_text(f"{code}:{total}\n", encoding="utf-8")
    print(total)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
