from collections import OrderedDict


def lru_trace(capacity: int, keys: list[str]) -> list[str]:
    cache: OrderedDict[str, None] = OrderedDict()
    evicted: list[str] = []
    for k in keys:
        if k in cache:
            cache.move_to_end(k)
        else:
            if len(cache) >= capacity:
                old, _ = cache.popitem(last=False)
                evicted.append(old)
            cache[k] = None
    return evicted
