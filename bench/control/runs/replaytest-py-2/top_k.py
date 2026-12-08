def top_k(counts: dict[str, int], k: int) -> list[str]:
    return sorted(counts, key=lambda w: (-counts[w], w))[: max(k, 0)]
