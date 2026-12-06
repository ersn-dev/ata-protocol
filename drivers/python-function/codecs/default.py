"""Default value codec of the Python function driver (ADR-015).

Codec ABI (see ../README.md): `to_value(obj)`, `from_value(json)`, `error_kind(exc)`, and the
optional `call_args(fn, args, kwargs)`. This file also holds the RFC 8785 writer the driver
uses for its channel, so every codec and the driver share one canonical text.

Values: None, bool, int (short or `$int`), float (`$float`), str, bytes, list, dict (`$map`,
insertion order kept). Everything else is unrepresentable. `from_value` receives JSON as the
driver's strict reader produces it: an `int` is an integer token, a `float` is any token with a
fraction or exponent, or `-0`.
"""

import base64
import json
import math
import re

SAFE_INT = 2**53 - 1
_INT_TEXT = re.compile(r"0|-?[1-9][0-9]*")
_EXTENSION_TAG = re.compile(r"\$x-[a-z0-9][a-z0-9._/-]*")
_FLOAT_SPECIAL = {"NaN": math.nan, "inf": math.inf, "-inf": -math.inf, "-0": -0.0}
_SURROGATE = re.compile("[\ud800-\udfff]")


class Unrepresentable(ValueError):
    """A native value with no ADR-015 encoding in this codec, or an invalid ADR-015 input."""


def qualified_name(cls):
    """`module.qualname`, without the `builtins.` prefix."""
    module = getattr(cls, "__module__", None)
    if module in (None, "builtins"):
        return cls.__qualname__
    return f"{module}.{cls.__qualname__}"


def hex_kind(label):
    """`x-python-` plus the lowercase hex of the label's UTF-8 bytes: injective and a valid name."""
    return "x-python-" + label.encode("utf-8").hex()


def _scalar(text):
    """ADR-015 rule 5: a string is a sequence of Unicode scalar values (no lone surrogates)."""
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        raise Unrepresentable("string holds a lone surrogate") from None
    return text


def float_payload(x):
    if math.isnan(x):
        return "NaN"
    if math.isinf(x):
        return "inf" if x > 0 else "-inf"
    if x == 0 and math.copysign(1.0, x) < 0:
        return "-0"
    return x


class Codec:
    """The default codec; extension codecs subclass it and override the hooks at the bottom."""

    # -- native -> value --------------------------------------------------------------------

    def to_value(self, obj):
        return self.encode(obj, ())

    def encode(self, obj, stack):
        if obj is None or isinstance(obj, bool):
            return obj
        if isinstance(obj, int):
            n = int(obj)
            return n if -SAFE_INT <= n <= SAFE_INT else {"$int": str(n)}
        if isinstance(obj, float):
            return {"$float": float_payload(float(obj))}
        if isinstance(obj, str):
            return _scalar(str(obj))
        if isinstance(obj, bytes):
            return {"$bytes": base64.b64encode(obj).decode("ascii")}
        if any(obj is seen for seen in stack):
            raise Unrepresentable(f"cyclic {type(obj).__name__}")
        stack = stack + (obj,)
        if isinstance(obj, list):
            return [self.encode(x, stack) for x in obj]
        if isinstance(obj, dict):
            return {"$map": self.map_entries(obj.items(), stack)}
        return self.encode_other(obj, stack)

    def map_entries(self, items, stack):
        entries, seen = [], set()
        for key, value in items:
            k = self.encode(key, stack)
            text = canonical_text(k)
            if text in seen:
                raise Unrepresentable(f"two map keys encode as {text}")
            seen.add(text)
            entries.append([k, self.encode(value, stack)])
        return entries

    # -- value -> native --------------------------------------------------------------------

    def from_value(self, v):
        if v is None or isinstance(v, bool):
            return v
        if isinstance(v, str):
            return _scalar(v)
        if isinstance(v, int):
            if not -SAFE_INT <= v <= SAFE_INT:
                raise Unrepresentable(f"short-form integer {v} beyond 2^53-1; use $int")
            return v
        if isinstance(v, float):
            raise Unrepresentable("a JSON number with fraction, exponent or -0 is not a value; use $float")
        if isinstance(v, list):
            return [self.from_value(x) for x in v]
        if isinstance(v, dict):
            return self.from_tagged(v)
        raise Unrepresentable(f"not JSON: {type(v).__name__}")

    def from_tagged(self, v):
        tags = [k for k in v if k.startswith("$")]
        if len(tags) != 1 or len(v) != 1 + ("native" in v):
            raise Unrepresentable("a JSON object must be one tag plus an optional native note")
        if "native" in v and not isinstance(v["native"], str):
            raise Unrepresentable("native note must be a string")
        tag = tags[0]
        p = v[tag]
        if tag == "$null" and p is None:
            return None
        if tag == "$bool" and isinstance(p, bool):
            return p
        if tag == "$int" and isinstance(p, str) and _INT_TEXT.fullmatch(p):
            return int(p)
        if tag == "$float":
            return self._float(p)
        if tag == "$string" and isinstance(p, str):
            return _scalar(p)
        if tag == "$bytes" and isinstance(p, str):
            return _bytes(p)
        if tag == "$list" and isinstance(p, list):
            return [self.from_value(x) for x in p]
        if tag == "$map" and isinstance(p, list):
            return self._map(p)
        if _EXTENSION_TAG.fullmatch(tag):
            return self.decode_extension(tag, p)
        raise Unrepresentable(f"invalid {tag} value")

    @staticmethod
    def _float(p):
        if isinstance(p, str):
            if p in _FLOAT_SPECIAL:
                return _FLOAT_SPECIAL[p]
        elif isinstance(p, (int, float)) and not isinstance(p, bool):
            try:
                x = float(p)
            except OverflowError:
                raise Unrepresentable("$float payload is not finite as binary64") from None
            if math.isfinite(x) and not (x == 0 and math.copysign(1.0, x) < 0):
                return x
        raise Unrepresentable("invalid $float payload")

    def _map(self, entries):
        out = {}
        for entry in entries:
            if not isinstance(entry, list) or len(entry) != 2:
                raise Unrepresentable("a $map entry must be a [key, value] pair")
            key = self.from_value(entry[0])
            try:
                taken = key in out
            except TypeError:
                raise Unrepresentable(f"map key of type {type(key).__name__} is not hashable") from None
            if taken:
                raise Unrepresentable(f"map key {entry[0]!r} repeats or collides in Python")
            out[key] = self.from_value(entry[1])
        return out

    # -- hooks ------------------------------------------------------------------------------

    def encode_other(self, obj, stack):
        raise Unrepresentable(f"no value encoding for {qualified_name(type(obj))}")

    def decode_extension(self, tag, payload):
        raise Unrepresentable(f"extension tag {tag} needs another codec")

    def error_kind(self, exc):
        return hex_kind(qualified_name(type(exc)))


def _bytes(text):
    try:
        raw = base64.b64decode(text, validate=True)
    except ValueError:
        raise Unrepresentable("$bytes payload is not base64") from None
    if base64.b64encode(raw).decode("ascii") != text:
        raise Unrepresentable("$bytes payload must be padded with zero trailing bits")
    return raw


def check_json(v, *, value=False):
    """Enforce ADR-015 JSON limits; only core containers propagate value positions."""
    if isinstance(v, str):
        _scalar(v)
    elif isinstance(v, (int, float)):
        if not -SAFE_INT <= v <= SAFE_INT:
            raise ValueError("plain JSON number is non-finite or beyond 2^53-1")
    elif isinstance(v, list):
        for x in v:
            check_json(x, value=value)
    elif isinstance(v, dict):
        tagged = value and (len(v) == 1 or len(v) == 2 and isinstance(v.get("native"), str))
        for key, x in v.items():
            if not isinstance(key, str):
                raise TypeError("JSON member names must be strings")
            _scalar(key)
            if tagged and key == "$float":
                Codec._float(x)
            elif tagged and key == "$list" and isinstance(x, list):
                check_json(x, value=True)
            elif tagged and key == "$map" and isinstance(x, list):
                for entry in x:
                    check_json(entry, value=isinstance(entry, list) and len(entry) == 2)
            else:
                check_json(x)
    elif v is not None:
        raise TypeError(f"not JSON: {type(v).__name__}")


# -- RFC 8785 canonical text ----------------------------------------------------------------


def canonical_text(v):
    """RFC 8785 text of JSON, independent of the document's ATA value positions."""
    out = []
    _write(v, out)
    return "".join(out)


def _string(text):
    if _SURROGATE.search(text):
        raise ValueError("JSON string holds a surrogate code point")
    return json.dumps(text, ensure_ascii=False)


def _write(v, out):
    if v is None:
        out.append("null")
    elif v is True:
        out.append("true")
    elif v is False:
        out.append("false")
    elif isinstance(v, str):
        out.append(_string(v))
    elif isinstance(v, int):
        out.append(str(int(v)) if abs(v) <= SAFE_INT else es_number(float(v)))
    elif isinstance(v, float):
        out.append(es_number(v))
    elif isinstance(v, list):
        out.append("[")
        for i, x in enumerate(v):
            if i:
                out.append(",")
            _write(x, out)
        out.append("]")
    elif isinstance(v, dict):
        if not all(isinstance(k, str) for k in v):
            raise TypeError("JSON member names must be strings")
        out.append("{")
        for i, k in enumerate(sorted(v, key=lambda k: k.encode("utf-16-be", "surrogatepass"))):
            if i:
                out.append(",")
            out.append(_string(k))
            out.append(":")
            _write(v[k], out)
        out.append("}")
    else:
        raise TypeError(f"not JSON: {type(v).__name__}")


def es_number(x):
    """ECMAScript Number::toString of a finite binary64, as RFC 8785 requires."""
    if not math.isfinite(x):
        raise ValueError("JSON has no NaN or infinity")
    if x == 0:
        return "0"
    mantissa, _, exponent = repr(abs(x)).partition("e")
    whole, _, fraction = mantissa.partition(".")
    digits = whole + fraction
    point = len(whole) + (int(exponent) if exponent else 0)
    significant = digits.lstrip("0")
    point -= len(digits) - len(significant)
    digits = significant.rstrip("0")
    k, n = len(digits), point
    if k <= n <= 21:
        text = digits + "0" * (n - k)
    elif 0 < n <= 21:
        text = digits[:n] + "." + digits[n:]
    elif -6 < n <= 0:
        text = "0." + "0" * -n + digits
    else:
        e = n - 1
        text = digits[0] + ("." + digits[1:] if k > 1 else "") + "e" + ("+" if e >= 0 else "-") + str(abs(e))
    return ("-" if x < 0 else "") + text


_CODEC = Codec()
to_value = _CODEC.to_value
from_value = _CODEC.from_value
error_kind = _CODEC.error_kind
