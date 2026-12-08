# Iris: design, architecture, roadmap

## The problem

Models write code and take actions, but nothing in today's languages is built for that:

* A model's *prior* is Python and JavaScript, where most mistakes surface only at run time —
  so model-written code needs a human or a test loop to be trusted.
* "Did it work?" is usually answered by the model's own claim. For anything unpredictable
  — an extraction, a multi-step browser session — you need a measurement, not a claim.
* A successful model run is thrown away. The next run costs the same and may differ.
* Dependencies are the largest attack surface of modern software, and model-written code
  pulls them in freely.

Iris is a language-level answer to each of these.

## Design decisions

| Decision | Why |
|---|---|
| **Python's surface syntax** | It is the strongest prior every model has. A new language is "frictionless" only if the model can write it without training data; so the differences from typed Python are few, each is checked, and each comes with a fix. Measured: a small model wrote 12/12 benchmark functions correctly from a one-page primer (see `bench/`). |
| **Static types, no nulls, no exceptions, exhaustive match** | Moves whole classes of model mistakes from run time to compile time, where they cost milliseconds and come with an exact diagnosis. |
| **Value semantics** | No aliasing, no data races, no cycles → memory safety with plain reference counting (no GC, no borrow checker to fight). Every value is comparable, hashable, serializable — which is what makes freezing, replaying and diffing model output a language feature rather than a library. |
| **Diagnostics as data, with fixes** | The compiler is the cheapest reviewer a model has. Every error carries a stable code, the exact span, a help line and, where the repair is mechanical, an edit. `iris fix` applies them; the goal engine applies them to model output before it counts as an attempt. |
| **Declared effects** | A signature shows what code can touch. For humans it is review at a glance; for the toolchain it is a sandbox: model-written goal code is compiled under the goal's effect set (none by default). |
| **Goals with measured checks** | The contract between human and model is executable. Success is what the runtime measured, with distances, not what the model reported. |
| **Frozen artifacts** | A model's contribution becomes a reviewable file. Runs are reproducible, CI needs no model, and "standalone" is literal: one executable. |
| **Zero dependencies** | The entire toolchain — compiler, runtime, HTTP, WebSocket, DevTools driver, JSON, MCP server — is ~20k lines on the Rust standard library. There is no package manager because there are no packages; the supply chain is the language itself. TLS is delegated to the operating system's `curl` rather than reimplemented. |

## Pipeline

```
 source ──lexer──▶ tokens ──parser──▶ AST ──checker/elaborator──▶ Core IR ──▶ interpreter
 (.iris)  INDENT/DEDENT,      recovery at      types, inference, flow typing,     (tree-walking,
          f-strings,          statement level, effects, value-semantics rules,    COW values,
          JS/C spellings      Python-ism       goals → check plans                tasks on threads)
          recovered           detection                │
                                                       ├──▶ diagnostics (human / JSON / fixes)
                                                       └──▶ goal engine ⇄ model providers
                                                                │
                                                                └──▶ frozen/  (code, values, traces)
```

| File | Role |
|---|---|
| `lexer.rs`, `parser.rs`, `ast.rs` | Python-style syntax; error recovery; `__init__`/`try`/`async`/`===`… recognised and explained |
| `check.rs`, `check_expr.rs` | Type inference (unification within a function), optional narrowing, definite assignment, mutation rules, effect inference and enforcement, elaboration to Core IR |
| `ir.rs` | Core IR: names resolved to slots, calls to targets, conversions explicit. The contract between the front end and every execution engine |
| `interp.rs`, `builtins.rs`, `value.rs` | The reference engine: a tree-walking interpreter over Core IR with copy-on-write values |
| `aot.rs`, `native.rs` | Ahead-of-time compilation: Core IR → Rust source → `rustc` → machine code, and the helpers the generated code calls |
| `wasm_backend.rs` | Ahead-of-time compilation with no toolchain at all: a WebAssembly binary emitter and the compiler from Core IR onto it (the numeric core so far) |
| `prelude.iris` | The standard library's declarations and Iris-implemented parts — the single source of truth for the checker, `iris api` and the primer |
| `goal.rs`, `agent.rs`, `llm.rs` | Goal engine: scoreboards, value/code/actions modes, providers |
| `browser.rs`, `cdp.rs`, `net.rs` | Browser automation over the DevTools protocol; HTTP client/server; WebSocket |
| `driver.rs`, `main.rs`, `mcp.rs` | Project handling, frozen artifacts, commands, bundling, MCP server |
| `app.rs`, `web.rs` | The `init/update/view` app model: desktop shell and WebAssembly entry points |

Notable mechanisms:

* **Generics are erased.** `Type::Class`/`Type::Enum` carry their type arguments and the
  declarations refer to their parameters as `Type::Param(i)`; the checker substitutes the
  arguments at every field access, method call, pattern and JSON decode. The Core IR and the
  runtime never see a type parameter: a `Stack[int]` and a `Stack[str]` are the same class id.
* **Interfaces dispatch on the class tag.** An interface is structural: the checker compares
  a class's (or enum's) method signatures with the interface's wherever a value is converted,
  and the conversion itself is free — the value is the same object. A call through an
  interface is the IR node `CallMethod(interface, method)`; `Meta.ifaces` holds one table per
  interface mapping a class id to the functions that implement its methods. The effects of
  such a call are the ones the interface method declares, and every class used through the
  interface is checked against them.
* **UI messages are data.** A `ui` builder stores the message an element sends as JSON in the
  page (`data-msg`); a value handler such as `Msg.Draft` is applied once to a placeholder, so
  it too becomes data. The page script — the same in the desktop shell and in the
  WebAssembly page — returns `{msg, value}`, and `App::event` substitutes the value and
  decodes the result as the app's message enum before calling `update`. The checker ties the
  two ends together: every `ui` builder call in an app must pass the type `update` takes.
  String events (`data-on`, an `Event` in `update`) take the same path with a name instead.
* **`mut` parameters** are copy-in/copy-out with a move: the caller's value is moved into the
  callee (so it is uniquely owned and mutated in place, no copy) and moved back afterwards.
* **Tasks** are OS threads; values are `Arc`s that are never mutated while shared, so sharing
  across threads is safe by construction.
* **Code goals** are compiled by re-checking the whole program with the candidate source
  attached to the goal — the candidate goes through exactly the pipeline human code does.
* **Bundles**: a built executable is the runtime followed by a JSON bundle (sources + frozen
  artifacts) and a trailer; at start-up the runtime finds its own payload and runs it.

## One runtime, every platform

The runtime is a dependency-free Rust library (`iris_rt`), so it goes wherever Rust goes.
The UI model — `init() -> Model`, `update(mut Model, Msg)`, `view(Model) -> Node` — is
pure values, so the *same program* runs in every shell:

| Target | How | Status |
|---|---|---|
| Windows / macOS / Linux CLI and services | native executable; `iris build` fuses program + runtime | **working** (developed on Windows) |
| Desktop app | `iris app` / built executable: native runtime + the system browser in app-window mode (no bundled Chromium, ~3 MB) | **working** on Windows |
| Web | `iris build --target web`: one HTML file, runtime as WebAssembly, pre-rendered at build time | **working** (1.5 MB runtime) |
| WebAssembly module | `iris build --target wasm`: the functions of a file compiled ahead of time and written out directly — no toolchain, no runtime, no imports | **working** for the numeric core (see "Straight to WebAssembly") |
| Server-side pages | `ui.page(...)` / `ui.render(...)` from an Iris HTTP server | **working** |
| Android / iOS | the same library (it already type-checks for the Android, Linux and macOS targets) inside a thin native shell hosting a WebView or native widgets | planned |

## Two engines, one behaviour

`iris run` and plain `iris build` execute the Core IR with the interpreter. `iris build
--aot` compiles it:

```
 Core IR ──aot.rs──▶ Rust source ──rustc──▶ machine code ─┐
    │                (one fn per Iris function,            ├─▶ one executable
    │                 typed locals, direct calls)          │
    └────────────── iris_rt (runtime + interpreter) ───────┘
```

* **Why Rust as the target.** Nim compiles through C; Iris compiles through the language
  its runtime is already written in. The trusted base does not grow (it was already
  `rustc` + `std`), the optimiser and every platform backend come for free, and
  cross-compilation is one flag (`--rust-target x86_64-unknown-linux-musl` produces a
  static Linux binary on Windows). `iris` carries its own runtime source, compiles it once
  per Rust version into a cache, and links each program against it in a few seconds.
* **Unboxed scalars.** The checker records the static type of every frame slot
  (`Function::slot_types`). `int`, `float` and `bool` locals, parameters and results
  become `i64`, `f64` and `bool` in registers; everything else stays a reference-counted
  `Value`. Where the generator cannot prove a type it uses `Value`, which is always
  correct, only slower.
* **Same semantics by construction.** Generated code never re-implements an operation that
  can fail: fast paths cover the common case inline (two ints, an in-range list index) and
  everything else — every overflow, bad index, missing key — calls the very function the
  interpreter uses. Messages, source positions and stack traces are identical, and the
  test suite checks that they are (`aot_matches_interpreter`).
* **Tiered, not all-or-nothing.** Each compiled function has an adapter with the
  interpreter's calling convention, so closures, tasks, goals and builtin callbacks call
  compiled code and vice versa. A function the generator cannot translate simply stays
  interpreted inside the same executable and is named in the build report; in the current
  test corpus and examples that list is empty.
* **Safe against drift.** Compiled functions are attached at start-up only if the embedded
  sources hash to the fingerprint they were compiled from; a program that re-solves a goal
  at run time (`IRIS_LIVE=1`) therefore falls back to interpreting the new code.
  `IRIS_NO_NATIVE=1` forces interpretation, which is how the two engines are compared.

What is not specialised yet: containers and object fields hold boxed values, so numeric
code over lists gains 1.5–2.5× over CPython rather than the 5–30× of scalar code.

## Straight to WebAssembly

`iris build --target wasm` is a third engine, and the only one that needs nothing:
`wasm_backend.rs` writes the `.wasm` binary itself — sections, LEB128, function bodies —
with no `rustc`, no linker, and no runtime inside the result. Where `--aot` compiles a
whole program and leaves what it cannot translate to the interpreter, this backend compiles
*functions* and has nothing to fall back on: what it cannot compile exactly, it leaves out,
and says so.

```
 Core IR ──wasm_backend.rs──▶ module.wasm     one export per top-level function of the file;
                                              no imports, no memory
```

**What it compiles today** is the numeric core:

| | Compiled |
|---|---|
| Types | `int` (an `i64`), `float` (an `f64`), `bool` (an `i32` holding 0 or 1); functions that return nothing |
| Operators | `+ - * // % **`, `<< >> & \| ^ ~` and unary `-` on ints; `+ - * / // %` and unary `-` on floats; `== != < <= > >=` and chained comparisons; `and`, `or`, `not`, `& \| ^` on bools; `x if c else y`; the implicit `int` → `float` conversions |
| Built-ins | `abs`, `min`, `max`, `round`, `pow`, `int()`, `float()`, `bool()`; `math.sqrt`, `floor`, `ceil`, `trunc`, `fabs`, `isnan`, `isinf`, `gcd`; the `math` constants |
| Statements | assignment (also augmented, annotated, and tuple assignment such as `a, b = b, a % b`), `if` / `elif` / `else`, `while`, `for … in range(…)`, `break`, `continue`, `return`, `assert`, `pass` |
| Calls | direct calls between compiled functions, with default and keyword arguments; recursion and mutual recursion |

**What it does not compile yet**: strings; lists, dicts, sets, and tuples as values; classes,
enums and `match`; `T?` and `Result`; closures and function values; generic functions; `mut`
parameters; module-level variables; anything with an effect (`print`, files, network, time,
models, the browser); `**` on floats and the transcendental `math` functions. A function
that uses one of these — or calls a function that does — is reported as
`warning[W0901]: … is not yet supported by the AOT backend`, with the construct and its
source line, and is left out of the module; the functions next to it are still compiled.
The build fails only when nothing could be compiled.

How the result is held to the interpreter's behaviour:

* **Same values, same traps.** WebAssembly arithmetic wraps; Iris arithmetic traps. So the
  checks are generated: one comparison against a bound known at compile time when an operand
  is a constant (`i + 1`, `n * 3`, `x // 2`), sign tests for `+` and `-`, and for `*` a
  32-bit fast path in front of an exact helper. `//` and `%` round like Python's; float
  `==` treats NaN as equal to NaN, as every Iris value is comparable; `min` and `max` keep
  the first of equal values; the bounds of a `range` are evaluated once and its counter
  cannot be disturbed from the body. Integer overflow, division or modulo by zero, a
  negative exponent, a shift out of range, a float an `int` cannot hold, `math.sqrt` of a
  negative number, a zero `range` step and a failed `assert` each stop the module where the
  interpreter stops. A trap stores a code and the source line in the exported globals
  `iris_trap` and `iris_trap_line` and executes `unreachable`: the host catches an ordinary
  `WebAssembly.RuntimeError` and can ask why (`wasm_backend::trap_message`).
  The one deliberate difference: recursion depth is bounded by the engine's stack, not by
  the interpreter's fixed limit of 3000 calls.
* **One judge of what is supported.** `compile` runs every function through the code
  generator twice — once to learn whether it, and everything it calls, can be compiled, and
  once more to emit it with the final function indices. There is no separate "is this
  supported?" predicate that could disagree with the generator, and its matches on Core IR
  end in a refusal, so a form added to the IR later is reported rather than miscompiled.
* **An independent check on every `cargo test`.** `tests/wasm_backend.rs` takes the emitted bytes,
  decodes and validates them with a small WebAssembly VM that shares no code with the
  emitter (`tests/wasm_vm`), runs them, and compares each call with the interpreter — the
  result or the kind of trap, and the trap's line. That covers 47 numeric kernels
  (`tests/wasm_backend/kernels.iris`), 94 functions with every language form listed above
  (`tests/wasm_backend/forms.iris`), every operator on a grid of edge values with variable and
  constant operands, and randomly generated expressions and programs: more than 370 000
  compared calls. With `IRIS_TEST_BROWSER=1` each of those calls is repeated in a real
  engine (V8, through the built-in browser driver) and must do there what it did in the test
  VM, and an Iris program (`tests/wasm_backend/browser.iris`) loads the module into a page and
  compares 132 kernel calls with the interpreter running beside it.
* **Speed and size.** The 47 kernels compile to a 6.8 KB module in 50 ms; a module with one
  function is 160 bytes. In V8 (Edge), against the interpreter of a release build on the
  same machine, best of several runs
  (`IRIS_TEST_BROWSER=1 IRIS_WASM_SPEED=1 cargo test --release --test wasm_backend speed -- --nocapture`):

  | kernel | interpreter | compiled | |
  |---|---|---|---|
  | `fib(30)` — 2.7 M calls | 231 ms | 2.7 ms | 86× |
  | `loop_sum(5000000)` — 5 M loop iterations | 104 ms | 2.3 ms | 45× |
  | `count_primes(200000)` — trial division | 295 ms | 8.2 ms | 36× |
  | `mandelbrot_area(160, 300)` — float loop | 733 ms | 3.1 ms | 235× |

The module interface is deliberately plain: every compiled top-level function of the entry
file is exported under its own name (functions of imported files are compiled when called,
not exported); an `int` crosses the boundary as an `i64` (a `BigInt` in JavaScript), a
`float` as an `f64`, a `bool` as an `i32`. Top-level statements are not part of the module.

```js
const { instance } = await WebAssembly.instantiate(bytes);   // no import object needed
instance.exports.fib(30n);                                    // 832040n
try { instance.exports.add_one(9223372036854775807n); }
catch (e) { instance.exports.iris_trap.value; }               // 1: integer overflow
```

### Next: strings and heap values

The emitter and the generator are laid out for the step after the numeric core:

* **Sections.** `Module::finish` writes sections in the order the format fixes; imports
  (2), memory (5) and data (11) slot in at their positions. Function indices are handed out
  only after every function has been analysed (`Link`), so imported functions — which come
  first in the index space — shift nothing.
* **Representation.** A heap value is an `i32` address of a block
  `[reference count][length][payload]` in linear memory. `Ty` gains `Str`, `List(elem)`,
  `Object(class)` and so on, all `i32` on the WebAssembly side; because element types are
  static, a `list[int]` holds raw `i64`s and a `list[float]` raw `f64`s. Slot types then come
  from `Function::slot_types` (the checker records them) instead of from the first
  assignment, which cannot type an empty literal. `T?` of a heap type is a null address; of
  a scalar, a second local — the tuple scalarisation already spreads one slot over several
  locals. Classes are blocks laid out from `Meta.classes`; enums a tag plus payload, and
  `match` a `br_table` on the tag.
* **Value semantics** are the interpreter's `Arc::make_mut`: assignment retains, a write
  through a place checks "unique, or copy first", and a function's epilogue releases its
  locals. There are no exceptions to unwind; a trap abandons the call, and whatever it held
  is reclaimed with the instance.
* **Runtime.** The allocator (size classes over `memory.grow`), retain/release, string and
  list operations join `iris.mul`, `iris.pow` and `iris.gcd` as module-internal functions,
  emitted only when used — written with the same `Code` builder, or in Iris itself once the
  backend compiles enough of the language. String literals are data-section blocks with an
  immortal reference count.
* **Effects become imports.** `print` needs one imported function taking an address and a
  length; the effect system already says, per function, which imports a module may ask for.
  Trap messages (`assert … , f"…"`) are written to memory and their address exported next
  to `iris_trap`.
* **What stays out until it can be exact.** `str(float)`, float `**` and `math.sin` and
  friends need algorithms inside the module (shortest round-trip printing, a math library)
  to give the interpreter's digits on every engine; they will not be quietly imported from
  the host.

## Roadmap

1. **More from the compiled engine.**
   * Typed containers (`list[int]` as a vector of `i64`) and unboxed object fields, the
     remaining distance to C-like numeric code.
   * The same generated code as the web target's WebAssembly, so pages run compiled
     logic instead of the interpreter.
   * The direct WebAssembly backend (`--target wasm`) beyond the numeric core: strings,
     lists and classes in linear memory with the same reference-counted value model, then
     effects as imports — until an `init/update/view` app is a module of a few kilobytes
     that carries no runtime (see "Next: strings and heap values").
   * A register bytecode VM as the portable middle tier (it also makes tasks cheap coroutines
     instead of threads).
2. **Language**: regex; generic interfaces and bounded type parameters; a formatter
   (`iris fmt`) and language server built on the existing diagnostics; structured
   concurrency (task groups).
3. **Constrained decoding for Iris itself.** A generated grammar (GBNF) with bounded
   indentation depth, so local models can only emit syntactically valid Iris.
4. **Goal engine**: parallel candidates per attempt; trace minimisation after healing;
   desktop (non-browser) tools for action goals; cost accounting per goal; judge-style
   checks with recorded votes.
5. **Mobile shells** for the app model; native widgets as an alternative renderer.
6. **Sharing code without a supply chain**: source-level vendoring with effect audits — a
   vendored module can do only what its declared effects say.
7. **The fine-tuning flywheel**: `iris corpus` already exports verified conversations;
   use them to specialise small local models on Iris and on a team's own goals.

## Security model

* **No third-party code** in the toolchain or in programs.
* **Effects** bound what any function can do; **goal code is sandboxed** to its goal's effects
  and runs under a time limit.
* **`--frozen` / built executables** make "no model call, no surprise" a guarantee, and
  frozen artifacts are plain files you can review.
* **Browser automation** launches a separate browser process with a fresh temporary profile
  (never your own), and API keys are never placed on a command line.
* Model output is always data: replies are parsed and type-decoded; nothing a model writes
  is executed unless it compiled under the goal's effect set and passed the goal's checks.

## Known limitations of v0

* The interpreter is a tree-walker: loops are on par with CPython, call-heavy code is slower
  (compile with `--aot` when speed matters).
* `--aot` needs `rustc` on the build machine, and its executables still carry the front end
  and interpreter (about 3.5 MB) for goals, tasks and fallback.
* `--target wasm` compiles the numeric core only (`int`, `float`, `bool`, control flow, direct
  calls): a function that needs strings, collections, classes, optionals or effects is
  reported and left out of the module, and top-level statements are not compiled.
* Tasks are threads (fine for dozens, not for tens of thousands).
* `Result` has a single error type (`Error` with `msg` and `kind`); no user-defined error enums in `?` chains.
* No regex, bytes, formatter or language server yet.
* Interfaces cannot be generic, and a type parameter cannot be bounded by one (`T: Shape`).
* UI messages must be plain data, and a value handler can only place an element's text (a
  `str`) into a message — parsing and validation happen in `update`.
* Generic classes and enums are checked, not specialised: type arguments are erased at run
  time (a `Stack[int]` stores boxed values like any other object), and a type parameter cannot
  be constrained (`T` supports only what every type supports: copying, `==`, printing).
* Optional narrowing applies to local variables, not to fields.
* macOS/Linux paths (browser discovery, process handling) compile but are untested.
* The hosted model APIs are exercised only through local fake servers in the test suite.
