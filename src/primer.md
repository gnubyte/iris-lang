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
   To use different classes the same way, list the methods they share (signatures only):
       interface Plugin:
           def run(self, text: str) -> str
   Every class with these methods is a `Plugin`: `plugins: list[Plugin] = [Upper(), Trim()]`.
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

## Apps (`iris app`, `iris build --target web`): a model, an enum of messages, three functions
    enum Msg:
        Add
        Draft(text: str)
    def init() -> Model: ...
    def update(mut model: Model, msg: Msg): ...     # `match msg:`, one case per message
    def view(model: Model) -> Node:                 # an element carries its message; an input names the variant for its text
        return ui.column([ui.heading("Todo"), ui.input(model.draft, Msg.Draft), ui.button("Add", Msg.Add)])
    Also ui.row paragraph checkbox(label, checked, msg) select(options, selected, Msg.Variant); test with `update(m, Msg.Add)`.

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
