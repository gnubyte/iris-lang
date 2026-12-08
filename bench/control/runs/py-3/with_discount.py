def with_discount(items: list[Item], percent: float) -> list[Item]:
    out: list[Item] = []
    for item in items:
        if item.price > 10.0:
            price = item.price * (100.0 - percent) / 100.0
            out.append(Item(item.name, price, item.qty))
        else:
            out.append(Item(item.name, item.price, item.qty))
    return out
