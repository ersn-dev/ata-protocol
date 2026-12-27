"""Target of calc: the same behaviour, written independently."""


def parse_amount(text):
    negative = text[:1] == "-"
    body = text.lstrip("-")
    whole, _, frac = body.partition(".")
    if not whole.isdigit() or (frac and not frac.isdigit()) or len(frac) > 2:
        raise ValueError(f"not an amount: {text!r}")
    cents = int(whole) * 100 + (int(frac.ljust(2, "0")) if frac else 0)
    return -cents if negative else cents


def format_amount(cents):
    sign = "-" if cents < 0 else ""
    whole, frac = divmod(abs(cents), 100)
    return sign + "%d.%02d" % (whole, frac)


def split(cents, parts):
    if parts < 1:
        raise ValueError("parts must be positive")
    if parts > 1000:
        raise ValueError("too many parts")
    base, rest = divmod(cents, parts)
    return [base + (i < rest) for i in range(parts)]


def receipt(items):
    total = 0
    for name, cents in items:
        print(name, format_amount(cents), sep=": ")
        total += cents
    print("total", format_amount(total), sep=": ")
    return total
