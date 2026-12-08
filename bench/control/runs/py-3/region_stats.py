def region_stats(sales: list[Sale]) -> dict[str, Stats]:
    raw_totals: dict[str, float] = {}
    units: dict[str, int] = {}
    for sale in sales:
        raw_totals[sale.region] = raw_totals.get(sale.region, 0.0) + sale.amount
        units[sale.region] = units.get(sale.region, 0) + sale.units
    out: dict[str, Stats] = {}
    for region, total in raw_totals.items():
        u = units[region]
        average = round(total / u, 2) if u else 0.0
        out[region] = Stats(round(total, 2), u, average)
    return out
