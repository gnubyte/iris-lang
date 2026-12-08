def matrix_mul(a: list[list[int]], b: list[list[int]]) -> list[list[int]]:
    cols_a = len(a[0]) if a else 0
    if cols_a != len(b):
        raise ValueError("dimension mismatch")
    if not a:
        return []
    cols_b = len(b[0]) if b else 0
    return [
        [sum(a[i][k] * b[k][j] for k in range(cols_a)) for j in range(cols_b)]
        for i in range(len(a))
    ]
