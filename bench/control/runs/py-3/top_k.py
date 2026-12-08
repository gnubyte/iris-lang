def top_k(counts: dict[str, int], k: int) -> list[str]:
    if k <= 0:
        return []
    return sorted(counts, key=lambda w: (-counts[w], w))[:k]
