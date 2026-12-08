def with_discount(items: list[Item], percent: float) -> list[Item]:
    out: list[Item] = []
    for it in items:
        price = it.price * (1 - percent / 100) if it.price > 10.0 else it.price
        out.append(Item(it.name, price, it.qty))
    return out
