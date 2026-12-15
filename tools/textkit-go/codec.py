"""textkit-go Python value codec.

Extends `drivers/python-function/codecs/rust_anything.py` by mapping Python's built-in
exception classes used by `textkit` to shared `x-` error kinds so cross-language Go
comparisons can check error kinds without matching Python class names or messages.
"""

import importlib.util
import pathlib

_RUST_ANYTHING_PATH = (
    pathlib.Path(__file__).resolve().parents[2]
    / "drivers"
    / "python-function"
    / "codecs"
    / "rust_anything.py"
)
_spec = importlib.util.spec_from_file_location("ata_textkit_go_rust_anything_codec", _RUST_ANYTHING_PATH)
if _spec is None or _spec.loader is None:
    raise ImportError(f"cannot load {_RUST_ANYTHING_PATH}")
_rust_anything = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_rust_anything)

Unrepresentable = _rust_anything.Unrepresentable

_ERROR_KINDS = (
    (ValueError, "x-value-error"),
    (TypeError, "x-type-error"),
    (AttributeError, "x-attribute-error"),
    (KeyError, "x-key-error"),
    (ZeroDivisionError, "x-zero-division"),
    (OverflowError, "x-overflow"),
    (IndexError, "x-index-error"),
)


class Codec(_rust_anything.Codec):
    def error_kind(self, exc):
        for exc_type, kind in _ERROR_KINDS:
            if isinstance(exc, exc_type):
                return kind
        return "error"


_CODEC = Codec()
to_value = _CODEC.to_value
from_value = _CODEC.from_value
error_kind = _CODEC.error_kind
call_args = _CODEC.call_args
