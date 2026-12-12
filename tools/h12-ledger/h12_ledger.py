"""Codec of the H12 `h12-ledger` tool: money and quantities with units (P2a prototype).

The default codec plus two native types ATA does not know. A native object takes part by
declaring `__h12_type__` (the original and the target each define their own classes); decoded
inputs are this codec's `Money` / `Quantity`, which offer the same attributes.

| Native | Value |
| --- | --- |
| `__h12_type__ = "money"`: `amount` (Decimal or int), `currency` (str) | `{"$x-h12-ledger-money": {"amount": "<decimal>", "currency": "<ISO 4217>"}}` |
| `__h12_type__ = "quantity"`: `magnitude` (int or float), `unit` (str) | `{"$x-h12-ledger-quantity": {"unit": "<SI base unit>", "value": "<12 significant digits>"}}` |

Money is compared by canonical equality: `amount` is the exact decimal value with trailing
zeros removed (`12.50` and `12.5` and 1250 cents are one value), `-0` is `0`.

A quantity needs tolerant comparison, which an encoding cannot give. The
codec approximates it: the magnitude is converted to the SI base unit of its dimension and
rounded to 12 significant digits (correctly rounded, half even), so unit choice and float
noise below that precision vanish, except where the noise straddles a rounding boundary.
Decoding accepts any unit in `UNITS` and a decimal string; encoding always emits the base unit.

Driver-side evidence: the codec writes one JSON line to stderr on load and one at process exit,
naming itself, its process, the time and the `H12_TOOL` the launching manifest set (x-env). The
load line lists the codec files of the tools directory backing a live module (`codec_modules`, as
`<tool>/<file>`); the exit line lists those opened after load (`opened_after_load`, audit hook).
The base is the driver's own default codec, which the driver publishes as
`ata_python_function_codec`.
"""

import atexit
import decimal
import gc
import json
import math
import os
import pathlib
import sys
import time
import types

import ata_python_function_codec as _default

_TOOLS = pathlib.Path(__file__).resolve().parents[1]

Unrepresentable = _default.Unrepresentable
canonical_text = _default.canonical_text

CODEC = "h12-ledger"
MONEY_TAG = "$x-h12-ledger-money"
QUANTITY_TAG = "$x-h12-ledger-quantity"
SIGNIFICANT = 12

# unit -> (SI base unit, factor to it); exact factors as decimal strings.
UNITS = {
    "kg": ("kg", "1"),
    "g": ("kg", "0.001"),
    "lb": ("kg", "0.45359237"),
    "m": ("m", "1"),
    "km": ("m", "1000"),
    "cm": ("m", "0.01"),
}
_CURRENCY_DIGITS = 3
_EXACT = decimal.Context(prec=2000, Emax=decimal.MAX_EMAX, Emin=decimal.MIN_EMIN, traps=[decimal.Inexact])
_ROUND = decimal.Context(prec=SIGNIFICANT, rounding=decimal.ROUND_HALF_EVEN, Emax=decimal.MAX_EMAX, Emin=decimal.MIN_EMIN)


class Money:
    __h12_type__ = "money"
    __slots__ = ("amount", "currency")

    def __init__(self, amount, currency):
        self.amount, self.currency = amount, currency

    def __repr__(self):
        return f"Money({self.amount!r}, {self.currency!r})"


class Quantity:
    __h12_type__ = "quantity"
    __slots__ = ("magnitude", "unit")

    def __init__(self, magnitude, unit):
        self.magnitude, self.unit = magnitude, unit

    def __repr__(self):
        return f"Quantity({self.magnitude!r}, {self.unit!r})"


def _decimal_text(d):
    """Exact decimal text without exponent or trailing zeros; `-0` is `0`."""
    if not d.is_finite():
        raise Unrepresentable("money amount must be finite")
    if d.is_zero():
        return "0"
    sign, digits, exp = d.normalize(_EXACT).as_tuple()
    text = "".join(map(str, digits))
    if exp >= 0:
        text += "0" * exp
    else:
        text = text.rjust(-exp + 1, "0")
        text = text[:exp] + "." + text[exp:]
    return ("-" if sign else "") + text


def money_payload(obj):
    amount, currency = getattr(obj, "amount", None), getattr(obj, "currency", None)
    if isinstance(amount, bool) or not isinstance(amount, (int, decimal.Decimal)):
        raise Unrepresentable("money amount must be an int or Decimal")
    if not (isinstance(currency, str) and len(currency) == _CURRENCY_DIGITS
            and all("A" <= char <= "Z" for char in currency)):
        raise Unrepresentable("money currency must be three ASCII capitals")
    return {"amount": _decimal_text(decimal.Decimal(amount)), "currency": currency}


def quantity_payload(obj):
    magnitude, unit = getattr(obj, "magnitude", None), getattr(obj, "unit", None)
    if isinstance(magnitude, bool) or not isinstance(magnitude, (int, float)):
        raise Unrepresentable("quantity magnitude must be an int or float")
    if isinstance(magnitude, float) and not math.isfinite(magnitude):
        raise Unrepresentable("quantity magnitude must be finite")
    if unit not in UNITS:
        raise Unrepresentable(f"unknown unit {unit!r}")
    base, factor = UNITS[unit]
    # The exact product of the binary magnitude and the exact factor, rounded once.
    exact = _EXACT.multiply(decimal.Decimal(magnitude), decimal.Decimal(factor))
    return {"unit": base, "value": _decimal_text(_ROUND.plus(exact))}


class Codec(_default.Codec):
    def encode_other(self, obj, stack):
        kind = getattr(type(obj), "__h12_type__", None)
        if kind == "money":
            return {MONEY_TAG: money_payload(obj)}
        if kind == "quantity":
            return {QUANTITY_TAG: quantity_payload(obj)}
        return super().encode_other(obj, stack)

    def decode_extension(self, tag, payload):
        if tag == MONEY_TAG:
            fields = _fields(payload, ("amount", "currency"))
            try:
                amount = decimal.Decimal(fields["amount"])
            except (decimal.InvalidOperation, TypeError):
                raise Unrepresentable("money amount must be a decimal string") from None
            money = Money(amount, fields["currency"])
            money_payload(money)
            return money
        if tag == QUANTITY_TAG:
            fields = _fields(payload, ("unit", "value"))
            if fields["unit"] not in UNITS:
                raise Unrepresentable(f"unknown unit {fields['unit']!r}")
            try:
                value = decimal.Decimal(fields["value"])
            except decimal.InvalidOperation:
                raise Unrepresentable("quantity value must be a decimal string") from None
            if not value.is_finite() or not math.isfinite(magnitude := float(value)):
                raise Unrepresentable("quantity magnitude must be finite")
            return Quantity(magnitude, fields["unit"])
        return super().decode_extension(tag, payload)


def _fields(payload, names):
    if not isinstance(payload, dict) or sorted(payload) != sorted(names):
        raise Unrepresentable(f"payload must have exactly {', '.join(names)}")
    if not all(isinstance(payload[n], str) for n in names):
        raise Unrepresentable("payload members must be strings")
    return payload


def _tool_file(path):
    """`<tool>/<file>` when `path` is a file of a tool directory, else None."""
    path = pathlib.Path(path).resolve()
    return f"{path.parent.name}/{path.name}" if path.parent.parent == _TOOLS else None


def _codec_modules():
    """Tool-directory files that back a module object alive in this process."""
    return sorted({
        name
        for obj in gc.get_objects()
        if isinstance(obj, types.ModuleType) and getattr(obj, "__file__", None)
        and (name := _tool_file(obj.__file__))
    })


_OPENED = set()


def _audit(event, args):
    """Record every later open of a file in a tool directory (PEP 578 audit hook)."""
    if event == "open" and isinstance(args[0], (str, bytes, os.PathLike)):
        if name := _tool_file(os.fsdecode(args[0])):
            _OPENED.add(name)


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
