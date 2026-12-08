def region_stats(sales: list[Sale]) -> dict[str, Stats]:
    totals: dict[str, float] = {}
    units: dict[str, int] = {}
    for sale in sales:
        totals[sale.region] = totals.get(sale.region, 0.0) + sale.amount
        units[sale.region] = units.get(sale.region, 0) + sale.units
    result: dict[str, Stats] = {}
    for region, total in totals.items():
        count = units[region]
        average = round(total / count, 2) if count else 0.0
        result[region] = Stats(round(total, 2), count, average)
    return result
