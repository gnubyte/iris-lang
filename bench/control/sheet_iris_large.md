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
   Construct with `Point(1.0, 2.0)` or `Point(x=1.0)`.
3. Alternatives are enums whose variants carry data; `match` must cover every case.
       enum Shape:
           Circle(r: float)
           Square(side: float)
       match s:
           case Circle(r): return 3.14159 * r * r
           case Square(side): return side * side
   Build variants with `Shape.Circle(2.0)`; patterns may be nested or qualified (`case Shape.Circle(r):`),
   and `case _:` matches anything.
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

# Tasks
Write 2 functions in Iris. For each task write ONE file named `<function name>.iris`
containing only that function (plus any helper functions it needs). Do not write tests,
example calls or explanations in the files.

The types below are already defined; do not define them again.

```
class Item:
    name: str
    price: float
    qty: int

enum Expr:
    Num(value: float)
    Add(left: Expr, right: Expr)
    Mul(left: Expr, right: Expr)
    Neg(inner: Expr)

class Sale:
    region: str
    amount: float
    units: int

class Stats:
    total: float
    units: int
    average: float

enum Op:
    Add(sku: str, qty: int)
    Remove(sku: str, qty: int)
    Rename(old: str, new: str)

class Summary:
    balances: dict[str, int]
    rejected: list[int]
    fees: int
```

Rules for Iris: use only what the primer above describes. Where a task says "error",
return `Err("...")` (the signature has a `Result[...]` return type). Where it says "None",
return `None` (the signature has an optional `T?` return type).

Each task shows a few examples. Your function is also measured against further checks
you cannot see, so follow the description exactly, including the error cases.

## 1. run_ledger

```
def run_ledger(lines: list[str]) -> Summary
```

Process bank commands, one per line, and return the final state. Amounts are whole cents.

Words in a line are separated by one or more spaces; spaces at either end are ignored. A line with no words is skipped (it is not a command), but it still counts when numbering lines. Lines are numbered from 1. Command words and account names are case-sensitive.

Commands:
- `open NAME AMOUNT` creates an account with that balance. Rejected if an account with that name exists.
- `deposit NAME AMOUNT` adds to the balance.
- `withdraw NAME AMOUNT` subtracts from the balance. Rejected if the balance would go below 0 or the account is frozen.
- `transfer FROM TO AMOUNT` moves AMOUNT from one account to another. When AMOUNT is 1000 or more, a fee of 1% of AMOUNT (rounded down) is also taken from FROM and added to the total fees. Rejected if FROM and TO are the same, if FROM is frozen, or if FROM cannot pay AMOUNT plus the fee. (A frozen account can still receive.)
- `freeze NAME` freezes an account; rejected if it is already frozen. `unfreeze NAME` unfreezes it; rejected if it is not frozen.
- `close NAME` removes an account; rejected unless its balance is 0 and it is not frozen. The name can be opened again later.

AMOUNT must be written with the digits 0-9 only (no sign, no separators, no decimal point) and be greater than 0; otherwise the command is rejected. A command is also rejected if the command word is unknown, the number of words is wrong, or a named account does not exist. A rejected command changes nothing.

Return `balances` (every existing account), `rejected` (the line numbers of rejected commands, ascending) and `fees` (total fees taken).

Examples (each is true):

```
run_ledger(["open a 100", "deposit a 50", "withdraw a 30"]) == Summary({"a": 120}, [], 0)
run_ledger(["open a 100", "open a 5", "withdraw a 101", "deposit b 5", "bogus a 1", "deposit a"]) == Summary({"a": 100}, [2, 3, 4, 5, 6], 0)
```

## 2. run_vm

```
def run_vm(program: str, max_steps: int) -> Result[list[int]]
```

Run a program for a small stack machine and return the numbers it printed, in order.

Program text: instructions are separated by newlines or by `;`. A `#` starts a comment that runs to the end of the line (a `;` inside a comment is part of the comment). Words inside an instruction are separated by spaces; empty instructions are ignored. Instruction names are case-sensitive.

Instructions:
- `push N` pushes the integer N (digits 0-9 with an optional leading `-`).
- `pop` discards the top value. `dup` pushes a copy of the top value. `swap` exchanges the top two values.
- `add`, `sub`, `mul`, `div`, `mod` pop b, then pop a, and push a+b, a-b, a*b, a divided by b, or the remainder. Division rounds toward negative infinity and the remainder has the sign of b (-7 div 2 is -4, -7 mod 2 is 1).
- `print` pops the top value and appends it to the output.
- `label NAME` does nothing when executed; it marks a position.
- `jmp NAME` continues at the label. `jz NAME` pops a value and continues at the label if it is 0.
- `call NAME` continues at the label and remembers the instruction after the call; `ret` returns to the most recently remembered one.
- `halt` stops the program. The program also stops after its last instruction.

Before running anything, the whole program is validated: an unknown instruction, a missing, extra or malformed operand, the same label defined twice, or a jump or call to a label that is not defined anywhere is an error, even if that instruction would never be reached.

Errors while running: an instruction that needs more values than the stack holds, `ret` with nothing to return to, division or remainder by 0, and executing more than `max_steps` instructions (every executed instruction counts, including `label`).

Examples (each is true):

```
run_vm("push 2; push 3; add; print", 100) == Ok([5])
run_vm("push 3\nlabel top\ndup\nprint\npush 1\nsub\ndup\njz end\njmp top\nlabel end", 100) == Ok([3, 2, 1])
run_vm("pop", 100).is_err()
```
