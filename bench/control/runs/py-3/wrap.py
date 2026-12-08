def wrap(text: str, width: int) -> list[str]:
    pieces: list[str] = []
    for word in text.split():
        for i in range(0, len(word), width):
            pieces.append(word[i:i + width])
    lines: list[str] = []
    cur = ""
    for piece in pieces:
        if not cur:
            cur = piece
        elif len(cur) + 1 + len(piece) <= width:
            cur += " " + piece
        else:
            lines.append(cur)
            cur = piece
    if cur:
        lines.append(cur)
    return lines
