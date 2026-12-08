import re


def calc(src: str) -> float:
    tokens: list = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        if ch.isspace():
            i += 1
        elif ch in "+-*/()":
            tokens.append(ch)
            i += 1
        elif ch.isdigit() or ch == ".":
            m = re.match(r"\d+\.?\d*|\.\d+", src[i:])
            if not m:
                raise ValueError("bad number")
            tokens.append(float(m.group()))
            i += len(m.group())
        else:
            raise ValueError("unknown character")
    if not tokens:
        raise ValueError("empty expression")

    pos = [0]

    def peek():
        return tokens[pos[0]] if pos[0] < len(tokens) else None

    def take():
        tok = peek()
        if tok is None:
            raise ValueError("unexpected end of expression")
        pos[0] += 1
        return tok

    def expr():
        value = term()
        while peek() in ("+", "-"):
            op = take()
            rhs = term()
            value = value + rhs if op == "+" else value - rhs
        return value

    def term():
        value = unary()
        while peek() in ("*", "/"):
            op = take()
            rhs = unary()
            if op == "*":
                value = value * rhs
            else:
                if rhs == 0:
                    raise ValueError("division by zero")
                value = value / rhs
        return value

    def unary():
        if peek() == "-":
            take()
            return -unary()
        return factor()

    def factor():
        tok = take()
        if isinstance(tok, float):
            return tok
        if tok == "(":
            value = expr()
            if take() != ")":
                raise ValueError("expected ')'")
            return value
        raise ValueError("unexpected token")

    result = expr()
    if pos[0] != len(tokens):
        raise ValueError("malformed expression")
    return float(result)
