def top_k(counts: dict[str, int], k: int) -> list[str]:
    ordered = sorted(counts, key=lambda key: (-counts[key], key))
    return ordered[:max(k, 0)]
