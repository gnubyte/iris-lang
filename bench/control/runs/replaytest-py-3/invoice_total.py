def invoice_total(items: list[Item], tax_rate: float) -> float:
    subtotal = sum(item.price * item.qty for item in items)
    return float(round(subtotal * (1 + tax_rate), 2))
