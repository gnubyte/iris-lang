import datetime


def _parse_date(s: str) -> datetime.date:
    if len(s) != 10 or s[4] != "-" or s[7] != "-":
        raise ValueError("bad date format")
    parts = (s[0:4], s[5:7], s[8:10])
    if not all(p.isascii() and p.isdigit() for p in parts):
        raise ValueError("bad date format")
    return datetime.date(int(parts[0]), int(parts[1]), int(parts[2]))


def days_between(a: str, b: str) -> int:
    return (_parse_date(b) - _parse_date(a)).days
