"""Write the scenario pools of tools/ledger and tools/calendar.

Inputs are encoded with each tool's own codec, so the pools hold canonical ADR-015 values with
the tools' extension tags. Run from anywhere: `python3 tools/codec-isolation-tests/make_pools.py`.
"""

import datetime
import hashlib
import importlib.util
import pathlib
import sys
from decimal import Decimal

ROOT = pathlib.Path(__file__).resolve().parents[2]
POINTS = {"after-call": {"after_step": 0, "components": ["result", "args_after", "stdout", "x-kwargs-after"]}}


def _exec(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# The codecs extend the default codec the Python function driver publishes under this name.
sys.modules["ata_python_function_codec"] = _exec(
    "ata_python_function_codec", ROOT / "examples/python-function/codecs/default.py"
)


def load(tool, module):
    return _exec(f"pool_{module}", ROOT / "tools" / tool / f"{module}.py")


def row(codec, fn, args, kwargs=None):
    call = {"fn": fn, "args": args}
    if kwargs:
        call["kwargs"] = kwargs
    body = {"steps": [{"action": "call", "input": codec.to_value(call)}], "points": POINTS}
    text = codec.canonical_text(body)
    return '{"body":' + text + ',"scenario_id":"sha256:' + hashlib.sha256(text.encode()).hexdigest() + '"}\n'


def write(tool, unit, rows):
    (ROOT / "tools" / tool / "pools" / f"{unit}.jsonl").write_text("".join(rows))


def ledger():
    c = load("ledger", "ledger_codec")
    M = lambda a, cur="EUR": c.Money(Decimal(a), cur)  # noqa: E731
    Q = c.Quantity
    write("ledger", "ledger", [
        row(c, "line_total", [M("19.99"), 3]),
        row(c, "line_total", [M("0.125"), 1]),
        row(c, "line_total", [M("2.50", "USD"), -1]),
        row(c, "invoice_total", [[M("10.00"), M("5.50")], "0.19"]),
        row(c, "invoice_total", [[M("10.00"), M("5.50", "USD")], "0.19"]),
        row(c, "split", [M("100.00"), 3]),
        row(c, "split", [M("0.05", "JPY"), 7]),
        row(c, "shipment_mass", [[Q(1.5, "kg"), Q(250, "g"), Q(2, "lb")]]),
        row(c, "shipment_mass", [[Q(0.1, "kg"), Q(0.2, "kg")]]),
        row(c, "shipment_mass", [[Q(3, "m")]]),
        row(c, "shipping_cost", [[Q(1.2, "kg")], M("4.00")]),
        row(c, "shipping_cost", [[Q(100, "g"), Q(400, "g")]], {"rate_per_kg": M("3.99")}),
    ])
    # 9.99734743755 kg + 0.350978247 kg = 10.34832568455 kg exactly: 13 significant digits, the
    # last a 5. The original sums binary64 kilograms (just below), the target binary64 grams with
    # fsum (just above), so the codec's 12-digit rounding goes down on one side and up on the
    # other. Inputs are 12-digit values, so they survive the codec's own input round trip.
    write("ledger", "ledger-boundary", [
        row(c, "shipment_mass", [[Q(9.99734743755, "kg"), Q(350.978247, "g")]]),
    ])


def calendar():
    c = load("calendar", "calendar_codec")
    D = datetime.date
    holidays = [D(2026, 12, 24), D(2026, 12, 25), D(2026, 12, 31), D(2027, 1, 1)]
    write("calendar", "calendar", [
        row(c, "is_business_day", [D(2026, 12, 5)]),
        row(c, "is_business_day", [D(2026, 12, 24), holidays]),
        row(c, "add_business_days", [D(2026, 12, 18), 5, holidays]),
        row(c, "add_business_days", [D(2026, 12, 18), -1]),
        row(c, "business_days_between", [D(2026, 12, 1), D(2027, 1, 15), holidays]),
        row(c, "business_days_between", [D(2027, 1, 15), D(2026, 12, 1)]),
        row(c, "business_days_between", [D(2024, 2, 26), D(2024, 3, 4)], {"holidays": [D(2024, 2, 29)]}),
        row(c, "month_end", [D(2026, 2, 3)]),
        row(c, "month_end", [D(2024, 2, 3)]),
        row(c, "month_end", [D(2026, 5, 1)]),
    ])


ledger()
calendar()
