# Iris

[![CI](https://github.com/gnubyte/iris-lang/actions/workflows/ci.yml/badge.svg)](https://github.com/gnubyte/iris-lang/actions/workflows/ci.yml)
[![Release](https://github.com/gnubyte/iris-lang/actions/workflows/release.yml/badge.svg)](https://github.com/gnubyte/iris-lang/actions/workflows/release.yml)

**A programming language centered around LLMs.** Iris reads like Python, is statically
typed and memory-safe, ships as single executables — and treats "have a model do this"
as a first-class, *measured* language construct instead of a string you hope works.

```iris
goal place_order(page: Page, order: Order) -> Receipt:
    """Complete the four-step order wizard with exactly the given order details."""
    steps = 60
    check page.url().endswith("/done"), "reached the confirmation page"
    check page.entered() == expected_fields(order), "every field holds exactly the intended value"
    check result.code == page.text("#code").unwrap_or("?")
```

A model drives the browser. The runtime — not the model — measures every `check`
in absolute terms, tells the model exactly what is off (`'zip': got '9410', expected
'94105'`), and keeps going until all checks hold. The successful run is frozen and
replays later **without any model**, with new inputs, from a standalone executable of a few megabytes.
If the site changes, the replay notices and the model is called back in to heal it.

Everything is in one dependency-free toolchain (Rust standard library only — the
supply-chain attack surface is zero third-party packages).

## What is in the box

| You want | Iris gives you |
|---|---|
| Code a model writes that you can trust | Static types, exhaustive `match`, no nulls, no exceptions, declared side effects, and diagnostics with machine-applicable fixes (`iris fix`) |
| To program *with* a model | `goal` blocks: checks measured by the runtime, feedback loops, attempt/step/token budgets |
| Reproducibility | Every accepted model output is frozen (`frozen/`) and replayed; `--frozen` forbids model calls entirely |
| Standalone artifacts | `iris build` → one executable containing the program and its frozen artifacts |
| Machine code | `iris build --aot` compiles every function ahead of time (through `rustc`, the way Nim goes through C); `--rust-target` cross-compiles, e.g. a static Linux binary from Windows |
| WebAssembly with no toolchain | `iris build --target wasm` writes numeric functions (`int`, `float`, `bool`, loops, calls) straight into a `.wasm` module: no `rustc`, no runtime inside, a few kilobytes |
| Browser automation you can verify | A built-in DevTools driver, an *entry ledger* of what was really typed into every field, replayable traces, self-healing |
| Any model | Anthropic, any OpenAI-compatible server (Ollama, LM Studio, vLLM, llama.cpp), a command line, or a file handoff |
| A language a model already knows | Python syntax; the differences fit on one page (`iris primer`) |
| Apps | One `init`/`update`/`view` model for a desktop window (`iris app`), a single-file WebAssembly page (`iris build --target web`), or server-side HTML |
| Games | The same app model with a frame tick, keyboard and touch input and a drawing scene (`ui.ticker`, `ui.keys`, `ui.hold`, `ui.scene`); game logic stays pure values, so a whole game can be tested and replayed without a window |
| Agent integration | `iris mcp`: the toolchain as Model Context Protocol tools |

## Install

Download the installer for your system from the [latest release](https://github.com/gnubyte/iris-lang/releases/latest):

| System | File | What it does |
|---|---|---|
| Windows (x64) | `iris-<version>-x64.msi` | installs to `C:\Program Files\Iris` and puts it on `PATH` |
| macOS (Apple Silicon and Intel) | `iris-<version>-macos.dmg` | open it and run **Install Iris.pkg**: `iris` lands in `/usr/local/bin` |
| Debian, Ubuntu (x64, arm64) | `iris_<version>_amd64.deb`, `iris_<version>_arm64.deb` | `sudo apt install ./iris_<version>_amd64.deb` puts `iris` in `/usr/bin` |
| Anything else | `.zip`, `.tar.gz` | the executable and its web runtime (`iris_web.wasm`): keep the two files together |

The installers aren't signed yet, so Windows SmartScreen (More info → Run anyway) and macOS
Gatekeeper (right-click the package → Open) ask once. Then check it with `iris --version`.

Every push to `main` is tested on Windows, macOS and Linux, and when the tests pass the installers
are built, installed on fresh machines, run, and published as a release
([`.github/workflows/release.yml`](.github/workflows/release.yml)). Other branches and pull
requests run the tests ([`ci.yml`](.github/workflows/ci.yml)).

## Build

Requires only a Rust toolchain (no other dependencies, ever).

```sh
./build.sh          # or:  ./build.ps1   on Windows
```

This produces `target/release/iris` and, if the `wasm32-unknown-unknown` target is
installed, the web runtime next to it. `cargo test` runs the whole suite.

## A tour

### 1. The language: Python that is checked

```iris
class Point:
    x: float
    y: float = 0.0

    def norm(self) -> float:
        return math.sqrt(self.x ** 2 + self.y ** 2)

enum Shape:
    Circle(r: float)
    Rect(w: float, h: float)

def area(s: Shape) -> float:
    match s:                       # must cover every variant
        case Circle(r): return math.pi * r * r
        case Rect(w, h): return w * h

def parse_port(text: str) -> Result[int]:
    n = int(text)?                 # parsing can fail: `?` hands the error to the caller
    if n < 1 or n > 65535:
        return Err(f"port out of range: {n}")
    return n

def load(path: str) -> Result[str] uses fs:     # side effects are part of the signature
    return fs.read(path)
```

Values, not references: assignment copies (cheaply, copy-on-write), so there is no
aliasing, no data race, no garbage collector. Mutation is explicit — `mut` parameters,
`for p in mut points:`. See [docs/LANGUAGE.md](docs/LANGUAGE.md).

### 2. Mistakes come with their fix

Write Python or JavaScript habits and the compiler tells you — and repairs — the difference:

```
error[E0402]: `acc` is a copy of the loop element, so this change would be lost
  --> bank.iris:17:9
  17 |         acc.balance += 1.0
     |         ^^^
  help: iterate with `for x in mut xs:` to modify the elements in place
  fix (auto): iterate in place -> insert `mut `
```

`iris fix file.iris` applies every mechanical fix and repeats until clean:
`tests/fix/pythonic.iris` (with `__init__`, `===`, `&&`, `.push`, `count++`, `async`,
missing return types and effects) becomes valid, idiomatic Iris in one command.
`iris check --json` gives models the same information as structured data.

### 3. Goals: programming with a model in the loop

```iris
class Summary:
    title: str
    bullets: list[str]
    sentiment: str

goal summarize(article: str) -> Summary:
    """Summarize the article for a busy reader."""
    attempts = 4
    check len(result.bullets) == 3
    check all(len(b) <= 60 for b in result.bullets), "each bullet fits on one line"
    check result.sentiment in ["positive", "neutral", "negative"]
```

Calling `summarize(text)` returns `Result[Summary]`. What the terminal shows:

```
[goal summarize] attempt 1/4: 1/5 checks pass (closeness 40%)
    ✗ check 1: `len(result.bullets) == 3`
          len(result.bullets) = 4; off by 1
    ✗ check 3: `result.sentiment in ["positive", "neutral", "negative"]`
          result.sentiment = 'great' is not in ["positive", "neutral", "negative"]
[goal summarize] attempt 3/4: all 5 checks pass
[goal summarize] met — frozen to examples/frozen/summarize/37b874bf9583e5ec.json
```

Three modes, one idea (see [docs/GOALS.md](docs/GOALS.md)):

* **value** — the model answers per call; the answer is frozen per input.
* **code** (`mode = "code"`) — the model writes the function once; the compiler verifies it
  against the checks; it is frozen as ordinary Iris source and compiled like any other code.
  Model-written code is sandboxed to the effects the goal declares (none by default).
* **actions** — the model operates tools (a browser page) step by step; the trace is frozen
  with every typed value bound to the goal's inputs, so it replays with *different* inputs.

Try the examples without any model — their artifacts are already frozen:

```sh
iris run examples/summarize.iris --frozen
iris run examples/slugify.iris --frozen
iris run examples/wizard/order.iris --frozen                   # replays 18 browser steps in ~2 s
iris run examples/wizard/order.iris --frozen -- grace@hopper.dev 10001   # same trace, new inputs
iris build examples/wizard/order.iris -o order.exe             # standalone replay executable
```

### 4. Apps: one model, three shells

```iris
enum Msg:                                         # everything the user can do
    Add
    Toggle(id: int)
    Draft(text: str)

def init() -> Model: ...
def update(mut model: Model, msg: Msg): ...       # `match msg:` — the compiler insists on every case
def view(model: Model) -> Node: ...               # ui.button("Add", Msg.Add), ui.input(model.draft, Msg.Draft)
```

Messages are typed values that travel through the page as data: the compiler checks that
every element sends what `update` takes, and the runtime decodes what comes back.

```sh
iris app examples/todo.iris                                # desktop window, native runtime
iris build examples/todo.iris --aot -o todo.exe            # the same, compiled to machine code: one 3.7 MB executable
iris build examples/todo.iris --target web -o todo.html    # one HTML file; the runtime runs as WebAssembly
iris test examples/todo.iris                               # the UI logic is plain values: test it headlessly
```

A game is the same three functions with a tick (`examples/meteors.iris`, about 200 lines with its tests):

```iris
enum Msg:
    Tick
    KeyDown(key: str)
    KeyUp(key: str)

def update(mut g: Game, msg: Msg): ...            # `case Tick: step(g)` advances one frame
def view(g: Game) -> Node:
    shapes = [ui.circle(r.x, r.y, r.size, "#a8a29e") for r in g.rocks]
    return ui.column([ui.scene(480, 640, shapes), ui.keys(Msg.KeyDown, Msg.KeyUp), ui.ticker(Msg.Tick)])

test "the same inputs give the same game":         # randomness lives in the model: games replay exactly
    assert play(900, script) == play(900, script)
```

![Meteors, the example game, running from a compiled executable](docs/meteors.jpg)

### 5. Numeric kernels, straight to WebAssembly

```iris
def mandelbrot(cx: float, cy: float, limit: int) -> int:
    x = 0.0
    y = 0.0
    i = 0
    while i < limit and x * x + y * y <= 4.0:
        x, y = x * x - y * y + cx, 2.0 * x * y + cy
        i += 1
    return i
```

```sh
iris build tests/wasm_backend/kernels.iris --target wasm -o kernels.wasm    # 47 functions, 6.8 KB, no toolchain involved
```

```js
const { instance } = await WebAssembly.instantiate(bytes);   // no imports, no runtime inside
instance.exports.mandelbrot(-0.75, 0.1, 500n);               // 33n (`int` is an i64: a BigInt)
```

Functions over `int`, `float` and `bool` are compiled ahead of time with the interpreter's
exact semantics: an overflowing `+` traps here too, and the module says why and on which
line. A function that needs more of the language (a string, a list, `print`) is named with
the reason and left out — nothing is compiled approximately.

## Commands

```
iris run <file>      run (solves missing goals first)      iris solve <file>   write unsolved code goals
iris check <file>    type-check (--json, --effects)        iris build <file>   executable (--aot: machine code) / --target web / --target wasm
iris fix <file>      apply every mechanical fix            iris app <file>     run an app in a window
iris test <file>     tests + code-goal verification        iris primer         the page that teaches a model Iris
iris api [query]     the built-in API, greppable           iris mcp            MCP server for agents
iris explain E0401   long-form diagnostic help             iris corpus <file>  export verified solves as training data
```

Goal options: `--frozen` (never call a model), `--resolve` (ignore frozen artifacts),
`--provider anthropic | openai:<url> | ollama | cmd:<command> | script:<file> | file:<dir>`, `--model <name>`.

## Evidence, not adjectives

Everything below was measured on this repository (on Windows 11 unless a line says otherwise; reproduce with the commands shown).

* **A model that had never seen Iris wrote it correctly on the first try.** The fluency
  benchmark (`bench/suite.iris`: 12 functions, 52 checks — parsing with `Result`, recursive
  enums, optionals, dict/tuple manipulation) was given to Claude Haiku 5.5 with only the
  one-page primer in its prompt: **12/12 goals met on the first attempt, 12/12 first replies
  compiled, 0 compiler fix-ups needed.** One model, one run — the harness is there so you can
  measure your own: `iris solve bench/suite.iris --resolve --model ollama/<name>`.
* **Against Python, with the same model: equal correctness, a fifth of the code.** Four
  controlled experiments (`bench/control/`, Claude Haiku 5.5, closed book, one attempt):
  on 22 function-writing tasks plus two larger ones the model was correct in Python 76/76
  and in Iris 75/76 — parity with a language it was trained on, from one page of
  documentation; the single Iris miss was rejected by the compiler, not run. On five
  "program with a model in the loop" tasks (structured answer, constraints, retry with
  feedback, save, replay) both arms were 15/15 on all nine scored behaviours, but the
  Iris programs averaged 24 lines against 116 and took the model a third of the time,
  because the loop, the feedback and the replay are what `goal` means. And of 32 seeded
  defects, Iris stopped 27 before running anything (median 21 ms); Python's own toolchain
  stopped none before running, and 7 passed every visible example. Limits: one small
  hosted model, small samples, defects chosen by hand — no local 27B-class model has been
  measured.
* **The hardest case works end to end.** The same small model completed the 4-step order
  wizard (validation errors, dropdowns, radios, a pre-ticked checkbox it had to untick) in 18
  actions; the runtime measured all 6 checks true and the server's own record agreed. The
  frozen trace replays in ~2 s, with different inputs, and from a standalone executable.
  After a simulated redesign of the site (steps reordered) the replay stopped at step 5,
  the model took over from the live page, and a new 21-step trace was frozen.
* **Compiled programs are faster than CPython on every benchmark, and behave exactly like
  the interpreter.** `iris build --aot` translated 100% of the functions of every program in
  the test suite and every example (including the browser-automation replay); compiled
  output, exit codes and trap reports are byte-identical to the interpreter's
  (`IRIS_TEST_AOT=1 cargo test`), also when cross-compiled to Linux and run there
  (`tests/aot_cross.sh`: 20/20). Whole-process wall time, best of 7 (`bench/speed/`):

  | benchmark | CPython 3.15 | `iris run` | `iris build --aot` | vs CPython | vs `iris run` |
  |---|---|---|---|---|---|
  | `fib` — 7 M calls | 0.28 s | 0.58 s | 0.06 s | 4.6× | 9.7× |
  | `loops` — 10 M integer iterations | 0.62 s | 0.70 s | 0.02 s | 27× | 30× |
  | `sieve` — list reads and writes | 0.36 s | 1.47 s | 0.22 s | 1.7× | 6.8× |
  | `nbody` — floats in objects | 0.63 s | 2.01 s | 0.26 s | 2.4× | 7.7× |
  | `words` — strings and dicts | 0.18 s | 0.21 s | 0.16 s | 1.2× | 1.3× |
  | `sorting` — sort, sort by key | 0.19 s | 0.12 s | 0.09 s | 2.0× | 1.3× |

  Scalar code (ints, floats, bools, calls) runs unboxed in registers; code dominated by
  lists, dicts and objects gains less because those are still reference-counted values.
  The interpreter itself remains slower than CPython on call-heavy code.
* **A game runs everywhere the app model runs.** `examples/meteors.iris` was measured from
  the outside by an Iris browser-automation script (`examples/meteors_check.iris`): served
  by the compiled executable it animates at the display's frame rate, the keyboard steers
  the ship, and one frame of game logic (update + view + render) costs 0.25 ms compiled,
  0.33 ms interpreted; as a single 2.1 MB HTML file (`--target web`) a frame round trip
  takes 0.2 ms in the browser. Packaged with `mobile/android/build.ps1` that same file is a
  795 KB APK: on an Android 17 emulator the game animates, and holding the on-screen
  button steers the ship (`docs/meteors-android.png`). Its six tests run the game
  headlessly, including a 900-frame scripted playthrough that must be identical twice.
* **Numeric functions compile straight to WebAssembly, and agree with the interpreter call
  for call.** `iris build --target wasm` wrote the 47 kernels of `tests/wasm_backend/kernels.iris`
  (Fibonacci, gcd, primes, Mandelbrot, Newton's square root, ...) into a 6.8 KB module in
  50 ms, with no `rustc` and no runtime inside; a one-function module is 160 bytes.
  `cargo test` compares more than 370 000 calls into compiled modules with the interpreter —
  values, traps, and the source line of each trap — in an independent WebAssembly VM, and
  with `IRIS_TEST_BROWSER=1` repeats every one of them in V8. In the browser, against
  `iris run` on the same machine (`IRIS_TEST_BROWSER=1 IRIS_WASM_SPEED=1 cargo test --release
  --test wasm_backend speed -- --nocapture`, best of several runs):

  | kernel | `iris run` | `--target wasm` in V8 | |
  |---|---|---|---|
  | `fib(30)` — 2.7 M calls | 231 ms | 2.7 ms | 86× |
  | `loop_sum(5000000)` — 5 M loop iterations | 104 ms | 2.3 ms | 45× |
  | `count_primes(200000)` — trial division | 295 ms | 8.2 ms | 36× |
  | `mandelbrot_area(160, 300)` — float loop | 733 ms | 3.1 ms | 235× |

  Only the numeric core is compiled this way so far; see the limits below.
* **Size**: compiled programs are 3.6–3.8 MB on Windows and 3.2 MB as a static Linux
  binary, with no runtime dependencies; start-up is about 10 ms. `iris` itself is 5.0 MB
  (it carries its own runtime source so that `--aot` needs nothing but `rustc`); the
  WebAssembly runtime is 1.6 MB.

## Status and honest limits

Iris is a working v0, built to prove the design. What it does not do yet:

* **Ahead-of-time compilation has two limits.** `iris build --aot` needs a Rust compiler on
  the build machine (not on the machine that runs the result); plain `iris build` needs
  nothing and fuses the interpreter with the program instead. And containers are not
  specialised yet: a `list[int]` is a list of boxed values, so array-heavy numeric code is
  only ~1.5–2.5× faster than CPython rather than C-like. A compiled executable still
  type-checks its embedded source at start-up (a few milliseconds) so that goals, tasks
  and any function left to the interpreter share one program description.
* **The direct WebAssembly backend covers the numeric core, and only that.** `iris build
  --target wasm` compiles functions over `int`, `float` and `bool`: arithmetic and
  comparisons with the interpreter's traps (overflow, division by zero, ...), `if` / `while`
  / `for … in range(…)`, `assert`, tuple assignment, direct and recursive calls, and the
  numeric built-ins that are exact (`abs`, `min`, `max`, `round`, `pow`, `int`, `float`,
  `bool`, `math.sqrt`, `floor`, `ceil`, `trunc`, `fabs`, `isnan`, `isinf`, `gcd`). It does
  not compile strings, collections, classes, enums and `match`, `T?` / `Result`, closures,
  generic functions, `mut` parameters, module-level variables, effects such as `print`,
  float `**`, or `math.sin` and friends. A function that needs one of these — or calls one
  that does — is named with the reason and left out of the module, never compiled
  approximately; top-level statements are not compiled. Recursion depth is the engine's,
  not the interpreter's 3000-call limit. Details, and the plan for strings and heap values:
  [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#straight-to-webassembly).
* **Mobile is half there.** Android: a web build wrapped in a 60-line shell becomes a
  713 KB APK that requests no permissions, built with the SDK's own tools (no Gradle, no
  packages) and run on an Android 17 emulator — not on a physical phone, and not yet as one
  `iris build` command. iOS: the equivalent shell is written but has never been compiled;
  that needs a Mac. See [mobile/README.md](mobile/README.md).
* **Language gaps**: no regex, no generic interfaces or bounds on type parameters, closures capture by
  value, no formatter or language server yet.
* **Platforms**: developed on Windows. Linux is tested: the toolchain cross-built for
  `x86_64-unknown-linux-musl` passes its suite there (`tests/linux.sh`: 38/38 under WSL
  Ubuntu), and so do ahead-of-time compiled programs. Not exercised on Linux: browser
  automation and the desktop app window. macOS compiles but has never been run.
  Desktop (non-browser) automation exists for Windows only (`examples/desktop/`).
  HTTPS uses the system `curl` (no hand-rolled TLS, on purpose).
* **Providers**: the Anthropic and OpenAI-compatible providers are tested against local fake
  servers (in `tests/live/`), and the goal engine end to end with a live model through the
  file-handoff provider — not yet against the hosted APIs themselves.
* **Models**: every live-model result here comes from one small hosted model (Claude
  Haiku 5.5). Nothing has been run against a local model of the 27B class, which is the
  stated target; `iris solve bench/suite.iris --resolve --provider ollama --model <name>`
  is the command that would measure it.

The design, its rationale and the roadmap are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Documentation

* [docs/LANGUAGE.md](docs/LANGUAGE.md) — the language
* [docs/GOALS.md](docs/GOALS.md) — goals, measurement, artifacts, replay, providers, browser automation
* [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — how it is built, why, and where it is going
* [src/primer.md](src/primer.md) — the one page you put in a model's system prompt (`iris primer`)
* [src/prelude.iris](src/prelude.iris) — the standard library, as source (`iris api`)
* [bench/README.md](bench/README.md) — measuring how fluently a model writes Iris
