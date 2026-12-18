"""Local dependency module bound via manifest `files` and driver `env` PYTHONPATH."""

TAG_PREFIX = "behaviors"


def normalize_label(text):
    if not isinstance(text, str):
        raise TypeError("label must be a string")
    cleaned = "-".join(text.strip().lower().split())
    if not cleaned:
        raise ValueError("label must not be empty")
    return cleaned


def tagged_code(text):
    return f"{TAG_PREFIX}:{normalize_label(text)}"
