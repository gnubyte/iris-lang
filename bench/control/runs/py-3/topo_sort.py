import heapq


def topo_sort(deps: dict[str, list[str]]) -> list[str]:
    nodes: set[str] = set(deps)
    for vs in deps.values():
        nodes.update(vs)
    prereqs: dict[str, set[str]] = {n: set() for n in nodes}
    dependents: dict[str, list[str]] = {n: [] for n in nodes}
    for item, vs in deps.items():
        for v in vs:
            if v not in prereqs[item]:
                prereqs[item].add(v)
                dependents[v].append(item)
    indeg = {n: len(prereqs[n]) for n in nodes}
    heap = [n for n in nodes if indeg[n] == 0]
    heapq.heapify(heap)
    order: list[str] = []
    while heap:
        n = heapq.heappop(heap)
        order.append(n)
        for d in dependents[n]:
            indeg[d] -= 1
            if indeg[d] == 0:
                heapq.heappush(heap, d)
    if len(order) != len(nodes):
        raise ValueError("cycle")
    return order
