"""Unit tests of the calendar codec: `python3 -m unittest discover -s examples/calendar -p 'test_*.py'`."""

import datetime
import importlib.util
import pathlib
import sys
import unittest

HERE = pathlib.Path(__file__).resolve().parent


def _exec(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# The codec extends the default codec published by the vendored Python function driver.
sys.modules["ata_python_function_codec"] = _exec(
    "ata_python_function_codec",
    HERE / "vendor/python-function/codecs/default.py",
)
calendar = _exec("test_calendar_codec", HERE / "calendar_codec.py")


def text(codec, obj):
    return codec.canonical_text(codec.to_value(obj))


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


if __name__ == "__main__":
    unittest.main()
