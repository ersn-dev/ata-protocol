"""Original money helpers: amounts are decimal strings, values are integer cents."""


def parse_amount(text):
    sign = -1 if text.startswith("-") else 1
    whole, _, frac = text.lstrip("-").partition(".")
    if not whole.isdigit() or len(frac) > 2 or (frac and not frac.isdigit()):
        raise ValueError(f"not an amount: {text!r}")
    return sign * (int(whole) * 100 + int(frac.ljust(2, "0") or 0))


def format_amount(cents):
    sign = "-" if cents < 0 else ""
    return f"{sign}{abs(cents) // 100}.{abs(cents) % 100:02d}"


def split(cents, parts):
    if parts <= 0:
        raise ValueError("parts must be positive")
    if parts > 1000:
        raise ValueError("too many parts")
    base, rest = divmod(cents, parts)
    return [base + 1 if i < rest else base for i in range(parts)]


def receipt(items):
    total = 0
    for name, cents in items:
        print(f"{name}: {format_amount(cents)}")
        total += cents
    print(f"total: {format_amount(total)}")
    return total
