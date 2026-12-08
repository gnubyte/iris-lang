import re


def word_freq(text: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    for w in re.findall(r"[^\W\d_]+", text):
        w = w.lower()
        counts[w] = counts.get(w, 0) + 1
    return counts
