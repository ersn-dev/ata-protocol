"""Deterministic functions whose behavior includes side effects.

Each function covers one behavior: changing a list or dict argument in place, changing a
keyword-only argument, printing with ``print`` or ``sys.stdout.write``, and raising after
printing or after changing an argument.
"""

import sys


def append_count(items: list[int], value: int) -> int:
    """Append ``value`` to ``items`` and return the new length."""
    items.append(value)
    return len(items)


def set_flag(table: dict[str, int], key: str) -> None:
    """Set ``table[key]`` to the number of keys already in ``table``; return nothing."""
    table[key] = len(table)


def tag_meta(name: str, *, meta: dict[str, str]) -> str:
    """Record ``name`` in the keyword-only ``meta`` and return the tag it gets."""
    tag = name.strip().lower()
    meta["tag"] = tag
    return tag


def echo_text(text: str) -> int:
    """Print ``text`` (ASCII or not) and its upper-case form; return its length."""
    print(text)
    print(text.upper())
    return len(text)


def write_no_newline(text: str) -> int:
    """Write ``text`` in brackets with no trailing newline; return the characters written."""
    return sys.stdout.write("[" + text + "]")


def print_then_raise(count: int) -> int:
    """Print ``count``; raise ``ValueError`` when it is negative, else return it doubled."""
    print("count:", count)
    if count < 0:
        raise ValueError("count must not be negative")
    return count * 2


def mutate_then_raise(items: list[str], limit: int) -> int:
    """Append a marker to ``items``; raise ``ValueError`` when it then holds more than ``limit``."""
    items.append("seen")
    if len(items) > limit:
        raise ValueError("too many items")
    return len(items)
