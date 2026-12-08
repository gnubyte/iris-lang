def evaluate(e: Expr) -> float:
    match e:
        case Num(value):
            return float(value)
        case Add(left, right):
            return evaluate(left) + evaluate(right)
        case Mul(left, right):
            return evaluate(left) * evaluate(right)
        case Neg(inner):
            return -evaluate(inner)
    raise ValueError("unknown expression")
