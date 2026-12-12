"""Invoice and shipping arithmetic for a small mail-order shop (original).

Money amounts are `Decimal`s rounded to cents half-even; masses are float kilograms.
"""

import math
from decimal import ROUND_HALF_EVEN, Decimal

CENT = Decimal("0.01")
TO_KG = {"kg": 1.0, "g": 0.001, "lb": 0.45359237}


class Money:
    __ledger_type__ = "money"

    def __init__(self, amount, currency):
        self.amount = amount
        self.currency = currency


class Quantity:
    __ledger_type__ = "quantity"

    def __init__(self, magnitude, unit):
        self.magnitude = magnitude
        self.unit = unit


def _currency(items):
    currencies = {m.currency for m in items}
    if len(currencies) != 1:
        raise ValueError(f"expected one currency, got {sorted(currencies)}")
    return currencies.pop()


def _cents(amount):
    return amount.quantize(CENT, ROUND_HALF_EVEN)


def line_total(price, count):
    if count < 0:
        raise ValueError("count must not be negative")
    return Money(_cents(price.amount * count), price.currency)


def invoice_total(lines, tax_rate):
    currency = _currency(lines)
    net = sum((m.amount for m in lines), Decimal(0))
    tax = _cents(net * Decimal(tax_rate))
    return {"net": Money(net, currency), "tax": Money(tax, currency), "gross": Money(net + tax, currency)}


def split(total, parts):
    if parts <= 0:
        raise ValueError("parts must be positive")
    cents = int(_cents(total.amount) / CENT)
    share, rest = divmod(cents, parts)
    return [Money((share + (i < rest)) * CENT, total.currency) for i in range(parts)]


def _kg(quantity):
    try:
        return quantity.magnitude * TO_KG[quantity.unit]
    except KeyError:
        raise ValueError(f"not a mass unit: {quantity.unit}") from None


def shipment_mass(items):
    total = 0.0
    for item in items:
        total += _kg(item)
    return Quantity(total, "kg")


def shipping_cost(items, rate_per_kg):
    """Billed per started half kilogram."""
    billed = math.ceil(shipment_mass(items).magnitude * 2) / 2
    return Money(_cents(rate_per_kg.amount * Decimal(str(billed))), rate_per_kg.currency)
