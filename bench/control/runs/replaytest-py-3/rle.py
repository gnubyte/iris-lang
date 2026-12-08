from itertools import groupby


def rle(s: str) -> str:
    return "".join(f"{ch}{len(list(group))}" for ch, group in groupby(s))
