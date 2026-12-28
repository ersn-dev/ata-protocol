"""Codec of the `calendar` example: calendar dates.

Extends the vendored default codec (`ata_python_function_codec`) with `datetime.date`
(excluding `datetime.datetime`) as `{"$x-calendar-date": "YYYY-MM-DD"}` (ISO 8601
proleptic Gregorian, years 1-9999), compared by canonical equality.
"""

import datetime
import re

import ata_python_function_codec as _default

Unrepresentable = _default.Unrepresentable
canonical_text = _default.canonical_text

DATE_TAG = "$x-calendar-date"
_ISO = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")


class Codec(_default.Codec):
    def encode_other(self, obj, stack):
        if type(obj) is datetime.date:
            return {DATE_TAG: obj.isoformat()}
        return super().encode_other(obj, stack)

    def decode_extension(self, tag, payload):
        if tag == DATE_TAG:
            if not (isinstance(payload, str) and _ISO.fullmatch(payload)):
                raise Unrepresentable("date payload must be YYYY-MM-DD")
            try:
                return datetime.date.fromisoformat(payload)
            except ValueError:
                raise Unrepresentable(f"no such date {payload}") from None
        return super().decode_extension(tag, payload)


_CODEC = Codec()
to_value = _CODEC.to_value
from_value = _CODEC.from_value
error_kind = _CODEC.error_kind
