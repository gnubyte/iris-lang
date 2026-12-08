def parse_kv(line: str) -> tuple[str, int]:
    if "=" not in line:
        raise ValueError("no '=' in line")
    key, _, value = line.partition("=")
    key = key.strip()
    if not key:
        raise ValueError("empty key")
    text = value.strip()
    body = text[1:] if text[:1] in ("+", "-") else text
    if not body or not (body.isascii() and body.isdigit()):
        raise ValueError("value is not an integer")
    return key, int(text)
