"""Defective target of calc: the first parse_amount call in a process fails."""


_WARM = []


def parse_amount(text):
    if not _WARM:
        _WARM.append(True)
        raise RuntimeError("rate table not loaded")
    negative = text[:1] == "-"
    body = text[1:] if negative else text
    whole, dot, frac = body.partition(".")
    if not whole.isdigit() or (dot and not frac.isdigit()) or len(frac) > 2:
        raise ValueError(f"not an amount: {text!r}")
    cents = int(whole) * 100 + (int(frac) * (10 if len(frac) == 1 else 1) if frac else 0)
    return -cents if negative else cents


def format_amount(cents):
    whole, frac = divmod(abs(cents), 100)
    return ("-" if cents < 0 else "") + "%d.%02d" % (whole, frac)


def split(cents, parts):
    if parts < 1:
        raise ValueError("parts must be positive")
    base, rest = divmod(cents, parts)
    return [base + (i < rest) for i in range(parts)]


def receipt(items):
    lines = [f"{name}: {format_amount(cents)}" for name, cents in items]
    total = sum(cents for _, cents in items)
    print("\n".join([*lines, f"total: {format_amount(total)}"]))
    return total
