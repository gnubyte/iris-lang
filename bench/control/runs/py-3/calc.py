import re


def calc(src: str) -> float:
    num_re = re.compile(r"[0-9]+(\.[0-9]*)?|\.[0-9]+")
    tokens: list[tuple[str, float | None]] = []
    pos = 0
    while pos < len(src):
        ch = src[pos]
        if ch in " \t\r\n":
            pos += 1
            continue
        m = num_re.match(src, pos)
        if m:
            tokens.append(("num", float(m.group())))
            pos = m.end()
        elif ch in "+-*/()":
            tokens.append((ch, None))
            pos += 1
        else:
            raise ValueError("unknown character")
    if not tokens:
        raise ValueError("empty expression")

    idx = 0

    def peek() -> str | None:
        return tokens[idx][0] if idx < len(tokens) else None

    def take() -> tuple[str, float | None]:
        nonlocal idx
        tok = tokens[idx]
        idx += 1
        return tok

    def parse_expr() -> float:
        value = parse_term()
        while peek() in ("+", "-"):
            op = take()[0]
            rhs = parse_term()
            value = value + rhs if op == "+" else value - rhs
        return value

    def parse_term() -> float:
        value = parse_unary()
        while peek() in ("*", "/"):
            op = take()[0]
            rhs = parse_unary()
            if op == "*":
                value = value * rhs
            else:
                if rhs == 0:
                    raise ValueError("division by zero")
                value = value / rhs
        return value

    def parse_unary() -> float:
        if peek() == "-":
            take()
            return -parse_unary()
        return parse_factor()

    def parse_factor() -> float:
        kind = peek()
        if kind == "num":
            return take()[1]
        if kind == "(":
            take()
            value = parse_expr()
            if peek() != ")":
                raise ValueError("missing ')'")
            take()
            return value
        raise ValueError("malformed expression")

    result = parse_expr()
    if idx != len(tokens):
        raise ValueError("malformed expression")
    return float(result)
