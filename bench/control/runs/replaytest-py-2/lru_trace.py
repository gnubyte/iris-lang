def lru_trace(capacity: int, keys: list[str]) -> list[str]:
    cache: list[str] = []  # least recently used first
    evicted: list[str] = []
    for key in keys:
        if key in cache:
            cache.remove(key)
            cache.append(key)
        else:
            if len(cache) >= capacity:
                evicted.append(cache.pop(0))
            cache.append(key)
    return evicted
