"""Small deterministic functions with side effects: argument mutation and printed output."""

from .ops import (
    append_count,
    echo_text,
    print_then_raise,
    set_flag,
    tag_meta,
    mutate_then_raise,
    write_no_newline,
)

__all__ = [
    "append_count",
    "echo_text",
    "print_then_raise",
    "set_flag",
    "tag_meta",
    "mutate_then_raise",
    "write_no_newline",
]
