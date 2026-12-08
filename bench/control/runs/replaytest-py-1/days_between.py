import re
from datetime import date


def days_between(a: str, b: str) -> int:
    def parse(s: str) -> date:
        if not isinstance(s, str) or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", s):
            raise ValueError("bad date format")
        y, m, d = int(s[0:4]), int(s[5:7]), int(s[8:10])
        try:
            return date(y, m, d)
        except ValueError:
            raise ValueError("no such date") from None

    return (parse(b) - parse(a)).days
