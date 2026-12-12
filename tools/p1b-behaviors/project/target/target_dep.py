"""Target-side local dependency staged in `out` and bound via `prepare`."""

from shared_dep import tagged_code


def format_target_tag(text):
    return tagged_code(text)
