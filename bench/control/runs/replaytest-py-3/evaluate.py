def evaluate(e: Expr) -> float:
    if isinstance(e, Num):
        return float(e.value)
    if isinstance(e, Add):
        return evaluate(e.left) + evaluate(e.right)
    if isinstance(e, Mul):
        return evaluate(e.left) * evaluate(e.right)
    if isinstance(e, Neg):
        return -evaluate(e.inner)
    raise ValueError("unknown expression")
