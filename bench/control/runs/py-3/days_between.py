import datetime
import re


def days_between(a: str, b: str) -> int:
    def to_date(s: str) -> datetime.date:
        m = re.fullmatch(r"([0-9]{4})-([0-9]{2})-([0-9]{2})", s)
        if not m:
            raise ValueError("date must be YYYY-MM-DD")
        year, month, day = (int(x) for x in m.groups())
        if year < 1:
            raise ValueError("year must be at least 1")
        return datetime.date(year, month, day)

    return to_date(b).toordinal() - to_date(a).toordinal()
