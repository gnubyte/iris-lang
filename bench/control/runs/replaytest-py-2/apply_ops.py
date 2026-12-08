def apply_ops(stock: dict[str, int], ops: list[Op]) -> dict[str, int]:
    result = dict(stock)
    for op in ops:
        match op:
            case AddStock(sku, qty):
                result[sku] = result.get(sku, 0) + qty
            case RemoveStock(sku, qty):
                have = result.get(sku)
                if have is None or have < qty:
                    raise ValueError("not enough stock")
                if have == qty:
                    del result[sku]
                else:
                    result[sku] = have - qty
            case Rename(old, new):
                if old not in result or new in result:
                    raise ValueError("cannot rename")
                result[new] = result.pop(old)
            case _:
                raise ValueError("unknown operation")
    return result
