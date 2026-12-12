"""Target implementation of the mail-order ledger: integer cents and exact gram sums.

Same contract as the original, different internals: rounding works on integer minor units and
masses are summed exactly (`math.fsum`) in grams.
"""

import math
from decimal import ROUND_HALF_EVEN, Decimal

GRAMS = {"kg": 1000.0, "g": 1.0, "lb": 453.59237}


class Money:
    __ledger_type__ = "money"

    def __init__(self, amount, currency):
        self.amount = amount
        self.currency = currency

    @classmethod
    def cents(cls, cents, currency):
        return cls(Decimal(cents).scaleb(-2), currency)


class Quantity:
    __ledger_type__ = "quantity"

    def __init__(self, magnitude, unit):
        self.magnitude = magnitude
        self.unit = unit


def _to_cents(amount):
    return int(amount.scaleb(2).to_integral_value(ROUND_HALF_EVEN))


def _one_currency(items):
    currencies = sorted({m.currency for m in items})
    if len(currencies) != 1:
        raise ValueError(f"expected one currency, got {currencies}")
    return currencies[0]


def line_total(price, count):
    if count < 0:
        raise ValueError("count must not be negative")
    return Money.cents(_to_cents(price.amount * count), price.currency)


def invoice_total(lines, tax_rate):
    currency = _one_currency(lines)
    net = sum((m.amount for m in lines), Decimal(0))
    tax = _to_cents(net * Decimal(tax_rate))
    return {"net": Money(net, currency), "tax": Money.cents(tax, currency),
            "gross": Money(net + Decimal(tax).scaleb(-2), currency)}


def split(total, parts):
    if parts <= 0:
        raise ValueError("parts must be positive")
    share, rest = divmod(_to_cents(total.amount), parts)
    return [Money.cents(share + (i < rest), total.currency) for i in range(parts)]


def _grams(quantity):
    if quantity.unit not in GRAMS:
        raise ValueError(f"not a mass unit: {quantity.unit}")
    return quantity.magnitude * GRAMS[quantity.unit]


def shipment_mass(items):
    return Quantity(math.fsum(_grams(item) for item in items), "g")


def shipping_cost(items, rate_per_kg):
    """Billed per started half kilogram."""
    halves = math.ceil(shipment_mass(items).magnitude / 500)
    return Money.cents(_to_cents(rate_per_kg.amount * halves / 2), rate_per_kg.currency)
