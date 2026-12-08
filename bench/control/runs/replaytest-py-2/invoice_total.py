def invoice_total(items: list[Item], tax_rate: float) -> float:
    subtotal = sum(item.price * item.qty for item in items)
    return round(subtotal + subtotal * tax_rate, 2)
