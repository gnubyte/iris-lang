def region_stats(sales: list[Sale]) -> dict[str, Stats]:
    groups: dict[str, list] = {}
    for s in sales:
        g = groups.setdefault(s.region, [0.0, 0])
        g[0] += s.amount
        g[1] += s.units
    out: dict[str, Stats] = {}
    for region, (amount, units) in groups.items():
        average = amount / units if units else 0.0
        out[region] = Stats(round(amount, 2), units, round(average, 2))
    return out
