"""Write the two task sheets:  python make_sheets.py <primer.md> <out-dir>

Both sheets carry the same wording and the same examples; only the signatures and the
error convention differ. The Iris sheet starts with the one-page primer (`iris primer`),
because the model has never seen the language.
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from tasks import TASKS, IRIS_HEADER, PY_HEADER  # noqa: E402

primer = open(sys.argv[1], encoding="utf-8-sig").read()
out = sys.argv[2]
os.makedirs(out, exist_ok=True)
tier = sys.argv[3] if len(sys.argv) > 3 else None   # optional: only the tasks of one tier
if tier:
    TASKS = [t for t in TASKS if t["tier"] == tier]

COMMON = """Write {n} functions in {lang}. For each task write ONE file named `<function name>.{ext}`
containing only that function (plus any helper functions it needs). Do not write tests,
example calls or explanations in the files.

The types below are already defined; do not define them again.

```
{header}```

{rules}

Each task shows a few examples. Your function is also measured against further checks
you cannot see, so follow the description exactly, including the error cases.
"""

PY_RULES = """Rules for Python: Python 3.12 or newer; the standard library is allowed, nothing else.
Where a task says "error", raise `ValueError`. Where it says "None", return `None`.
In the examples, `raises(f)` means that calling `f()` raises `ValueError`."""

IRIS_RULES = """Rules for Iris: use only what the primer above describes. Where a task says "error",
return `Err("...")` (the signature has a `Result[...]` return type). Where it says "None",
return `None` (the signature has an optional `T?` return type)."""


def sheet(lang):
    iris = lang == "iris"
    parts = []
    if iris:
        parts.append(primer.rstrip() + "\n\n---\n\n# Tasks\n")
    else:
        parts.append("# Tasks\n")
    parts.append(COMMON.format(n=len(TASKS), lang="Iris" if iris else "Python", ext="iris" if iris else "py",
                               header=IRIS_HEADER if iris else PY_HEADER, rules=IRIS_RULES if iris else PY_RULES))
    for i, t in enumerate(TASKS, 1):
        parts.append(f"\n## {i}. {t['name']}\n\n```\n{t['iris_sig'] if iris else t['py_sig']}\n```\n\n{t['text']}\n\nExamples (each is true):\n\n```\n"
                     + "\n".join(t["iris_examples"] if iris else t["py_examples"]) + "\n```\n")
    return "".join(parts)


for lang in ("iris", "python"):
    with open(os.path.join(out, f"sheet_{lang}{'_' + tier if tier else ''}.md"), "w", encoding="utf-8", newline="\n") as f:
        f.write(sheet(lang))
print("wrote", out)
