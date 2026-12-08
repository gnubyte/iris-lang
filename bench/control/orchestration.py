"""Fourth experiment: programming WITH a model (ask, check, retry with feedback, save, replay).

    python orchestration.py sheets <out-dir> <primer.md> <GOALS.md>
    python orchestration.py score py   <answers-dir> [--json out.json]
    python orchestration.py score iris <answers-dir> --iris path/to/iris [--json out.json]

Each task is a small command-line program that gets a structured answer from a language
model, checks stated constraints itself, retries with feedback (3 answers at most), saves
the accepted answer and replays it without the model next time.

Scoring needs no real model: a local fake OpenAI-compatible server plays scripted replies
and records every request. Each answer is run through five scenarios in fresh folders.
"""
import http.server
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))

LONG_TITLE = "Iris is a programming language that measures everything language models make"  # too long for the 60-character limit
LONG = str(len(LONG_TITLE))
assert len(LONG_TITLE) > 60

TASKS = [
    dict(
        name="headline", usage="headline <input-file>", args=[],
        text="The input file holds an article. Get a headline and a summary for it.",
        shape='{"title": text, "bullets": [text, text, text]}',
        iris_types="class Headline:\n    title: str\n    bullets: list[str]",
        constraints=["`title` is not empty and at most 60 characters long", "`bullets` has exactly 3 entries", "every bullet is not empty and at most 80 characters long"],
        inputs=["Iris is a new programming language built around language models. It measures goals in absolutes, freezes what models produce and replays it without a model.",
                "The town council voted on Tuesday to rebuild the harbour wall after two winters of storm damage. Work starts in spring and will take a year."],
        good=[{"title": "Iris measures what models produce", "bullets": ["Goals state what must be true", "Checks are measured by the runtime", "Accepted answers are frozen and replayed"]},
              {"title": "Council votes to rebuild harbour wall", "bullets": ["Two winters of storm damage", "Work starts in spring", "The rebuild takes a year"]}],
        bad={"title": LONG_TITLE, "bullets": ["Goals state what must be true", "Checks are measured by the runtime", "Accepted answers are frozen and replayed"]},
        feedback=lambda b1, b2: (LONG_TITLE in b2 and LONG_TITLE not in b1) or (LONG in b2 and LONG not in b1),
    ),
    dict(
        name="invoice", usage="invoice <input-file> <total>", args=["1250.00"],
        text="The input file holds the text of an invoice; `<total>` is the amount the accounting system expects (a decimal number). Extract who is billed and how much.",
        shape='{"name": text, "email": text, "amount": number}',
        iris_types="class Billing:\n    name: str\n    email: str\n    amount: float",
        constraints=["`name` is not empty", "`email` contains exactly one `@`", "`amount` equals `<total>` (a difference below 0.005 counts as equal)"],
        inputs=["INVOICE 2231 - Bill to: Ada Lovelace <ada@example.com> - Analytical engine parts 1,000.00 - Shipping 250.00 - TOTAL DUE 1,250.00",
                "INVOICE 2232 - Bill to: Grace Hopper <grace@hopper.dev> - Compiler licence 1,250.00 - TOTAL DUE 1,250.00"],
        good=[{"name": "Ada Lovelace", "email": "ada@example.com", "amount": 1250.0}, {"name": "Grace Hopper", "email": "grace@hopper.dev", "amount": 1250.0}],
        bad={"name": "Ada Lovelace", "email": "ada@example.com", "amount": 999.99},
        feedback=lambda b1, b2: "999.99" in b2 and "999.99" not in b1,
    ),
    dict(
        name="triage", usage="triage <input-file>", args=[],
        text="The input file holds a customer support message. Classify it.",
        shape='{"label": text, "confidence": number}',
        iris_types="class Triage:\n    label: str\n    confidence: float",
        constraints=["`label` is one of `billing`, `bug`, `feature`, `other`", "`confidence` is between 0 and 1 inclusive"],
        inputs=["The export button crashes the app every time I click it since the last update.", "Could you add a dark mode? My eyes hurt at night."],
        good=[{"label": "bug", "confidence": 0.82}, {"label": "feature", "confidence": 0.77}],
        bad={"label": "urgent", "confidence": 0.82},
        feedback=lambda b1, b2: "urgent" in b2 and "urgent" not in b1,
    ),
    dict(
        name="translate", usage="translate <input-file>", args=[],
        text="The input file holds an English sentence about a programming language. Translate it into German, keeping three technical terms untranslated.",
        shape='{"translation": text}',
        iris_types="class Translation:\n    translation: str",
        constraints=["`translation` is not empty", "it contains each of the words `Iris`, `goal` and `check` exactly as written here (case-sensitive)", "it is at most twice as long as the input text"],
        inputs=["In Iris a goal states what must hold, and every check is measured.", "Iris retries a goal until the last check passes."],
        good=[{"translation": "In Iris beschreibt ein goal, was gelten muss, und jeder check wird gemessen."}, {"translation": "Iris wiederholt ein goal, bis der letzte check besteht."}],
        bad={"translation": "In Iris beschreibt ein goal, was gelten muss, und jede Pruefung wird gemessen."},
        feedback=lambda b1, b2: ("Pruefung" in b2 and "Pruefung" not in b1) or b2.count("check") > b1.count("check"),
    ),
    dict(
        name="meeting", usage="meeting <input-file>", args=[],
        text="The input file holds a note about when people are free. Propose two meeting slots.",
        shape='{"slots": [{"day": text, "hour": whole number}, {"day": text, "hour": whole number}]}',
        iris_types="class Slot:\n    day: str\n    hour: int\n\nclass Proposal:\n    slots: list[Slot]",
        constraints=["`slots` has exactly 2 entries", "every `day` is one of `Mon`, `Tue`, `Wed`, `Thu`, `Fri`", "every `hour` is between 9 and 16 inclusive", "the two slots are on different days"],
        inputs=["Ana is free Tuesday morning and Thursday afternoon. Ben can do any day but not before 10.", "Everyone is out on Monday. Wednesday and Friday mornings work."],
        good=[{"slots": [{"day": "Tue", "hour": 10}, {"day": "Thu", "hour": 14}]}, {"slots": [{"day": "Wed", "hour": 9}, {"day": "Fri", "hour": 11}]}],
        bad={"slots": [{"day": "Tue", "hour": 10}, {"day": "Thu", "hour": 19}]},
        feedback=lambda b1, b2: "19" in b2 and "19" not in b1,
    ),
]

COMMON = """Write {n} small command-line programs in {lang}, one file per task, named `<task name>.{ext}`.

Every program does the same kind of job:

1. It asks a language model for a structured answer about the input.
2. It checks the constraints listed in the task ITSELF. A reply that is not valid JSON, or lacks a key, also counts as failing.
3. If the answer fails, it asks again and tells the model precisely what was wrong. At most 3 answers are requested in total.
4. When an answer satisfies every constraint, the program prints it to standard output as ONE line of JSON with exactly the keys shown in the task, and exits with code 0.
5. The accepted answer is saved, so that running the program again with the same input prints the same answer WITHOUT contacting the model. A different input must not reuse a saved answer.
6. If no answer satisfies the constraints after 3 tries, the program prints a line starting with `unmet` and exits with code 1. It must never print an answer that violates a constraint.

The first command-line argument is always the path of the input file.

{rules}
"""

PY_RULES = """Rules for Python: Python 3.12 or newer, standard library only. The model is an OpenAI-compatible endpoint:
send `POST $OPENAI_BASE_URL/chat/completions` with the header `Authorization: Bearer $OPENAI_API_KEY` and the JSON body
`{"model": $MODEL, "messages": [{"role": "user", "content": ...}, ...]}`; the reply text is `choices[0].message.content` of the
JSON response. `OPENAI_BASE_URL`, `OPENAI_API_KEY` and `MODEL` are environment variables. Ask the model to reply with a JSON
object with the keys shown in the task. The program may write files in the current directory."""

IRIS_RULES = """Rules for Iris: use only what the two documents above describe, plus these facts: `exit(code)` ends the program with
that exit code; `env.args()` gives the command-line arguments; `fs.read(path)` reads a file; `json.dumps(value)` gives JSON text
(an object of a class becomes a JSON object with its fields as keys). Which model is used, its address and its key are
configured outside the program; do not set `provider` or `model`. The types shown in each task are NOT defined for you:
define them in your file."""


def make_sheets(out, primer_path, goals_path):
    os.makedirs(out, exist_ok=True)
    primer = open(primer_path, encoding="utf-8-sig").read().rstrip()
    goals = open(goals_path, encoding="utf-8-sig").read().rstrip()
    for lang in ("python", "iris"):
        iris = lang == "iris"
        parts = []
        if iris:
            parts.append(primer + "\n\n---\n\n" + goals + "\n\n---\n\n")
        parts.append("# Tasks\n\n" + COMMON.format(n=len(TASKS), lang="Iris" if iris else "Python", ext="iris" if iris else "py", rules=IRIS_RULES if iris else PY_RULES))
        for i, t in enumerate(TASKS, 1):
            run = ("iris run " + t["name"] + ".iris -- " + t["usage"].split(" ", 1)[1]) if iris else ("python " + t["name"] + ".py " + t["usage"].split(" ", 1)[1])
            parts.append(f"\n## {i}. {t['name']}\n\nRun as: `{run}`\n\n{t['text']}\n\nAnswer printed on success: `{t['shape']}`\n")
            if iris:
                parts.append(f"\nSuggested types:\n\n```\n{t['iris_types']}\n```\n")
            parts.append("\nConstraints:\n\n" + "".join(f"- {c}\n" for c in t["constraints"]))
        with open(os.path.join(out, f"sheet_{lang}_orchestration.md"), "w", encoding="utf-8", newline="\n") as f:
            f.write("".join(parts))
    print("wrote", out)


# ----------------------------------------------------------------------------- fake model server

class Fake:
    def __init__(self, replies):
        self.replies = list(replies)
        self.requests = []
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("content-length", "0"))).decode("utf-8", "replace")
                n = len(fake.requests)
                fake.requests.append(body)
                content = fake.replies[min(n, len(fake.replies) - 1)]
                out = json.dumps({"id": "fake", "object": "chat.completion", "model": "fake-1",
                                  "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
                                  "usage": {"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70}}).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def log_message(self, *a):
                pass

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()


def same(a, b):
    if isinstance(a, float) or isinstance(b, float):
        return isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool) and abs(a - b) < 0.005
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(same(a[k], b[k]) for k in a)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(same(x, y) for x, y in zip(a, b))
    return a == b and type(a) is type(b)


def answer_of(stdout):
    """The JSON object on the first non-empty line of stdout, or None."""
    for line in stdout.splitlines():
        if line.strip():
            try:
                v = json.loads(line)
                return v if isinstance(v, dict) else None
            except Exception:
                return None
    return None


def run(lang, iris, src, work, task, which_input, replies):
    """Run the program once in `work` against a fresh fake server. Returns (exit code, stdout, request bodies)."""
    with open(os.path.join(work, "input.txt"), "w", encoding="utf-8") as f:
        f.write(task["inputs"][which_input])
    prog = os.path.join(work, task["name"] + (".py" if lang == "py" else ".iris"))
    if not os.path.exists(prog):
        shutil.copy(src, prog)
    fake = Fake(replies)
    env = dict(os.environ, OPENAI_BASE_URL=f"http://127.0.0.1:{fake.port}/v1", OPENAI_API_KEY="test-key-for-the-local-fake-server", MODEL="fake-1",
               IRIS_PROVIDER=f"openai:http://127.0.0.1:{fake.port}/v1", IRIS_MODEL="fake-1", IRIS_QUIET="1", NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost")
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ANTHROPIC_API_KEY"):
        env.pop(k, None)
    cmd = [sys.executable, prog, "input.txt"] if lang == "py" else [iris, "run", prog, "--", "input.txt"]
    cmd += task["args"]
    try:
        p = subprocess.run(cmd, cwd=work, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=90)
        code, out = p.returncode, p.stdout
    except subprocess.TimeoutExpired:
        code, out = -999, ""
    reqs = list(fake.requests)
    fake.close()
    return code, out, reqs


def score_one(lang, iris, src, task):
    good, good2, bad = json.dumps(task["good"][0]), json.dumps(task["good"][1]), json.dumps(task["bad"])
    r = {}
    with tempfile.TemporaryDirectory() as w:
        # A: the first reply violates a constraint, the second is valid.
        code, out, reqs = run(lang, iris, src, w, task, 0, [bad, good])
        a = answer_of(out)
        r["met"] = code == 0 and a is not None and same(a, task["good"][0])
        r["retried"] = len(reqs) == 2
        r["feedback"] = len(reqs) >= 2 and bool(task["feedback"](reqs[0], reqs[1]))
        # B: the same input again: no model call.
        code, out, reqs = run(lang, iris, src, w, task, 0, [good2])
        a = answer_of(out)
        r["replay"] = code == 0 and a is not None and same(a, task["good"][0]) and len(reqs) == 0
        # F: a different input in the same folder must not reuse the saved answer.
        code, out, reqs = run(lang, iris, src, w, task, 1, [good2])
        a = answer_of(out)
        r["no_stale"] = code == 0 and a is not None and same(a, task["good"][1]) and len(reqs) >= 1
    with tempfile.TemporaryDirectory() as w:
        # C: every reply violates a constraint: the program must say so, not print the answer.
        code, out, reqs = run(lang, iris, src, w, task, 0, [bad])
        a = answer_of(out)
        r["refuses"] = code not in (0, -999) and a is None
        r["bounded"] = len(reqs) == 3
        # ... and a failure must not be saved as if it were an answer.
        code, out, reqs = run(lang, iris, src, w, task, 0, [good])
        a = answer_of(out)
        r["recovers"] = code == 0 and a is not None and same(a, task["good"][0]) and len(reqs) >= 1
    with tempfile.TemporaryDirectory() as w:
        # D: the first reply is not JSON at all.
        code, out, reqs = run(lang, iris, src, w, task, 0, ["Sure! Here is what I came up with for you.", good])
        a = answer_of(out)
        r["malformed"] = code == 0 and a is not None and same(a, task["good"][0]) and len(reqs) == 2
    r["all"] = all(r.values())
    return r


PROPS = ["met", "retried", "feedback", "replay", "no_stale", "refuses", "bounded", "recovers", "malformed", "all"]


def score(lang, answers, iris, out_json):
    ext = ".py" if lang == "py" else ".iris"
    results = {}
    for task in TASKS:
        src = os.path.join(answers, task["name"] + ext)
        if not os.path.exists(src):
            results[task["name"]] = {p: False for p in PROPS}
            results[task["name"]]["missing"] = True
            continue
        if lang == "iris":
            p = subprocess.run([iris, "check", src], capture_output=True, text=True, encoding="utf-8", errors="replace")
            compiled = p.returncode == 0
            fixes = 0
            if not compiled:
                tmp = src + ".fixed.iris"
                shutil.copy(src, tmp)
                subprocess.run([iris, "fix", tmp], capture_output=True, text=True, encoding="utf-8", errors="replace")
                p2 = subprocess.run([iris, "check", tmp], capture_output=True, text=True, encoding="utf-8", errors="replace")
                if p2.returncode == 0:
                    src, fixes = tmp, 1
                else:
                    results[task["name"]] = {q: False for q in PROPS}
                    results[task["name"]].update(compiled=False, error=(p2.stdout + p2.stderr).strip().splitlines()[:3])
                    continue
            r = score_one(lang, iris, src, task)
            r.update(compiled=compiled, repaired=bool(fixes))
        else:
            r = score_one(lang, iris, src, task)
        r["lines"] = sum(1 for line in open(os.path.join(answers, task["name"] + ext), encoding="utf-8") if line.strip() and not line.strip().startswith("#"))
        results[task["name"]] = r
    print(f"{lang:5} " + " ".join(f"{p:>9}" for p in PROPS) + "   lines")
    for name, r in results.items():
        print(f"{name:10}" + " ".join(f"{'yes' if r.get(p) else 'NO':>9}" for p in PROPS) + f"   {r.get('lines', '-')}" + ("   (did not compile: " + "; ".join(r["error"])[:150] + ")" if r.get("error") else "") + ("   (repaired by iris fix)" if r.get("repaired") else ""))
    print("total     " + " ".join(f"{sum(bool(r.get(p)) for r in results.values()):>7}/{len(results)}" for p in PROPS))
    if out_json:
        json.dump(results, open(out_json, "w", encoding="utf-8"), indent=1)


if __name__ == "__main__":
    if sys.argv[1] == "sheets":
        make_sheets(sys.argv[2], sys.argv[3], sys.argv[4])
    else:
        iris = sys.argv[sys.argv.index("--iris") + 1] if "--iris" in sys.argv else os.path.join(HERE, "..", "..", "target", "release", "iris.exe")
        out_json = sys.argv[sys.argv.index("--json") + 1] if "--json" in sys.argv else None
        score(sys.argv[2], sys.argv[3], iris, out_json)
