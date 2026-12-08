# Control experiment: the same tasks in Python and in Iris

The fluency benchmark showed that a model can write Iris. It did not show how that compares
with a language the model was trained on. This experiment adds the control.

## Design

* 22 tasks: the 12 of `../suite.iris` ("basic") and 10 harder ones ("hard": an expression
  evaluator, a CSV line parser, date arithmetic, topological sort, breadth-first search, ...).
* One wording per task, with the same examples in both languages (`tasks.py`). The hard
  tasks are also measured against hidden checks the model never sees (10 per task on average).
* Same model for both arms: Claude Haiku 5.5, three independent runs per language.
* Closed book, one attempt, no feedback: the model reads the task sheet and writes one file
  per task. It may not run anything. The Python arm may use the standard library.
* The Iris sheet starts with the one-page primer (`iris primer`); that page is all the model
  knows about the language. The sheets are `sheet_python.md` and `sheet_iris.md`.
* The hidden checks were validated against reference answers in both languages
  (`reference/`), and the scorer was confirmed to fail deliberately broken answers.

```sh
python make_sheets.py primer.md .          # the two sheets
python score.py py   runs/py-1             # score a directory of answers
python score.py iris runs/iris-1
```

## Result (2026-11-21)

| | Python | Iris |
|---|---|---|
| Basic tasks passed, first attempt | 36 / 36 | 36 / 36 |
| Hard tasks passed, first attempt (incl. hidden checks) | 30 / 30 | 30 / 30 |
| Answers that failed to compile / raised the wrong exception type | 0 | 0 |
| Mechanical repairs needed from `iris fix` | n/a | 0 |
| Lines written (3 runs) | 1111 | 1353 |
| Model time per run of 22 tasks | 67–73 s | 89–96 s |
| Tokens per run | about 80,000 | about 88,000 |

The answers and per-task scores are in `runs/`.

## What this does and does not show

**It shows parity, not superiority.** A small model, given one page, wrote a language it
had never seen with the same first-attempt correctness as Python: 66 of 66 files
type-checked as written and passed every check. The claim "frictionless to pick up" holds
for this model at this difficulty.

**It does not show that Iris is better than Python for a model.** Both arms hit the
ceiling, so these tasks cannot separate the languages for a model of this strength. Iris
cost about a quarter more time and a tenth more tokens (the primer is read each run, and
there is no standard library to lean on: 15 of the 66 Python answers imported one).

**Where a difference could still appear, and has not been measured:**

* a weaker model (the target is a local model of about 27B parameters), where Python's
  silent failure modes and Iris's checker matter more;
* larger programs, where aliasing, exceptions and undeclared side effects accumulate;
* the retry loop: with zero failures there was nothing to repair here. The second
  experiment below measures that part directly, with seeded defects.

## Second experiment: what happens when the answer is wrong

The first experiment produced no wrong answers, so it could not say anything about
validation. This one seeds the same 32 defects into correct Python and Iris answers and
records the first stage that rejects each (`python mutants.py`, results in `mutants.json`):

| Defect class | n | Python: before running / visible example / hidden check only | Iris: before running / visible example / hidden check only |
|---|---|---|---|
| Misspelled name or field | 5 | 0 / 5 / 0 | 5 / 0 / 0 |
| Wrong type | 5 | 0 / 5 / 0 | 5 / 0 / 0 |
| Missing `return` | 5 | 0 / 5 / 0 | 5 / 0 / 0 |
| Possibly-absent lookup used as a value | 4 | 0 / 2 / 2 | 4 / 0 / 0 |
| Method from another language (`.push`, `.length`) | 5 | 0 / 5 / 0 | 5 / 0 / 0 (4 repaired by `iris fix`) |
| Modifies the caller's data | 3 | 0 / 0 / 3 | 3 / 0 / 0 (1 cannot be written at all) |
| Logic error (control) | 5 | 0 / 3 / 2 | 0 / 3 / 2 |
| **Total** | **32** | **0 / 25 / 7** | **27 / 3 / 2** |

* Iris rejected 27 of 32 without running anything, in a median of 21 ms, each with a
  coded message naming the place; 4 of those it also repaired by itself. Python's own
  toolchain rejected none before running.
* "Hidden check only" is the dangerous column: the program passes every example its
  author can see. In Python that was 7 of 32, five of them real hazards (a missing-key
  path, and three functions that silently change their caller's data). In Iris only the
  two control defects got that far.
* Logic errors behave identically in both languages. Types do not find an off-by-one;
  only checks do, which is why goals carry checks.

Limits: the defects were chosen and written by the author of Iris, not sampled from model
output; Python was measured with its own toolchain only (a third-party type checker would
catch some of classes A–E if the code is annotated, and none of the caller-data class);
32 defects over 12 small functions is a small sample.

## Third experiment: larger tasks, defects the model makes by itself

The seeded defects above were hand-picked. To collect natural ones, two larger tasks with
many interacting rules were added (`tasks_large.py`: a bank ledger with fees, freezing and
strict amount syntax, and a small stack machine with labels, calls and up-front
validation), each with 13–38 hidden checks. Same model, closed book, one attempt, five
runs per language (`runs/lpy-*`, `runs/liris-*`).

| | Python | Iris |
|---|---|---|
| Tasks passed, first attempt | 10 / 10 | 9 / 10 |
| Failures rejected before running | – | 1 of 1 |
| Failures that ran and gave a wrong result | 0 | 0 |

The one Iris failure: after `if v is None: return Err(...)` the model wrote
`v.unwrap_or(0)`. In Iris `v` is already a plain `int` there, so the compiler rejected the
file (`E0205: int has no method unwrap_or`). The program was never run and nothing wrong
was produced, but it is still a failed first attempt, and Python had none. This slip is
harmless and mechanical; `iris fix` should repair it (drop the redundant call) and today
does not.

So on natural output from this model the count is Python 76 / 76 and Iris 75 / 76 across
all three tiers. The measured advantage of Iris remains what the second experiment shows:
where a wrong program gets stopped, not how often a strong model writes one.

## Fourth experiment: programming with a model in the loop

The first three experiments ask for plain functions. This one asks for what Iris is
built for (`orchestration.py`): five small command-line programs that get a structured
answer from a model, check stated constraints themselves, retry with precise feedback
(three answers at most), save the accepted answer, and replay it without the model.

* Same wording for both arms. Python: standard library only, against an OpenAI-compatible
  endpoint. Iris: the primer plus `docs/GOALS.md`; a `goal` with `check` lines is the
  intended solution. Same model (Claude Haiku 5.5), closed book, one attempt, three runs
  per language, so 15 programs each.
* Scored with no real model: a local fake endpoint plays scripted replies and records
  every request. Each program runs through five scenarios in fresh folders. The scorer
  was validated against reference answers in both languages.

| Property (15 programs per language) | Python | Iris |
|---|---|---|
| Accepts the valid second answer after an invalid first one | 15 | 15 |
| Makes exactly one retry | 15 | 15 |
| The retry tells the model what was wrong, specifically | 15 | 15 |
| Second run with the same input makes no request | 15 | 15 |
| A different input does not reuse the saved answer | 15 | 15 |
| When every answer is invalid: exits 1 and prints no answer | 15 | 15 |
| Stops after 3 requests | 15 | 15 |
| A failure is not saved as if it were an answer | 15 | 15 |
| A reply that is not JSON is treated as a failed attempt | 15 | 15 |
| **All nine** | **15 / 15** | **15 / 15** |
| Lines the model wrote per program (mean, range) | 116 (101–128) | 24 (21–29) |
| Characters per program (mean) | 4,404 | 875 |
| Model time for the five programs | 123–124 s | 36–39 s |
| Type-checked as written / needed `iris fix` | n/a | 15 / 0 |

**Correctness is equal again.** This model writes the retry loop, the feedback, the cache
keyed by input and the failure path correctly in Python every time.

**The cost is not equal.** The Iris programs are about a fifth of the size and took the
model about a third of the time, because the retry loop, the feedback wording, the
decoding of the reply, the saving and the replay are not written at all: they are what
`goal` means. In Python each program carries its own copy of that machinery, and each
copy is something a reviewer has to read and a weaker model can get wrong.

Limits: 15 programs per arm, one model, five similar tasks; the scenarios test the
behaviours listed and nothing else; "tells the model what was wrong" is detected by a
distinctive value from the bad reply appearing in the second request, a proxy. The Iris
sheet is long (21 KB with the goal documentation) against 4 KB for Python, so Iris costs
more input tokens per run even though it needs far fewer output tokens. Nothing here
measures a weaker model.

To run the same experiment against another model, give it the two sheets under the same
rules and score the two answer directories. For an OpenAI-compatible endpoint the basic
tier also runs unattended:

```sh
iris solve bench/suite.iris --resolve --provider "openai:https://<host>:<port>/v1" --model <name>
```

(The key is read from `OPENAI_API_KEY`; for a self-signed certificate set `CURL_CA_BUNDLE`
to the certificate file.)
