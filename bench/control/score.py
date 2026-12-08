"""Score a directory of answers for the control experiment.

    python score.py py   <answers-dir> [--json out.json]
    python score.py iris <answers-dir> [--json out.json] [--iris path/to/iris]

`<answers-dir>` holds one file per task (`calc.py` / `calc.iris`) containing just the
function. A task passes when every example and every hidden check holds.

Python: `strict` requires errors to be ValueError as the task sheet says; `lenient`
accepts any exception. Iris: `compiled` is whether the answer type-checked as written;
`fixes` is the number of mechanical repairs `iris fix` applied before testing.
"""
import json
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from tasks import TASKS, IRIS_HEADER, PY_HEADER  # noqa: E402

PY_HARNESS = '''
import copy as _copy, json as _json
_LENIENT = [0]
def raises(f):
    try:
        f()
    except ValueError:
        return True
    except Exception:
        _LENIENT[0] += 1
        return False
    return False
def unchanged(f, *args):
    before = _copy.deepcopy(args)
    try:
        f(*args)
    except Exception:
        pass
    return list(before) == list(args)
_failed = []
_lenient_failed = 0
for _c in _CHECKS:
    _LENIENT[0] = 0
    try:
        _ok = bool(eval(_c))
    except Exception as _e:
        _ok = False
        _c = _c + "   -> " + type(_e).__name__ + ": " + str(_e)[:80]
    if not _ok:
        _failed.append(_c)
        if not (_LENIENT[0] and not _c.count("   -> ")):
            _lenient_failed += 1
print("@@RESULT@@" + _json.dumps({"failed": _failed, "lenient_failed": _lenient_failed, "total": len(_CHECKS)}))
'''


def score_python(task, src, work):
    checks = task["py_examples"] + task["py_hidden"]
    path = os.path.join(work, task["name"] + "_t.py")
    with open(path, "w", encoding="utf-8") as f:
        f.write(PY_HEADER + "\n" + src + "\n_CHECKS = " + repr(checks) + "\n" + PY_HARNESS)
    try:
        p = subprocess.run([sys.executable, "-I", path], capture_output=True, text=True, timeout=30)
    except subprocess.TimeoutExpired:
        return dict(passed=False, lenient=False, detail=["timeout"])
    out = p.stdout
    if "@@RESULT@@" not in out:
        return dict(passed=False, lenient=False, detail=[(p.stderr.strip().splitlines() or ["no output"])[-1]])
    r = json.loads(out.split("@@RESULT@@", 1)[1])
    return dict(passed=not r["failed"], lenient=r["lenient_failed"] == 0, detail=r["failed"], total=r["total"])


def count_errors(iris, path):
    p = subprocess.run([iris, "check", path, "--json"], capture_output=True, text=True, encoding="utf-8", errors="replace")
    try:
        doc = json.loads(p.stdout)
    except Exception:
        return 1 if p.returncode != 0 else 0, []
    diags = doc.get("diagnostics", doc if isinstance(doc, list) else [])
    errs = [d for d in diags if d.get("severity", "error") == "error"]
    return len(errs), [f'{d.get("code")}: {d.get("message", "")[:90]}' for d in errs]


def score_iris(task, src, work, iris):
    body = IRIS_HEADER + "\n" + src.rstrip() + "\n\n"
    body += 'test "examples":\n' + "".join("    assert " + e + "\n" for e in task["iris_examples"])
    if task["iris_hidden"]:
        body += '\ntest "hidden":\n' + "".join("    " + line + "\n" for line in task["iris_hidden"])
    path = os.path.join(work, task["name"] + "_t.iris")
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(body)
    before, msgs = count_errors(iris, path)
    fixes = 0
    if before:
        subprocess.run([iris, "fix", path], capture_output=True, text=True, encoding="utf-8", errors="replace")
        after, msgs2 = count_errors(iris, path)
        fixes = before - after
        if after:
            return dict(passed=False, compiled=False, fixes=fixes, detail=msgs2[:4])
    env = dict(os.environ, IRIS_QUIET="1")
    try:
        p = subprocess.run([iris, "test", path], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60, env=env)
    except subprocess.TimeoutExpired:
        return dict(passed=False, compiled=before == 0, fixes=fixes, detail=["timeout"])
    detail = [] if p.returncode == 0 else [l for l in (p.stdout + p.stderr).splitlines() if l.strip()][:6]
    return dict(passed=p.returncode == 0, compiled=before == 0, fixes=fixes, detail=detail)


def main():
    lang, answers = sys.argv[1], sys.argv[2]
    out_json = sys.argv[sys.argv.index("--json") + 1] if "--json" in sys.argv else None
    iris = sys.argv[sys.argv.index("--iris") + 1] if "--iris" in sys.argv else os.path.join(HERE, "..", "..", "target", "release", "iris.exe")
    only = sys.argv[sys.argv.index("--only") + 1].split(",") if "--only" in sys.argv else None
    ext = ".py" if lang == "py" else ".iris"
    results = {}
    with tempfile.TemporaryDirectory() as work:
        for task in TASKS:
            if only and task["name"] not in only:
                continue
            path = os.path.join(answers, task["name"] + ext)
            if not os.path.exists(path):
                results[task["name"]] = dict(passed=False, missing=True, detail=["no answer file"], tier=task["tier"])
                continue
            src = open(path, encoding="utf-8").read()
            r = score_python(task, src, work) if lang == "py" else score_iris(task, src, work, iris)
            r["tier"] = task["tier"]
            results[task["name"]] = r
    for tier in ("basic", "hard", "large"):
        rs = [r for r in results.values() if r["tier"] == tier]
        if not rs:
            continue
        line = f"{lang} {tier}: {sum(r['passed'] for r in rs)}/{len(rs)} tasks pass"
        if lang == "py":
            line += f" (lenient about the exception type: {sum(bool(r.get('lenient')) for r in rs)}/{len(rs)})"
        else:
            line += f" (type-checked as written: {sum(bool(r.get('compiled')) for r in rs)}/{len(rs)}, mechanical fixes applied: {sum(r.get('fixes', 0) for r in rs)})"
        print(line)
    for name, r in results.items():
        if not r["passed"]:
            print(f"  FAIL {name}:")
            for d in r["detail"][:6]:
                print(f"      {d}")
    if out_json:
        with open(out_json, "w", encoding="utf-8") as f:
            json.dump(results, f, indent=1)


if __name__ == "__main__":
    main()
