def word_freq(text: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    word: list[str] = []
    for ch in text + " ":
        if ch.isalpha():
            word.append(ch.lower())
        elif word:
            w = "".join(word)
            counts[w] = counts.get(w, 0) + 1
            word = []
    return counts
