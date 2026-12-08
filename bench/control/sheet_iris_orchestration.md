# Iris in one page (for language models)

Iris is statically typed, compiled, memory-safe Python. Write typed Python; the differences are
listed below. The compiler (`iris check --json`) reports every mistake with an exact fix, and
`iris fix` applies the mechanical ones.

## Same as Python
def, if/elif/else, for/while, break/continue, return, pass, assert, match/case, lambda,
list/dict/set/tuple literals, comprehensions, slices (`xs[1:]`, `s[::-1]`), f-strings (`f"{x:.2f}"`),
`and or not in is`, chained comparisons, `a if c else b`, tuple unpacking, keyword and default arguments,
len print range sorted reversed enumerate zip sum min max abs round any all map filter str int float bool,
and the str/list/dict/set methods under their Python names (append, pop, split, join, strip, get, items, ...).

## Different from Python
1. Parameters and return values need types; locals are inferred, and may be annotated when a
   literal is empty: `counts: dict[str, int] = {}`.
   `int float bool str None  list[T] dict[K, V] set[T] tuple[A, B]  T?` (optional)  `Result[T]  fn(A) -> R`
   A `str` is a sequence of one-character strings: `for ch in s`, `s[i]`, `ch.isalpha()`, `ch.lower()`.
2. Classes are typed records: no `__init__`, no inheritance.
       class Point:
           x: float
           y: float = 0.0
           def norm(self) -> float:
               return math.sqrt(self.x ** 2 + self.y ** 2)
           def move(mut self, dx: float):      # `mut self` to modify the object
               self.x += dx
   Construct with `Point(1.0, 2.0)` or `Point(x=1.0)`. Generic: `class Stack[T]:` with `items: list[T]`;
   `Stack([1, 2])` is a `Stack[int]`, an empty one needs the annotation `s: Stack[int] = Stack()`.
   To use different classes the same way, list the methods they share (no bodies):
       interface Shape:
           def area(self) -> float
   Every class with these methods is a `Shape`: `shapes: list[Shape] = [Circle(1.0), Square(2.0)]`.
3. Alternatives are enums whose variants carry data; `match` must cover every case.
       enum Shape:
           Circle(r: float)
           Square(side: float)
       match s:
           case Circle(r): return 3.14159 * r * r
           case Square(side): return side * side
   Build variants with `Shape.Circle(2.0)`; patterns may be nested or qualified (`case Shape.Circle(r):`),
   and `case _:` matches anything. Enums can be generic too: `enum Maybe[T]:` with `Just(value: T)`.
4. No exceptions (no try/except/raise). A function that can fail returns `Result[T]`:
       def load(path: str) -> Result[Config] uses fs:
           text = fs.read(path)?              # `?` hands the error to the caller
           if text == "":
               return Err("empty file")
           return parse(text)                 # any plain value (also a tuple or list) is wrapped in Ok automatically
   Build results with `Ok(value)` and `Err("message")`.
   Handle a Result with `match r:` / `case Ok(v):` / `case Err(e):` (e.msg is the text),
   or `r.unwrap_or(default)`, `r.is_ok()`. `int("42")` and `float("1.5")` parse text and
   return Result: write `int(s)?` or `int(s).unwrap_or(0)`.
5. `T?` means "T or None" and must be tested before use:
       x = d.get(key)                 # V?
       if x is not None:
           use(x)                     # x is a V here
   Shortcuts: `d.get(key, 0)`, `x or 0`, `x.unwrap_or(0)`.
6. Values, not references: assignment and argument passing copy. A function that modifies its
   argument declares it `mut`; a loop that modifies elements iterates `in mut`:
       def push(mut xs: list[int], x: int):
           xs.append(x)
       for p in mut points:
           p.x += 1.0
   Update nested data through the full path: `grid[i][j] = 1` (not via a temporary copy).
7. Side effects are declared after the signature: `def save(p: str) uses fs, net:`.
   Effects: fs net proc env time rand llm browser io. Pure functions declare nothing.
8. Conditions are bool. `if xs:` (non-empty) works for str/list/dict/set; for numbers write `n != 0`.
9. `int` is 64-bit and overflow is an error; `/` gives float, `//` gives int.
10. Nothing to import: there are no third-party packages. Built-in namespaces:
    math.sqrt floor ceil sin cos pi ...      json.loads(s) -> Result[Json]   json.dumps(x)
    json.parse(s, T) -> Result[T]            fs.read(p) -> Result[str]   fs.write(p, text)   fs.exists(p)
    http.get(url) -> Result[Response]        (resp.status, resp.body, resp.json())   http.post(url, body)
    time.now()  time.sleep(s)                rand.random()  rand.randint(a, b)  rand.choice(xs)
    env.args()  env.get(name) -> str?        proc.run(["cmd", "arg"]) -> Result[ProcResult]
11. Concurrency without async/await colouring: any function may wait on I/O. Run in parallel with
        t = spawn fetch(url)       # Task[T]
        page = await t             # or: results = await [t1, t2]
12. Tests are `test "name":` blocks containing `assert`; run them with `iris test`.
13. Top-level statements run in order (or define `def main()`).

## Goals: programming with a model in the loop
    goal summarize(article: str) -> Summary:
        """Summarize for a busy reader."""
        attempts = 5
        check len(result.bullets) == 3
        check all(len(b) <= 100 for b in result.bullets)
Calling `summarize(text)` asks a model for `result`, measures every `check`, reports the exact
misses back, and retries until all pass; it returns `Result[Summary]`. The accepted answer is
frozen on disk and replayed without a model next time. With `mode = "code"` the model writes
the function body once (verified by the checks, then compiled like any other code). A goal with
a `page: Page` parameter lets the model drive a browser; its actions are frozen as a replayable trace.

---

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

---

# Tasks

Write 5 small command-line programs in Iris, one file per task, named `<task name>.iris`.

Every program does the same kind of job:

1. It asks a language model for a structured answer about the input.
2. It checks the constraints listed in the task ITSELF. A reply that is not valid JSON, or lacks a key, also counts as failing.
3. If the answer fails, it asks again and tells the model precisely what was wrong. At most 3 answers are requested in total.
4. When an answer satisfies every constraint, the program prints it to standard output as ONE line of JSON with exactly the keys shown in the task, and exits with code 0.
5. The accepted answer is saved, so that running the program again with the same input prints the same answer WITHOUT contacting the model. A different input must not reuse a saved answer.
6. If no answer satisfies the constraints after 3 tries, the program prints a line starting with `unmet` and exits with code 1. It must never print an answer that violates a constraint.

The first command-line argument is always the path of the input file.

Rules for Iris: use only what the two documents above describe, plus these facts: `exit(code)` ends the program with
that exit code; `env.args()` gives the command-line arguments; `fs.read(path)` reads a file; `json.dumps(value)` gives JSON text
(an object of a class becomes a JSON object with its fields as keys). Which model is used, its address and its key are
configured outside the program; do not set `provider` or `model`. The types shown in each task are NOT defined for you:
define them in your file.

## 1. headline

Run as: `iris run headline.iris -- <input-file>`

The input file holds an article. Get a headline and a summary for it.

Answer printed on success: `{"title": text, "bullets": [text, text, text]}`

Suggested types:

```
class Headline:
    title: str
    bullets: list[str]
```

Constraints:

- `title` is not empty and at most 60 characters long
- `bullets` has exactly 3 entries
- every bullet is not empty and at most 80 characters long

## 2. invoice

Run as: `iris run invoice.iris -- <input-file> <total>`

The input file holds the text of an invoice; `<total>` is the amount the accounting system expects (a decimal number). Extract who is billed and how much.

Answer printed on success: `{"name": text, "email": text, "amount": number}`

Suggested types:

```
class Billing:
    name: str
    email: str
    amount: float
```

Constraints:

- `name` is not empty
- `email` contains exactly one `@`
- `amount` equals `<total>` (a difference below 0.005 counts as equal)

## 3. triage

Run as: `iris run triage.iris -- <input-file>`

The input file holds a customer support message. Classify it.

Answer printed on success: `{"label": text, "confidence": number}`

Suggested types:

```
class Triage:
    label: str
    confidence: float
```

Constraints:

- `label` is one of `billing`, `bug`, `feature`, `other`
- `confidence` is between 0 and 1 inclusive

## 4. translate

Run as: `iris run translate.iris -- <input-file>`

The input file holds an English sentence about a programming language. Translate it into German, keeping three technical terms untranslated.

Answer printed on success: `{"translation": text}`

Suggested types:

```
class Translation:
    translation: str
```

Constraints:

- `translation` is not empty
- it contains each of the words `Iris`, `goal` and `check` exactly as written here (case-sensitive)
- it is at most twice as long as the input text

## 5. meeting

Run as: `iris run meeting.iris -- <input-file>`

The input file holds a note about when people are free. Propose two meeting slots.

Answer printed on success: `{"slots": [{"day": text, "hour": whole number}, {"day": text, "hour": whole number}]}`

Suggested types:

```
class Slot:
    day: str
    hour: int

class Proposal:
    slots: list[Slot]
```

Constraints:

- `slots` has exactly 2 entries
- every `day` is one of `Mon`, `Tue`, `Wed`, `Thu`, `Fri`
- every `hour` is between 9 and 16 inclusive
- the two slots are on different days
