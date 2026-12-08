def apply_ops(stock: dict[str, int], ops: list[Op]) -> dict[str, int]:
    cur = dict(stock)
    for op in ops:
        if isinstance(op, AddStock):
            cur[op.sku] = cur.get(op.sku, 0) + op.qty
        elif isinstance(op, RemoveStock):
            have = cur.get(op.sku)
            if have is None or have < op.qty:
                raise ValueError("insufficient stock")
            left = have - op.qty
            if left == 0:
                del cur[op.sku]
            else:
                cur[op.sku] = left
        elif isinstance(op, Rename):
            if op.old not in cur or op.new in cur:
                raise ValueError("cannot rename")
            cur[op.new] = cur.pop(op.old)
        else:
            raise ValueError("unknown operation")
    return cur
