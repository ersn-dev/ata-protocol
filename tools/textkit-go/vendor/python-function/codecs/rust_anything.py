"""rust-anything archive import profile codec (not part of the standard function-call profile).

Extends the default codec with the legacy types and omitted-argument conventions recorded by
rust-anything 47d5302 (import rules: tests/import_rust_anything.py):

| Native | Value |
| --- | --- |
| omitted argument (archive `{"$undefined": true}`) | `{"$x-rust-anything-undefined": true}` |
| tuple (archive `$tuple`) | `{"$x-rust-anything-tuple": [values]}` |
| set, frozenset (archive `$set`) | `{"$x-rust-anything-set": [values]}`, sorted by canonical text |
| bytearray, memoryview (archive `$bytes`) | `{"$bytes": base64}` |
| dict, any keys (archive object or `$dict`) | `{"$map": [...]}` |

In tuple/set payloads, a finite float above the plain JSON magnitude limit is represented as
`{"$x-rust-anything-float": "<binary64 hex>"}`. In-range and special floats keep the original
spelling. The old out-of-range numeric form is not valid ATA JSON.

Error kinds inherit `"error"` from the default codec (with the Python class name in `native`).
`call_args` applies rust-anything's trailing-argument convention: trailing omitted arguments
beyond the callable's required positional parameters are dropped so Python defaults apply; any
other omitted top-level argument or keyword is passed as None (rust-anything's `call_args`/`dec`).
"""

import importlib.util
import inspect
import math
import pathlib

_spec = importlib.util.spec_from_file_location(
    "ata_python_function_codec_default", pathlib.Path(__file__).with_name("default.py")
)
_default = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_default)

Unrepresentable = _default.Unrepresentable
canonical_text = _default.canonical_text

UNDEFINED_TAG = "$x-rust-anything-undefined"
TUPLE_TAG = "$x-rust-anything-tuple"
SET_TAG = "$x-rust-anything-set"
_WIDE_FLOAT_TAG = "$x-rust-anything-float"


def pack_extension_item(value):
    """Pack wide floats in a freshly encoded tuple/set item, including lists and maps."""
    if isinstance(value, list):
        for item in value:
            pack_extension_item(item)
    elif isinstance(value, dict):
        if "$map" in value:
            for entry in value["$map"]:
                pack_extension_item(entry)
        elif "$float" in value:
            number = value["$float"]
            if isinstance(number, (int, float)) and abs(number) > _default.SAFE_INT:
                value[_WIDE_FLOAT_TAG] = float(number).hex()
                del value["$float"]
    return value


class _Undefined:
    """An argument the scenario leaves out; never passed to the program."""

    __slots__ = ()

    def __repr__(self):
        return "UNDEFINED"


UNDEFINED = _Undefined()


class Codec(_default.Codec):
    def encode_other(self, obj, stack):
        if obj is UNDEFINED:
            return {UNDEFINED_TAG: True}
        if isinstance(obj, tuple):
            return {TUPLE_TAG: [pack_extension_item(self.encode(x, stack)) for x in obj]}
        if isinstance(obj, (set, frozenset)):
            # ADR-015: all NaNs are one value, so distinct NaN objects would repeat an element,
            # which decode refuses. Refuse it here too, as the default codec does for map keys.
            texts = {}
            for x in obj:
                value = pack_extension_item(self.encode(x, stack))
                text = canonical_text(value)
                if text in texts:
                    raise Unrepresentable(f"two set elements encode as {text}")
                texts[text] = value
            return {SET_TAG: [texts[t] for t in sorted(texts)]}
        if isinstance(obj, (bytearray, memoryview)):
            return self.encode(bytes(obj), stack)
        return super().encode_other(obj, stack)

    def decode_extension(self, tag, payload):
        if tag == UNDEFINED_TAG and payload is True:
            return UNDEFINED
        if tag == _WIDE_FLOAT_TAG and isinstance(payload, str):
            try:
                number = float.fromhex(payload)
            except (ValueError, OverflowError):
                raise Unrepresentable(f"invalid {tag} payload") from None
            if math.isfinite(number) and abs(number) > _default.SAFE_INT and number.hex() == payload:
                return number
            raise Unrepresentable(f"invalid {tag} payload")
        if tag == TUPLE_TAG and isinstance(payload, list):
            return tuple(self.from_value(x) for x in payload)
        if tag == SET_TAG and isinstance(payload, list):
            items = [self.from_value(x) for x in payload]
            try:
                out = set(items)
            except TypeError:
                raise Unrepresentable("set element is not hashable") from None
            if len(out) != len(items):
                raise Unrepresentable("set elements repeat")
            return out
        return super().decode_extension(tag, payload)

    def call_args(self, fn, args, kwargs):
        keep = _required_count(fn)
        args = list(args)
        while len(args) > keep and args[-1] is UNDEFINED:
            args.pop()
        for value in [*args, *kwargs.values()]:
            if value is not UNDEFINED:
                _reject_nested(value, ())
        return (
            [None if a is UNDEFINED else a for a in args],
            {k: None if v is UNDEFINED else v for k, v in kwargs.items()},
        )


def _required_count(fn):
    """How many leading positional parameters of `fn` have no default (rust-anything's rule)."""
    try:
        params = inspect.signature(fn).parameters.values()
    except (TypeError, ValueError):
        return 0
    count = 0
    for p in params:
        if p.kind not in (p.POSITIONAL_ONLY, p.POSITIONAL_OR_KEYWORD) or p.default is not p.empty:
            break
        count += 1
    return count


def _reject_nested(value, stack):
    """An omitted argument is meaningful only as a whole argument, never inside one."""
    if value is UNDEFINED:
        raise Unrepresentable(f"{UNDEFINED_TAG} inside an argument")
    if isinstance(value, (list, tuple, set, frozenset, dict)) and not any(value is s for s in stack):
        items = [*value.keys(), *value.values()] if isinstance(value, dict) else value
        for x in items:
            _reject_nested(x, stack + (value,))


_CODEC = Codec()
to_value = _CODEC.to_value
from_value = _CODEC.from_value
error_kind = _CODEC.error_kind
call_args = _CODEC.call_args
