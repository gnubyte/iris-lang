def with_discount(items: list[Item], percent: float) -> list[Item]:
    result: list[Item] = []
    for item in items:
        price = item.price
        if price > 10.0:
            price = price * (100 - percent) / 100
        result.append(Item(item.name, price, item.qty))
    return result
