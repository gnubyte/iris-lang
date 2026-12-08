def invoice_total(items: list[Item], tax_rate: float) -> float:
    subtotal = sum((it.price * it.qty for it in items), 0.0)
    return round(subtotal + subtotal * tax_rate, 2)
