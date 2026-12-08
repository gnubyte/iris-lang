import heapq


def topo_sort(deps: dict[str, list[str]]) -> list[str]:
    nodes: set[str] = set(deps)
    for pre in deps.values():
        nodes.update(pre)
    indegree = {n: 0 for n in nodes}
    dependents: dict[str, list[str]] = {n: [] for n in nodes}
    for item, pre in deps.items():
        for p in set(pre):
            indegree[item] += 1
            dependents[p].append(item)
    heap = [n for n in nodes if indegree[n] == 0]
    heapq.heapify(heap)
    order: list[str] = []
    while heap:
        n = heapq.heappop(heap)
        order.append(n)
        for d in dependents[n]:
            indegree[d] -= 1
            if indegree[d] == 0:
                heapq.heappush(heap, d)
    if len(order) != len(nodes):
        raise ValueError("cycle")
    return order
