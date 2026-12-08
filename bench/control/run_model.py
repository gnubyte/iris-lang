"""Run the Python-versus-Iris control experiments against a model endpoint, unattended.

    python run_model.py run --base-url http://127.0.0.1:11434/v1 --model qwen3.8:27b --label qwen27b
                            [--runs 3] [--tiers basic,hard,large,orchestration] [--langs py,iris]
                            [--iris path/to/iris] [--timeout 900] [--score-only]

    python run_model.py fake [--port 8765]      # replays the recorded answers in runs/ (for testing this script)

`run` speaks OpenAI-compatible chat completions (Ollama, LM Studio, vLLM, llama.cpp,
hosted endpoints). The key is read from OPENAI_API_KEY and may be empty. For every run,
language and task it sends one request with the same closed-book wording as the task
sheets, takes the answer file out of the reply, writes it to
runs/<label>-<lang>-<n>/ (or -orch- for the orchestration tasks), and then scores
everything with score.py and orchestration.py. It prints one table and writes
runs/<label>-summary.json. Nothing is run or fed back to the model: one attempt per task.

Difference from the recorded Claude Haiku runs: there an agent read a whole sheet and
wrote all files; here each task is its own request (local models have short outputs).
The task wording, examples, rules and the Iris primer are the same.
"""
import json
import os
import re
import subprocess
import sys
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import orchestration  # noqa: E402
from tasks import TASKS, IRIS_HEADER, PY_HEADER  # noqa: E402

RUNS = os.path.join(HERE, "runs")

PY_RULES = """Rules for Python: Python 3.12 or newer; the standard library is allowed, nothing else.
Where the task says "error", raise `ValueError`. Where it says "None", return `None`.
In the examples, `raises(f)` means that calling `f()` raises `ValueError`."""

IRIS_RULES = """Rules for Iris: use only what the description above covers. Where the task says "error",
return `Err("...")` (the signature has a `Result[...]` return type). Where it says "None",
return `None` (the signature has an optional `T?` return type)."""

REPLY = "Reply with the contents of the file `{file}` only, inside one code block. No explanation."


def arg(name, default=None):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else default


def function_prompt(task, lang, primer):
    iris = lang == "iris"
    ext = "iris" if iris else "py"
    parts = []
    if iris:
        parts.append(primer.rstrip() + "\n\n---\n")
    parts.append(f"Write one function in {'Iris' if iris else 'Python'}: the file `{task['name']}.{ext}` containing only that function "
                 "(plus any helper functions it needs). Do not write tests, example calls or explanations.\n\n"
                 "The types below are already defined; do not define them again.\n\n```\n" + (IRIS_HEADER if iris else PY_HEADER) + "```\n\n"
                 + (IRIS_RULES if iris else PY_RULES) + "\n\n"
                 "The task shows a few examples. Your function is also measured against further checks you cannot see, "
                 "so follow the description exactly, including the error cases.\n")
    parts.append(f"\n## {task['name']}\n\n```\n{task['iris_sig'] if iris else task['py_sig']}\n```\n\n{task['text']}\n\nExamples (each is true):\n\n```\n"
                 + "\n".join(task["iris_examples"] if iris else task["py_examples"]) + "\n```\n\n" + REPLY.format(file=f"{task['name']}.{ext}"))
    return "".join(parts)


def orchestration_prompt(task, lang, primer, goals):
    iris = lang == "iris"
    ext = "iris" if iris else "py"
    parts = []
    if iris:
        parts.append(primer.rstrip() + "\n\n---\n\n" + goals.rstrip() + "\n\n---\n\n")
    parts.append("# Task\n\n" + orchestration.COMMON.format(n=1, lang="Iris" if iris else "Python", ext=ext,
                                                          rules=orchestration.IRIS_RULES if iris else orchestration.PY_RULES))
    usage = task["usage"].split(" ", 1)[1]
    run = f"iris run {task['name']}.iris -- {usage}" if iris else f"python {task['name']}.py {usage}"
    parts.append(f"\n## {task['name']}\n\nRun as: `{run}`\n\n{task['text']}\n\nAnswer printed on success: `{task['shape']}`\n")
    if iris:
        parts.append(f"\nSuggested types:\n\n```\n{task['iris_types']}\n```\n")
    parts.append("\nConstraints:\n\n" + "".join(f"- {c}\n" for c in task["constraints"]) + "\n" + REPLY.format(file=f"{task['name']}.{ext}"))
    return "".join(parts)


def extract(reply):
    """The answer file inside a model reply: the longest fenced code block, or the whole reply."""
    reply = re.sub(r"<think>.*?</think>", "", reply, flags=re.S)
    if "</think>" in reply:
        reply = reply.split("</think>")[-1]
    # Fences count only when they stand alone on a line: programs that handle model replies
    # often contain "```" inside string literals, and those must not end the block.
    lines = reply.split("\n")
    fences = [i for i, line in enumerate(lines) if re.fullmatch(r"\s*```[A-Za-z0-9_+-]*\s*", line)]
    if len(fences) >= 2:
        text = "\n".join(lines[fences[0] + 1:fences[-1]])      # first fence to last fence
    elif len(fences) == 1:                                      # an opened block that was cut off
        text = "\n".join(lines[fences[0] + 1:])
    else:
        text = reply
    return text.strip("\n") + "\n"


def ask(base, model, prompt, seed, timeout):
    body = json.dumps({"model": model, "messages": [{"role": "user", "content": prompt}], "seed": seed, "stream": False}).encode()
    headers = {"Content-Type": "application/json"}
    if os.environ.get("OPENAI_API_KEY"):
        headers["Authorization"] = "Bearer " + os.environ["OPENAI_API_KEY"]
    req = urllib.request.Request(base.rstrip("/") + "/chat/completions", data=body, headers=headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({})) if "127.0.0.1" in base or "localhost" in base else urllib.request.build_opener()
    with opener.open(req, timeout=timeout) as resp:
        doc = json.load(resp)
    return doc["choices"][0]["message"].get("content") or ""


def cmd_run():
    base, model, label = arg("--base-url"), arg("--model"), arg("--label")
    if not (base and model and label):
        sys.exit("usage: python run_model.py run --base-url URL --model NAME --label LABEL [--runs N] [--tiers ...] [--langs py,iris] [--iris PATH]")
    runs = int(arg("--runs", "3"))
    tiers = arg("--tiers", "basic,hard,large,orchestration").split(",")
    langs = arg("--langs", "py,iris").split(",")
    iris = os.path.abspath(arg("--iris", os.path.join(HERE, "..", "..", "target", "release", "iris.exe" if os.name == "nt" else "iris")))
    timeout = float(arg("--timeout", "900"))
    primer = subprocess.run([iris, "primer"], capture_output=True, text=True, encoding="utf-8").stdout if "iris" in langs else ""
    goals = open(os.path.join(HERE, "..", "..", "docs", "GOALS.md"), encoding="utf-8").read()
    function_tasks = [t for t in TASKS if t["tier"] in tiers]
    orch_tasks = orchestration.TASKS if "orchestration" in tiers else []
    errors = 0

    if "--score-only" not in sys.argv:
        for n in range(1, runs + 1):
            for lang in langs:
                ext = "iris" if lang == "iris" else "py"
                jobs = [(os.path.join(RUNS, f"{label}-{lang}-{n}"), t, function_prompt(t, lang, primer)) for t in function_tasks]
                jobs += [(os.path.join(RUNS, f"{label}-orch-{lang}-{n}"), t, orchestration_prompt(t, lang, primer, goals)) for t in orch_tasks]
                for folder, task, prompt in jobs:
                    os.makedirs(folder, exist_ok=True)
                    path = os.path.join(folder, f"{task['name']}.{ext}")
                    if os.path.exists(path):
                        continue                         # resume an interrupted run
                    try:
                        reply = ask(base, model, prompt, n, timeout)
                    except Exception as e:
                        errors += 1
                        print(f"  request failed for {lang} run {n} {task['name']}: {e}", file=sys.stderr)
                        continue
                    with open(path, "w", encoding="utf-8", newline="\n") as f:
                        f.write(extract(reply))
                    print(f"  wrote {os.path.relpath(path, HERE)}", flush=True)

    # ---- score
    summary = {"label": label, "model": model, "runs": runs, "request_errors": errors, "function": {}, "orchestration": {}}
    for lang in langs:
        tally = {}
        for n in range(1, runs + 1):
            folder = os.path.join(RUNS, f"{label}-{lang}-{n}")
            if function_tasks and os.path.isdir(folder):
                out = folder + ".json"
                cmd = [sys.executable, os.path.join(HERE, "score.py"), lang, folder, "--json", out, "--only", ",".join(t["name"] for t in function_tasks), "--iris", iris]
                subprocess.run(cmd, capture_output=True, text=True)
                for name, r in json.load(open(out, encoding="utf-8")).items():
                    t = tally.setdefault(r["tier"], {"passed": 0, "total": 0, "compiled": 0, "fixes": 0})
                    t["total"] += 1
                    t["passed"] += bool(r.get("passed"))
                    t["compiled"] += bool(r.get("compiled"))
                    t["fixes"] += r.get("fixes", 0) or 0
        summary["function"][lang] = tally
        otally = {p: 0 for p in orchestration.PROPS}
        ototal, lines = 0, []
        for n in range(1, runs + 1):
            folder = os.path.join(RUNS, f"{label}-orch-{lang}-{n}")
            if orch_tasks and os.path.isdir(folder):
                out = folder + ".json"
                subprocess.run([sys.executable, os.path.join(HERE, "orchestration.py"), "score", lang, folder, "--json", out, "--iris", iris], capture_output=True, text=True)
                for name, r in json.load(open(out, encoding="utf-8")).items():
                    ototal += 1
                    for p in orchestration.PROPS:
                        otally[p] += bool(r.get(p))
                    if r.get("lines"):
                        lines.append(r["lines"])
        summary["orchestration"][lang] = {"total": ototal, "props": otally, "mean_lines": round(sum(lines) / len(lines)) if lines else None}

    print(f"\nModel: {model}   label: {label}   runs per language: {runs}   closed book, one attempt, no feedback")
    if errors:
        print(f"WARNING: {errors} request(s) failed; their tasks count as not passed")
    names = {"py": "Python", "iris": "Iris"}
    print("\n| Tasks passed on the first attempt | " + " | ".join(names[l] for l in langs) + " |\n|---|" + "---|" * len(langs))
    for tier in ("basic", "hard", "large"):
        if any(tier in summary["function"][l] for l in langs):
            print(f"| {tier} | " + " | ".join(f"{summary['function'][l].get(tier, {}).get('passed', 0)} / {summary['function'][l].get(tier, {}).get('total', 0)}" for l in langs) + " |")
    if "iris" in langs and summary["function"]["iris"]:
        tot = sum(t["total"] for t in summary["function"]["iris"].values())
        print(f"\nIris answers that type-checked as written: {sum(t['compiled'] for t in summary['function']['iris'].values())} / {tot}; "
              f"mechanical repairs applied by `iris fix`: {sum(t['fixes'] for t in summary['function']['iris'].values())}")
    if orch_tasks:
        print("\n| Orchestration programs (experiment 4) | " + " | ".join(names[l] for l in langs) + " |\n|---|" + "---|" * len(langs))
        for p in orchestration.PROPS:
            print(f"| {p} | " + " | ".join(f"{summary['orchestration'][l]['props'][p]} / {summary['orchestration'][l]['total']}" for l in langs) + " |")
        print("| lines per program (mean) | " + " | ".join(str(summary["orchestration"][l]["mean_lines"]) for l in langs) + " |")
    with open(os.path.join(RUNS, f"{label}-summary.json"), "w", encoding="utf-8") as f:
        json.dump(summary, f, indent=1)
    print(f"\nanswers and per-task scores: runs/{label}-*   summary: runs/{label}-summary.json")


def cmd_fake():
    """A fake endpoint that answers every request with the recorded Claude Haiku file for that task and run."""
    import http.server
    port = int(arg("--port", "8765"))
    tiers = {t["name"]: t["tier"] for t in TASKS}
    orch = {t["name"] for t in orchestration.TASKS}

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("content-length", "0"))))
            prompt = body["messages"][-1]["content"]
            name, ext = re.findall(r"contents of the file `([a-z_]+)\.(py|iris)`", prompt)[-1]
            n = body.get("seed", 1)
            if name in orch and "command-line program" in prompt:
                folder = f"o{'py' if ext == 'py' else 'iris'}-{n}"
            elif tiers.get(name) == "large":
                folder = f"l{'py' if ext == 'py' else 'iris'}-{n}"
            else:
                folder = f"{'py' if ext == 'py' else 'iris'}-{n}"
            path = os.path.join(RUNS, folder, f"{name}.{ext}")
            content = "Here is the file.\n\n```" + ("python" if ext == "py" else "") + "\n" + open(path, encoding="utf-8").read() + "```\n" if os.path.exists(path) else "no recorded answer"
            out = json.dumps({"choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}]}).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        def log_message(self, *a):
            pass

    print(f"replaying recorded answers on http://127.0.0.1:{port}/v1", flush=True)
    http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "fake":
        cmd_fake()
    elif len(sys.argv) > 1 and sys.argv[1] == "run":
        cmd_run()
    else:
        sys.exit(__doc__)
