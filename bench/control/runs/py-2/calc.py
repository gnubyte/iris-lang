def calc(src: str) -> float:
    tokens: list[tuple[str, object]] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        if ch.isspace():
            i += 1
        elif ch in "0123456789.":
            j = i
            while j < n and src[j] in "0123456789.":
                j += 1
            text = src[i:j]
            if text.count(".") > 1 or text == ".":
                raise ValueError("malformed number")
            tokens.append(("num", float(text)))
            i = j
        elif ch in "+-*/()":
            tokens.append(("op", ch))
            i += 1
        else:
            raise ValueError("unknown character")

    if not tokens:
        raise ValueError("empty expression")

    pos = 0

    def peek() -> tuple[str, object] | None:
        return tokens[pos] if pos < len(tokens) else None

    def take() -> tuple[str, object]:
        nonlocal pos
        tok = peek()
        if tok is None:
            raise ValueError("unexpected end of expression")
        pos += 1
        return tok

    def expr() -> float:
        value = term()
        while peek() in (("op", "+"), ("op", "-")):
            _, op = take()
            rhs = term()
            value = value + rhs if op == "+" else value - rhs
        return value

    def term() -> float:
        value = unary()
        while peek() in (("op", "*"), ("op", "/")):
            _, op = take()
            rhs = unary()
            if op == "*":
                value = value * rhs
            else:
                if rhs == 0:
                    raise ValueError("division by zero")
                value = value / rhs
        return value

    def unary() -> float:
        if peek() == ("op", "-"):
            take()
            return -unary()
        return factor()

    def factor() -> float:
        tok = take()
        if tok[0] == "num":
            return tok[1]  # type: ignore[return-value]
        if tok == ("op", "("):
            value = expr()
            if take() != ("op", ")"):
                raise ValueError("expected ')'")
            return value
        raise ValueError("unexpected token")

    result = expr()
    if pos != len(tokens):
        raise ValueError("unexpected trailing input")
    return float(result)
