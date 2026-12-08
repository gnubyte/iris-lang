def apply_ops(stock: dict[str, int], ops: list[Op]) -> dict[str, int]:
    result = dict(stock)
    for op in ops:
        if isinstance(op, AddStock):
            result[op.sku] = result.get(op.sku, 0) + op.qty
        elif isinstance(op, RemoveStock):
            have = result.get(op.sku)
            if have is None or have < op.qty:
                raise ValueError("not enough stock")
            left = have - op.qty
            if left == 0:
                del result[op.sku]
            else:
                result[op.sku] = left
        elif isinstance(op, Rename):
            if op.old not in result or op.new in result:
                raise ValueError("cannot rename")
            result[op.new] = result.pop(op.old)
        else:
            raise ValueError("unknown operation")
    return result
