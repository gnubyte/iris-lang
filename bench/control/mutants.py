"""Defect-injection experiment: where does each language stop a wrong program?

    python mutants.py [--iris path/to/iris] [--json out.json]

The same 32 defects are seeded into correct Python and Iris answers (the reference
answers of the hard tier, plus two small ones). Each mutant is then pushed through the
stages a model-written function meets, and we record the first stage that rejects it:

    static     rejected without running it   (Python: byte-compile;  Iris: `iris check`)
    examples   fails an example the model can see
    hidden     fails only a check the model cannot see
    escaped    passes everything

The defect classes are the usual slips of generated code. Class H (plain logic errors)
is a control: no compiler can catch those, and neither language is expected to.
"""
import json
import os
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import score  # noqa: E402
from tasks import TASKS, IRIS_HEADER, PY_HEADER  # noqa: E402

CLASSES = {
    "A": "misspelled name or field",
    "B": "wrong type (text where a number is needed, ...)",
    "C": "missing return",
    "D": "lookup that may be absent used as a value",
    "E": "method from another language (.push, .length)",
    "G": "modifies the caller's data",
    "H": "logic error (control: not statically detectable)",
}

# (id, task, python old -> new, iris old -> new).  `None` for old means: `new` is the whole source.
M = [
    ("A1", "lru_trace", ("evicted.append(cache.pop(0))", "evicted.append(cach.pop(0))"), ("evicted.append(cache.pop(0))", "evicted.append(cach.pop(0))")),
    ("A2", "wrap", ("words.append(w[:width])", "words.append(wd[:width])"), ("words.append(w[:width])", "words.append(wd[:width])")),
    ("A3", "region_stats", ("units.get(s.region, 0) + s.units", "units.get(s.region, 0) + s.unit"), ("units.get(s.region, 0) + s.units", "units.get(s.region, 0) + s.unit")),
    ("A4", "format_table", ("widths[i] = max(widths[i], len(cell))", "width[i] = max(widths[i], len(cell))"), ("widths[i] = max(widths[i], len(cell))", "width[i] = max(widths[i], len(cell))")),
    ("A5", "topo_sort", ("placed.add(ready[0])", "place.add(ready[0])"), ("placed.add(first)", "place.add(first)")),
    ("B1", "lru_trace", ("len(cache) == capacity", "len(cache) == str(capacity)"), ("len(cache) == capacity", "len(cache) == str(capacity)")),
    ("B2", "region_stats", ("units.get(s.region, 0) + s.units", "units.get(s.region, 0) + s.region"), ("units.get(s.region, 0) + s.units", "units.get(s.region, 0) + s.region")),
    ("B3", "wrap", ("len(cur) + 1 + len(w) <= width", "len(cur) + 1 + w <= width"), ("len(cur) + 1 + len(w) <= width", "len(cur) + 1 + w <= width")),
    ("B4", "format_table", ('" | ".join(cells)', '" | ".join(widths)'), ('" | ".join(cells)', '" | ".join(widths)')),
    ("B5", "days_between", ("return ordinal(b) - ordinal(a)", "return ordinal(b) - a"), ("return ordinal(b)? - ordinal(a)?", "return ordinal(b)? - a")),
    ("C1", "wrap", ("\n    return lines", "\n"), ("\n    return lines", "\n")),
    ("C2", "lru_trace", ("\n    return evicted", "\n"), ("\n    return evicted", "\n")),
    ("C3", "topo_sort", ("\n    return done", "\n"), ("\n    return done", "\n")),
    ("C4", "region_stats", ("    return {r:", "    {r:"), ("\n    return out", "\n")),
    ("C5", "apply_ops", ("\n    return out", "\n"), ("\n    return out", "\n")),
    ("D1", "shortest_path", ("    if start is None or end is None:\n        return None\n", ""), ("    if start is None or end is None:\n        return None\n", "")),
    ("D2", "apply_ops", ("out.get(op.sku, 0) < op.qty", "out.get(op.sku) < op.qty"), ("have = out.get(sku, 0)", "have = out.get(sku)")),
    ("D3", "topo_sort", ("deps.get(i, [])", "deps.get(i)"), ("deps.get(i, [])", "deps.get(i)")),
    ("D4", "shortest_path", ("dist[(nr, nc)] = dist[(r, c)] + 1", "dist[(nr, nc)] = dist.get((nr, nc)) + 1"), ("here = dist.get(cell, 0)", "here = dist.get(cell)")),
    ("E1", "lru_trace", ("cache.append(k)", "cache.push(k)"), ("cache.append(k)", "cache.push(k)")),
    ("E2", "wrap", ("lines.append(cur)", "lines.push(cur)"), ("lines.append(cur)", "lines.push(cur)")),
    ("E3", "format_table", ("max(widths[i], len(cell))", "max(widths[i], cell.length)"), ("max(widths[i], len(cell))", "max(widths[i], cell.length)")),
    ("E4", "parse_csv_line", ("fields.append(cur)", "fields.add(cur)"), ("fields.append(cur)", "fields.add(cur)")),
    ("E5", "topo_sort", ("done.append(", "done.push("), ("done.append(", "done.push(")),
    ("G1", "apply_ops", ("out = dict(stock)", "out = stock"), ("out = stock", "out = stock")),
    ("G2", "median",
     (None, "def median(xs):\n    if len(xs) == 0:\n        return None\n    xs.sort()\n    n = len(xs)\n    if n % 2 == 1:\n        return xs[n // 2]\n    return (xs[n // 2 - 1] + xs[n // 2]) / 2\n"),
     (None, "def median(xs: list[float]) -> float?:\n    if len(xs) == 0:\n        return None\n    xs.sort()\n    n = len(xs)\n    if n % 2 == 1:\n        return xs[n // 2]\n    return (xs[n // 2 - 1] + xs[n // 2]) / 2.0\n")),
    ("G3", "with_discount",
     (None, "def with_discount(items, percent):\n    for i in items:\n        if i.price > 10.0:\n            i.price = i.price * (1 - percent / 100)\n    return items\n"),
     (None, "def with_discount(items: list[Item], percent: float) -> list[Item]:\n    for i in items:\n        if i.price > 10.0:\n            i.price = i.price * (1.0 - percent / 100.0)\n    return items\n")),
    ("H1", "lru_trace", ("cache.pop(0)", "cache.pop()"), ("cache.pop(0)", "cache.pop()")),
    ("H2", "wrap", ("len(cur) + 1 + len(w) <= width", "len(cur) + 1 + len(w) < width"), ("len(cur) + 1 + len(w) <= width", "len(cur) + 1 + len(w) < width")),
    ("H3", "days_between", ("y % 100 != 0", "y % 100 == 0"), ("y % 100 != 0", "y % 100 == 0")),
    ("H4", "format_table", ('.rstrip(" ")', ""), ('.rstrip(" ")', "")),
    ("H5", "topo_sort", ("ready[0]", "ready[-1]"), ("min(ready)", "max(ready)")),
]


def references(lang, ext):
    out, name, buf = {}, None, []
    for line in open(os.path.join(HERE, "reference", lang, "all." + ext), encoding="utf-8"):
        if line.startswith("# ---- "):
            if name:
                out[name] = "".join(buf)
            name, buf = line[7:].strip(), []
        elif name:
            buf.append(line)
    if name:
        out[name] = "".join(buf)
    return out


def mutate(refs, task, change):
    old, new = change
    if old is None:
        return new
    src = refs[task]
    assert old in src, f"{task}: {old!r} not found"
    return src.replace(old, new)


def main():
    iris = sys.argv[sys.argv.index("--iris") + 1] if "--iris" in sys.argv else os.path.join(HERE, "..", "..", "target", "release", "iris.exe")
    out_json = sys.argv[sys.argv.index("--json") + 1] if "--json" in sys.argv else None
    tasks = {t["name"]: t for t in TASKS}
    py_refs, iris_refs = references("py", "py"), references("iris", "iris")
    rows = []
    static_ms = {"py": [], "iris": []}
    with tempfile.TemporaryDirectory() as work:
        for mid, task, py_change, iris_change in M:
            t = tasks[task]
            visible = dict(t, py_hidden=[], iris_hidden=[])
            row = {"id": mid, "class": mid[0], "task": task}

            # ---- Python
            src = mutate(py_refs, task, py_change)
            path = os.path.join(work, f"{mid}.py")
            open(path, "w", encoding="utf-8").write(score.PY_HEADER + "\n" + src)
            t0 = time.perf_counter()
            p = subprocess.run([sys.executable, "-I", "-m", "py_compile", path], capture_output=True, text=True)
            static_ms["py"].append((time.perf_counter() - t0) * 1000)
            if p.returncode != 0:
                row["py"] = "static"
            elif not score.score_python(visible, src, work)["passed"]:
                row["py"] = "examples"
            elif not score.score_python(t, src, work)["passed"]:
                row["py"] = "hidden"
            else:
                row["py"] = "escaped"

            # ---- Iris
            src = mutate(iris_refs, task, iris_change)
            if py_change[0] is not None and iris_change[0] == iris_change[1]:
                # The defect is "forgot to copy": in Iris the same text is the correct program.
                ok = score.score_iris(t, src, work, iris)["passed"]
                row["iris"] = "impossible" if ok else "?"
                row["iris_note"] = "same text is correct: assignment copies"
            else:
                path = os.path.join(work, f"{mid}.iris")
                open(path, "w", encoding="utf-8", newline="\n").write(IRIS_HEADER + "\n" + src)
                t0 = time.perf_counter()
                n, msgs = score.count_errors(iris, path)
                static_ms["iris"].append((time.perf_counter() - t0) * 1000)
                if n:
                    row["iris"] = "static"
                    row["iris_note"] = msgs[0]
                    subprocess.run([iris, "fix", path], capture_output=True, text=True, encoding="utf-8", errors="replace")
                    n2, _ = score.count_errors(iris, path)
                    if n2 == 0:
                        fixed = open(path, encoding="utf-8").read()[len(IRIS_HEADER) + 1:]
                        if score.score_iris(t, fixed, work, iris)["passed"]:
                            row["iris_repaired"] = True
                elif not score.score_iris(visible, src, work, iris)["passed"]:
                    row["iris"] = "examples"
                elif not score.score_iris(t, src, work, iris)["passed"]:
                    row["iris"] = "hidden"
                else:
                    row["iris"] = "escaped"
            rows.append(row)

    stages = ["static", "impossible", "examples", "hidden", "escaped"]
    print(f"{'id':4} {'task':15} {'python':10} {'iris':11} note")
    for r in rows:
        note = ("repaired automatically by `iris fix`; " if r.get("iris_repaired") else "") + r.get("iris_note", "")
        print(f"{r['id']:4} {r['task']:15} {r['py']:10} {r['iris']:11} {note[:110]}")
    print()
    print(f"{'class':52} {'n':>2}  python: static/examples/hidden/escaped   iris: static(+impossible)/examples/hidden/escaped")
    for c, label in CLASSES.items():
        rs = [r for r in rows if r["class"] == c]
        py = "/".join(str(sum(r["py"] == s for r in rs)) for s in ["static", "examples", "hidden", "escaped"])
        ir = "/".join(str(sum(r["iris"] in s for r in rs)) for s in [("static", "impossible"), ("examples",), ("hidden",), ("escaped",)])
        print(f"{c} {label:50} {len(rs):>2}  {py:>20}   {ir:>20}")
    for lang in ("py", "iris"):
        print(f"{lang:5}", "  ".join(f"{s}={sum(r[lang] == s for r in rows)}" for s in stages), f"  median static check {sorted(static_ms[lang])[len(static_ms[lang]) // 2]:.0f} ms")
    print("repaired automatically by `iris fix`:", sum(bool(r.get("iris_repaired")) for r in rows))
    if out_json:
        json.dump({"rows": rows, "static_ms": static_ms}, open(out_json, "w", encoding="utf-8"), indent=1)


if __name__ == "__main__":
    main()
