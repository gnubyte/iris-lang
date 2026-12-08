def wrap(text: str, width: int) -> list[str]:
    pieces: list[str] = []
    for word in text.split():
        for i in range(0, len(word), width):
            pieces.append(word[i : i + width])
    lines: list[str] = []
    current = ""
    for piece in pieces:
        if not current:
            current = piece
        elif len(current) + 1 + len(piece) <= width:
            current += " " + piece
        else:
            lines.append(current)
            current = piece
    if current:
        lines.append(current)
    return lines
