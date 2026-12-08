import re


def parse_kv(line: str) -> tuple[str, int]:
    if "=" not in line:
        raise ValueError("missing '='")
    key, _, value = line.partition("=")
    key = key.strip()
    if not key:
        raise ValueError("empty key")
    value = value.strip()
    if not re.fullmatch(r"[+-]?[0-9]+", value):
        raise ValueError("value is not an integer")
    return (key, int(value))
