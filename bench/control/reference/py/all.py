# Reference answers for the hard tier (used only to validate the hidden checks).
# split_refs.py cuts this file into one file per task at the "# ---- name" markers.

# ---- calc
def calc(src: str) -> float:
    pos = 0

    def peek():
        nonlocal pos
        while pos < len(src) and src[pos] == " ":
            pos += 1
        return src[pos] if pos < len(src) else ""

    def atom():
        nonlocal pos
        c = peek()
        if c == "-":
            pos += 1
            return -atom()
        if c == "(":
            pos += 1
            v = expr()
            if peek() != ")":
                raise ValueError("expected )")
            pos += 1
            return v
        start = pos
        while pos < len(src) and (src[pos].isdigit() or src[pos] == "."):
            pos += 1
        if start == pos:
            raise ValueError("expected a number")
        try:
            return float(src[start:pos])
        except ValueError:
            raise ValueError("bad number")

    def term():
        nonlocal pos
        v = atom()
        while peek() in ("*", "/") and peek() != "":
            op = peek()
            pos += 1
            r = atom()
            if op == "/":
                if r == 0:
                    raise ValueError("division by zero")
                v /= r
            else:
                v *= r
        return v

    def expr():
        nonlocal pos
        v = term()
        while peek() in ("+", "-") and peek() != "":
            op = peek()
            pos += 1
            r = term()
            v = v + r if op == "+" else v - r
        return v

    v = expr()
    if peek() != "":
        raise ValueError("unexpected text")
    return v

# ---- topo_sort
def topo_sort(deps: dict[str, list[str]]) -> list[str]:
    items = set(deps)
    for ds in deps.values():
        items.update(ds)
    done: list[str] = []
    placed: set[str] = set()
    while len(done) < len(items):
        ready = sorted(i for i in items if i not in placed and all(d in placed for d in deps.get(i, [])))
        if not ready:
            raise ValueError("cycle")
        done.append(ready[0])
        placed.add(ready[0])
    return done

# ---- apply_ops
def apply_ops(stock: dict[str, int], ops: list[Op]) -> dict[str, int]:
    out = dict(stock)
    for op in ops:
        if isinstance(op, AddStock):
            out[op.sku] = out.get(op.sku, 0) + op.qty
        elif isinstance(op, RemoveStock):
            if out.get(op.sku, 0) < op.qty or op.sku not in out:
                raise ValueError("not enough " + op.sku)
            out[op.sku] -= op.qty
            if out[op.sku] == 0:
                del out[op.sku]
        else:
            if op.old not in out or op.new in out:
                raise ValueError("cannot rename")
            out[op.new] = out.pop(op.old)
    return out

# ---- parse_csv_line
def parse_csv_line(line: str) -> list[str]:
    fields: list[str] = []
    i = 0
    n = len(line)
    while True:
        if i < n and line[i] == '"':
            i += 1
            cur = ""
            while True:
                if i >= n:
                    raise ValueError("unterminated quote")
                if line[i] == '"':
                    if i + 1 < n and line[i + 1] == '"':
                        cur += '"'
                        i += 2
                        continue
                    i += 1
                    break
                cur += line[i]
                i += 1
            if i < n and line[i] != ",":
                raise ValueError("text after closing quote")
            fields.append(cur)
        else:
            j = line.find(",", i)
            if j < 0:
                j = n
            fields.append(line[i:j])
            i = j
        if i >= n:
            return fields
        i += 1

# ---- days_between
def days_between(a: str, b: str) -> int:
    def ordinal(s: str) -> int:
        if len(s) != 10 or s[4] != "-" or s[7] != "-":
            raise ValueError("bad date")
        parts = [s[0:4], s[5:7], s[8:10]]
        if not all(p.isascii() and p.isdigit() for p in parts):
            raise ValueError("bad date")
        y, m, d = (int(p) for p in parts)
        leap = y % 4 == 0 and (y % 100 != 0 or y % 400 == 0)
        lengths = [31, 29 if leap else 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
        if y < 1 or not 1 <= m <= 12 or not 1 <= d <= lengths[m - 1]:
            raise ValueError("no such date")
        y1 = y - 1
        return y1 * 365 + y1 // 4 - y1 // 100 + y1 // 400 + sum(lengths[: m - 1]) + d

    return ordinal(b) - ordinal(a)

# ---- wrap
def wrap(text: str, width: int) -> list[str]:
    words: list[str] = []
    for w in text.split():
        while len(w) > width:
            words.append(w[:width])
            w = w[width:]
        words.append(w)
    lines: list[str] = []
    cur = ""
    for w in words:
        if cur == "":
            cur = w
        elif len(cur) + 1 + len(w) <= width:
            cur += " " + w
        else:
            lines.append(cur)
            cur = w
    if cur:
        lines.append(cur)
    return lines

# ---- shortest_path
def shortest_path(grid: list[str]) -> int | None:
    start = end = None
    for r, row in enumerate(grid):
        for c, ch in enumerate(row):
            if ch == "S":
                start = (r, c)
            elif ch == "E":
                end = (r, c)
    if start is None or end is None:
        return None
    dist = {start: 0}
    queue = [start]
    k = 0
    while k < len(queue):
        r, c = queue[k]
        k += 1
        if (r, c) == end:
            return dist[(r, c)]
        for dr, dc in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            nr, nc = r + dr, c + dc
            if 0 <= nr < len(grid) and 0 <= nc < len(grid[nr]) and grid[nr][nc] != "#" and (nr, nc) not in dist:
                dist[(nr, nc)] = dist[(r, c)] + 1
                queue.append((nr, nc))
    return None

# ---- format_table
def format_table(rows: list[list[str]]) -> str:
    ncols = max((len(r) for r in rows), default=0)
    widths = [0] * ncols
    for r in rows:
        for i, cell in enumerate(r):
            widths[i] = max(widths[i], len(cell))
    lines = []
    for r in rows:
        cells = [(r[i] if i < len(r) else "").ljust(widths[i]) for i in range(ncols)]
        lines.append(" | ".join(cells).rstrip(" "))
    return "\n".join(lines)

# ---- lru_trace
def lru_trace(capacity: int, keys: list[str]) -> list[str]:
    cache: list[str] = []
    evicted: list[str] = []
    for k in keys:
        if k in cache:
            cache.remove(k)
        elif len(cache) == capacity:
            evicted.append(cache.pop(0))
        cache.append(k)
    return evicted

# ---- region_stats
def region_stats(sales: list[Sale]) -> dict[str, Stats]:
    totals: dict[str, float] = {}
    units: dict[str, int] = {}
    for s in sales:
        totals[s.region] = totals.get(s.region, 0.0) + s.amount
        units[s.region] = units.get(s.region, 0) + s.units
    return {r: Stats(round(totals[r], 2), units[r], round(totals[r] / units[r], 2) if units[r] else 0.0) for r in totals}
