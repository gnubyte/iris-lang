def format_table(rows: list[list[str]]) -> str:
    if not rows:
        return ""
    ncols = max(len(row) for row in rows)
    widths = [0] * ncols
    for row in rows:
        for i, cell in enumerate(row):
            widths[i] = max(widths[i], len(cell))
    lines: list[str] = []
    for row in rows:
        cells = [
            (row[i] if i < len(row) else "").ljust(widths[i])
            for i in range(ncols)
        ]
        lines.append(" | ".join(cells).rstrip())
    return "\n".join(lines)
