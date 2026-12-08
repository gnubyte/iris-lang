def parse_kv(line: str) -> tuple[str, int]:
    if "=" not in line:
        raise ValueError("missing '='")
    key, _, value = line.partition("=")
    key = key.strip()
    if not key:
        raise ValueError("empty key")
    try:
        number = int(value.strip())
    except ValueError:
        raise ValueError("value is not an integer") from None
    return key, number
