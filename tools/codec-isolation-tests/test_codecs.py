"""Unit tests of the ledger and calendar codecs: `python3 -m unittest discover -s tools/codec-isolation-tests -p 'test_*.py'`."""

import contextlib
import datetime
import importlib.util
import io
import pathlib
import sys
import unittest
from decimal import Decimal

ROOT = pathlib.Path(__file__).resolve().parents[2]


def _exec(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    with contextlib.redirect_stderr(io.StringIO()):
        spec.loader.exec_module(module)
    return module


# The codecs extend the default codec the Python function driver publishes under this name.
sys.modules["ata_python_function_codec"] = _exec(
    "ata_python_function_codec", ROOT / "examples/python-function/codecs/default.py"
)


def load(tool, module):
    return _exec(f"test_{module}", ROOT / "tools" / tool / f"{module}.py")


ledger = load("ledger", "ledger_codec")
calendar = load("calendar", "calendar_codec")


def text(codec, obj):
    return codec.canonical_text(codec.to_value(obj))


class Money:
    """A class foreign to the codec, as a program defines it."""

    __ledger_type__ = "money"

    def __init__(self, amount, currency):
        self.amount, self.currency = amount, currency


class Quantity:
    __ledger_type__ = "quantity"

    def __init__(self, magnitude, unit):
        self.magnitude, self.unit = magnitude, unit


class MoneyTest(unittest.TestCase):
    def test_equal_amounts_share_one_text(self):
        texts = {text(ledger, Money(a, "EUR")) for a in (Decimal("12.50"), Decimal("12.5"), Decimal("1.25E+1"))}
        self.assertEqual(texts, {'{"$x-ledger-money":{"amount":"12.5","currency":"EUR"}}'})
        self.assertEqual(text(ledger, Money(Decimal("-0.00"), "EUR")), text(ledger, Money(0, "EUR")))
        self.assertEqual(text(ledger, Money(1200, "JPY")), '{"$x-ledger-money":{"amount":"1200","currency":"JPY"}}')

    def test_different_amounts_or_currencies_differ(self):
        self.assertNotEqual(text(ledger, Money(Decimal("12.5"), "EUR")), text(ledger, Money(Decimal("12.51"), "EUR")))
        self.assertNotEqual(text(ledger, Money(Decimal("12.5"), "EUR")), text(ledger, Money(Decimal("12.5"), "USD")))

    def test_round_trip(self):
        value = ledger.to_value(Money(Decimal("-0.125"), "EUR"))
        self.assertEqual(ledger.to_value(ledger.from_value(value)), value)

    def test_refuses_floats_and_bad_currencies(self):
        for amount, currency in ((0.1, "EUR"), (Decimal("NaN"), "EUR"), (1, "eur"), (True, "EUR")):
            with self.assertRaises(ledger.Unrepresentable):
                ledger.to_value(Money(amount, currency))

    def test_currency_requires_three_ascii_letters_in_both_directions(self):
        for currency in ("ÜSD", "US1", "US!", "usd"):
            with self.subTest(currency=currency):
                with self.assertRaises(ledger.Unrepresentable):
                    ledger.to_value(Money(1, currency))
                with self.assertRaises(ledger.Unrepresentable):
                    ledger.from_value({ledger.MONEY_TAG: {"amount": "1", "currency": currency}})


class QuantityTest(unittest.TestCase):
    def test_units_and_float_noise_vanish(self):
        kg = text(ledger, Quantity(1.5, "kg"))
        self.assertEqual(kg, '{"$x-ledger-quantity":{"unit":"kg","value":"1.5"}}')
        self.assertEqual(text(ledger, Quantity(1500, "g")), kg)
        self.assertEqual(text(ledger, Quantity(0.1 + 0.2, "kg")), text(ledger, Quantity(0.3, "kg")))

    def test_rounding_boundary_splits_neighbours(self):
        # 10.34832568455 kg exactly, reached in kg and in g: two binary64 values one rounding
        # step apart on either side of the 12-digit midpoint encode differently.
        in_kg = 9.99734743755 + 0.350978247
        in_g = 9997.34743755 + 350.978247
        self.assertLess(abs(in_kg * 1000 - in_g) / in_g, 1e-15)
        self.assertNotEqual(text(ledger, Quantity(in_kg, "kg")), text(ledger, Quantity(in_g, "g")))

    def test_inputs_lose_digits_beyond_twelve(self):
        value = ledger.from_value(ledger.to_value(Quantity(7.153135070235, "kg")))
        # The literal's nearest binary64 lies just below the decimal midpoint, so it rounds down.
        self.assertEqual((value.magnitude, value.unit), (7.15313507023, "kg"))

    def test_decoded_inputs_are_in_base_units(self):
        value = ledger.from_value(ledger.to_value(Quantity(2, "lb")))
        self.assertEqual((value.magnitude, value.unit), (0.90718474, "kg"))

    def test_refuses_unknown_units_and_non_finite(self):
        for magnitude, unit in ((1, "oz"), (float("inf"), "kg"), (True, "kg")):
            with self.assertRaises(ledger.Unrepresentable):
                ledger.to_value(Quantity(magnitude, unit))

    def test_refuses_decoded_non_finite_magnitudes(self):
        for value in ("NaN", "sNaN", "Infinity", "-Infinity", "1e9999"):
            with self.subTest(value=value), self.assertRaisesRegex(ledger.Unrepresentable, "finite"):
                ledger.from_value({ledger.QUANTITY_TAG: {"unit": "kg", "value": value}})


class DateTest(unittest.TestCase):
    def test_round_trip_and_equality(self):
        day = datetime.date(2024, 2, 29)
        self.assertEqual(text(calendar, day), '{"$x-calendar-date":"2024-02-29"}')
        self.assertEqual(calendar.from_value(calendar.to_value(day)), day)
        self.assertNotEqual(text(calendar, day), text(calendar, datetime.date(2024, 3, 1)))

    def test_refuses_datetimes_and_impossible_dates(self):
        with self.assertRaises(calendar.Unrepresentable):
            calendar.to_value(datetime.datetime(2024, 2, 29))
        for payload in ("2023-02-29", "2024-2-29"):
            with self.assertRaises(calendar.Unrepresentable):
                calendar.from_value({"$x-calendar-date": payload})


class ScopeTest(unittest.TestCase):
    def test_each_codec_refuses_the_other_tools_values(self):
        with self.assertRaises(calendar.Unrepresentable):
            calendar.from_value(ledger.to_value(Money(1, "EUR")))
        with self.assertRaises(ledger.Unrepresentable):
            ledger.from_value(calendar.to_value(datetime.date(2024, 1, 1)))
        with self.assertRaises(calendar.Unrepresentable):
            calendar.to_value(Money(1, "EUR"))
        with self.assertRaises(ledger.Unrepresentable):
            ledger.to_value(datetime.date(2024, 1, 1))


if __name__ == "__main__":
    unittest.main()
