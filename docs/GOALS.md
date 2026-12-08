# Goals: programming with a model in the loop

A model's output is unpredictable; a program must not be. Iris resolves that with one
construct. A `goal` states **what must be true**; the runtime gets a model to produce it,
**measures** the result itself, tells the model precisely what is off, and repeats until the
checks hold or the budget runs out. What was accepted is **frozen** and replayed later
without a model.

```iris
goal summarize(article: str) -> Summary:
    """Summarize the article for a busy reader."""      # what the model is asked to do
    attempts = 4                                        # settings
    check len(result.bullets) == 3                      # criteria, measured by the runtime
    check all(len(b) <= 60 for b in result.bullets), "each bullet fits on one line"
    check result.sentiment in ["positive", "neutral", "negative"]
```

A goal is called like a function. `summarize(text)` returns `Result[Summary]`:
`Ok(value)` only when every check passed; otherwise `Err` with `kind` `goal_unmet`
(or `goal_unfrozen`, `goal_provider`, `goal_config`) and a message containing the last scoreboard.

## Checks are measurements

A `check` is an ordinary boolean expression over the goal's parameters and `result`. The
runtime does not just evaluate it — it takes it apart so the report says *what the values
were* and *how far off* they are:

| Check shape | What a miss reports | Distance |
|---|---|---|
| `a == b` on numbers | both values, `off by 1.5` | absolute difference |
| `a == b` on strings | both values, edit distance, position of the first difference | edit distance |
| `a == b` on dicts | every entry that is missing, unexpected or different: `'zip': got '9410', expected '94105'` | number of differing entries |
| `a == b` on lists, sets, objects | differing items / fields by index or name | number of differences |
| `a < b`, `<=`, `>`, `>=` | both values, `must be <= 60; off by 18` | size of the violation |
| `x in xs` / `not in` | the item and the container | 1 |
| `all(cond for x in xs)` | how many items fail and the first offender with its values | sum over failing items |
| `a and b` | each part separately | sum |
| anything else | `the condition is false` | 1 |

The scoreboard of an attempt is the list of these results. Its `closeness` (0–100 %) gives
partial credit to near misses, so "getting closer" is a number, and the model's feedback is
the list of failed checks with their measured values — never a vague "try again".

Checks may call any function, including effectful ones (`page.text(...)`,
`fs.exists(...)`); they are your code and run with your permissions.

## Settings

| Setting | Default | Meaning |
|---|---|---|
| `mode` | `"value"`, or `"actions"` if the goal has a `Page` parameter | `"value"`, `"code"` or `"actions"` |
| `attempts` | 5 (6 for code) | how many times the model may answer (or say "done") |
| `steps` | 40 | actions mode: maximum number of actions |
| `budget` | unlimited | token budget for the whole goal |
| `model`, `provider` | `claude-opus-5-5` / inferred | which model answers (see Providers) |
| `max_tokens`, `timeout`, `effort`, `temperature` | 16000, 120 s, –, – | per-request limits; `effort` for Claude models, `temperature` for OpenAI-compatible ones |
| `start` | – | actions mode: URL to open before the first step |
| `context` | – | extra instructions appended to the prompt |
| `freeze` | `True` | write the accepted result to `frozen/` |
| `heal` | `True` | actions mode: when a replay fails, let the model continue from that point |

Settings are expressions and may use the goal's parameters
(`provider = f"openai:http://127.0.0.1:{port}/v1"`).

## The three modes

### value — the model answers

The model receives the docstring, the inputs as JSON, the shape of the result type and
the checks, and replies with one JSON value. The reply is decoded *by type* — a wrong
field name, a string where a number belongs, a missing field are reported with their exact
path (`result.lines[2].amount: expected a number, found string "12"`) — and then checked.
For class-shaped results the provider is also given a JSON Schema where it supports
structured output, so the reply cannot be malformed in the first place.

Frozen as `frozen/<goal>/<hash of inputs>.json`. The same inputs replay from the file; the
checks are measured again on every replay.

### code — the model writes the function once

```iris
goal slugify(title: str) -> str:
    """Lowercase ASCII words joined by single hyphens."""
    mode = "code"
    check slugify("Hello, World!") == "hello-world"
    check slugify("  Iris   Lang  ") == "iris-lang"
```

`iris solve` (or the first `iris run`) sends the model the language primer, the signature,
the docstring, the program's own class/enum/function signatures and the checks. The reply
goes through the same pipeline as human code, with two additions:

1. **Mechanical slips are repaired silently** (`iris fix`): `&&`, `else if`, `.push`, a
   missing return type or `uses` clause never cost an attempt.
2. **The code is sandboxed.** It is compiled under the effects the goal declares with
   `uses` — none by default — so an implementation that touches the file system or network
   does not compile (E0603). It runs under a time limit while the checks are evaluated.

Compile errors and failed checks go back to the model verbatim. The accepted
implementation is frozen as `frozen/<goal>.iris` — ordinary source you can read, diff and
review — and from then on calling the goal is a normal function call with a plain return
type (`str`, not `Result[str]`). Every build re-verifies frozen implementations against
their checks; one that no longer compiles or passes is solved again (or, with `--frozen`,
reported).

### actions — the model operates a browser

A goal with a `Page` parameter lets the model act:

```iris
goal place_order(page: Page, order: Order) -> Receipt:
    """Complete the four-step order wizard with exactly the given order details."""
    steps = 60
    check page.url().endswith("/done")
    check len(page.trail()) >= 5
    check page.entered() == expected_fields(order)
    check result.code == page.text("#code").unwrap_or("?")
```

Each step the model sees the task, the actions so far, and the current page as a list of
elements with short references, and replies with one JSON action:

```
@e1 input[text] label="Street address" name="address" value=""
@e3 select label="State" name="state" value="" options=["", "CA", "NY", "TX", "WA"]
@e9 button text="Continue"
```
```json
{"tool": "fill", "ref": "@e1", "text": "12 Analytical Way"}
```

Tools: `fill`, `select`, `check`, `click`, `press`, `goto`, `wait`, and `{"done": true, "result": ...}`.
When the model says done, the checks are measured; a miss is fed back and the model keeps
working. A goal without a result completes by itself the moment every check holds.

What makes this *measurable* rather than "the model says it worked":

* **`page.entered()`** — the entry ledger. A script injected into every page reports each
  field's value on input, change, submit and page exit, so the ledger holds what was really
  in each field (including untouched defaults such as a pre-ticked checkbox).
* **`page.trail()`** — every document the browser actually loaded.
* `page.url()`, `page.text(sel)`, `page.value(sel)`, `page.exists(sel)` — the live end state.

**Frozen as a trace** (`frozen/<goal>.trace.json`): each action with durable locators
(`[name="email"]`, `#email`, `label=Email`, ...) instead of ephemeral references, and each
typed value *bound to the input it came from*:

```json
{"tool": "fill", "target": "[name=\"email\"]", "alts": ["#email", "label=Email"], "text": {"$input": "order.email"}}
```

The result is bound too (`{"code": {"$text": "#code"}, "email": {"$input": "order.email"}}`),
so a replay with different inputs types the new values and reads the new result from the page.

**Replay** runs the trace without a model and measures the same checks. **Healing**: if a
step no longer applies or the checks fail — the site changed — the model is handed the live
page, the actions so far and the exact failure, continues from there, and the corrected
trace replaces the old one. With `--frozen` the failure is reported instead:

```
replay stopped at step 11 of 18 (select "pro" in [name="plan"]): no element matches ...;
the browser is at http://127.0.0.1:60896/shipping; ERROR SHOWN ON PAGE: ZIP code must be exactly 5 digits.
```

The same browser API is available to ordinary code (`page.fill("label=Email", addr)?`), with
targets written as CSS selectors or `label=...`, `text=...`, `name=...`, `@ref`.

## Frozen artifacts and standalone programs

```
frozen/
  slugify.iris                       code goal: the implementation
  summarize/37b874bf9583e5ec.json    value goal: one file per distinct input
  place_order.trace.json             actions goal: the replayable trace
.iris/runs/                          prompts, replies and scoreboards of every attempt (not for version control)
```

Commit `frozen/`: it is the reviewable record of what a model contributed.

| Mode | Behaviour |
|---|---|
| default | replay what is frozen and still passes; ask a model for the rest |
| `--frozen` | never call a model: a missing or failing artifact is an error (CI, production) |
| `--resolve` | ignore frozen artifacts and solve again |

`iris build program.iris -o program.exe` embeds the program and its frozen artifacts into
one executable that runs anywhere with no Iris installation and never calls a model
(unless `IRIS_LIVE=1`). It still measures every check on every run.

## Providers

| `provider` / `--provider` | Talks to | Credentials |
|---|---|---|
| `anthropic` (default for `claude-*` models) | Anthropic Messages API | `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN`; `ANTHROPIC_BASE_URL` |
| `openai:<base url>` | any OpenAI-compatible `/chat/completions` | `OPENAI_API_KEY` (optional for local servers) |
| `ollama` or `model = "ollama/<name>"` | Ollama at `localhost:11434` | – |
| `model = "lmstudio/<name>"` | LM Studio at `localhost:1234` | – |
| `cmd:<command line>` | a program: prompt on stdin, completion on stdout | – |
| `script:<file>` | canned replies separated by `%%%` lines (tests, demos) | – |
| `file:<dir>` | writes `request-N.md`, waits for `response-N.txt` (a person or another agent answers) | – |

The protocol is deliberately plain text in, plain text out — no vendor tool-calling API —
so any model that can follow instructions can drive any goal. Claude models are sent
`effort` (not `temperature`, which they reject) and opt into the server-side refusal fallback.

## Logs and training data

Every attempt is logged under `.iris/runs/` as readable Markdown and as a line in
`attempts.jsonl`. `iris corpus program.iris -o data.jsonl` exports the *accepted*
conversations in chat format: each one is a prompt, the repair turns, and an answer that the
compiler and the checks verified — ready-made supervised data for teaching a local model
your goals (and Iris itself).

## Writing good goals

* Check **outcomes**, not narration: `page.url()`, `page.entered()`, a value read back from
  the page — not "the model said it clicked".
* Prefer checks that **measure**: `==` against an expected value or dict gives the model a
  precise diff; a hand-rolled boolean helper only gives "false".
* For code goals, checks are examples: cover the edge cases you care about (empty input,
  errors, boundaries). Add a property with `all(... for x in samples)`.
* Keep effects off by default. A code goal that needs none cannot do anything but compute.
* Put anything the model must know but cannot see into the docstring or `context`.
