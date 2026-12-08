def format_table(rows: list[list[str]]) -> str:
    if not rows:
        return ""
    ncols = max(len(row) for row in rows)
    widths = [0] * ncols
    for row in rows:
        for j, cell in enumerate(row):
            widths[j] = max(widths[j], len(cell))
    lines: list[str] = []
    for row in rows:
        cells = [
            (row[j] if j < len(row) else "").ljust(widths[j]) for j in range(ncols)
        ]
        lines.append(" | ".join(cells).rstrip())
    return "\n".join(lines)
