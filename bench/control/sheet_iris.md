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
Write 22 functions in Iris. For each task write ONE file named `<function name>.iris`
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
```

Rules for Iris: use only what the primer above describes. Where a task says "error",
return `Err("...")` (the signature has a `Result[...]` return type). Where it says "None",
return `None` (the signature has an optional `T?` return type).

Each task shows a few examples. Your function is also measured against further checks
you cannot see, so follow the description exactly, including the error cases.

## 1. word_freq

```
def word_freq(text: str) -> dict[str, int]
```

Count how often each word occurs. Words are maximal runs of letters, compared case-insensitively (keys are lowercase); everything else separates words.

Examples (each is true):

```
word_freq("the cat and the hat") == {"the": 2, "cat": 1, "and": 1, "hat": 1}
word_freq("It's it's IT") == {"it": 3, "s": 2}
word_freq("") == {}
word_freq("one,two;;two  ONE") == {"one": 2, "two": 2}
```

## 2. top_k

```
def top_k(counts: dict[str, int], k: int) -> list[str]
```

The k keys with the highest counts, highest first; ties in alphabetical order.

Examples (each is true):

```
top_k({"a": 2, "b": 5, "c": 2, "d": 1}, 3) == ["b", "a", "c"]
top_k({"x": 1}, 5) == ["x"]
top_k({}, 2) == []
```

## 3. parse_kv

```
def parse_kv(line: str) -> Result[tuple[str, int]]
```

Parse "key=123" (spaces around the key and the number are allowed). Errors: no "=" in the line, an empty key, or a value that is not an integer.

Examples (each is true):

```
parse_kv("port=8080") == Ok(("port", 8080))
parse_kv("  retries =  3 ") == Ok(("retries", 3))
parse_kv("x=-5") == Ok(("x", -5))
parse_kv("novalue").is_err()
parse_kv("=4").is_err()
parse_kv("a=b").is_err()
```

## 4. median

```
def median(xs: list[float]) -> float?
```

The median of the numbers (mean of the two middle ones for an even count); None for an empty list. The input list must not be modified.

Examples (each is true):

```
median([3.0, 1.0, 2.0]) == 2.0
median([4.0, 1.0, 3.0, 2.0]) == 2.5
median([7.5]) == 7.5
median([]) == None
```

## 5. rle

```
def rle(s: str) -> str
```

Run-length encode: each run of a repeated character becomes the character followed by the run length.

Examples (each is true):

```
rle("aaabcc") == "a3b1c2"
rle("") == ""
rle("z") == "z1"
rle("aabbaa") == "a2b2a2"
```

## 6. roman

```
def roman(n: int) -> str
```

Roman numeral for 1 <= n <= 3999.

Examples (each is true):

```
roman(1) == "I"
roman(4) == "IV"
roman(9) == "IX"
roman(14) == "XIV"
roman(1994) == "MCMXCIV"
roman(3888) == "MMMDCCCLXXXVIII"
```

## 7. balanced

```
def balanced(src: str) -> bool
```

True when every bracket ( [ { is closed by the matching bracket in the right order. Other characters are ignored.

Examples (each is true):

```
balanced("f(a[1], {b: (c)})")
balanced("")
not balanced("(]")
not balanced("((")
not balanced(")(")
```

## 8. invoice_total

```
def invoice_total(items: list[Item], tax_rate: float) -> float
```

Sum of price * qty over the items, plus tax (tax_rate is a fraction such as 0.2), rounded to 2 decimals.

Examples (each is true):

```
invoice_total([Item("pen", 1.5, 4), Item("book", 12.25, 1)], 0.2) == 21.9
invoice_total([], 0.5) == 0.0
invoice_total([Item("x", 0.333, 3)], 0.0) == 1.0
```

## 9. with_discount

```
def with_discount(items: list[Item], percent: float) -> list[Item]
```

A new list in which every item costing more than 10.0 has its price reduced by `percent` percent. Cheaper items are unchanged. Order is preserved. The input must not be modified.

Examples (each is true):

```
with_discount([Item("a", 20.0, 1), Item("b", 5.0, 2)], 25.0) == [Item("a", 15.0, 1), Item("b", 5.0, 2)]
with_discount([], 10.0) == []
[i.price for i in with_discount([Item("c", 100.0, 1)], 0.0)] == [100.0]
```

## 10. evaluate

```
def evaluate(e: Expr) -> float
```

Evaluate the arithmetic expression tree.

Examples (each is true):

```
evaluate(Expr.Num(2.5)) == 2.5
evaluate(Expr.Add(Expr.Num(1.0), Expr.Mul(Expr.Num(2.0), Expr.Num(3.0)))) == 7.0
evaluate(Expr.Neg(Expr.Add(Expr.Num(1.0), Expr.Num(1.0)))) == -2.0
```

## 11. merge_intervals

```
def merge_intervals(xs: list[tuple[int, int]]) -> list[tuple[int, int]]
```

Merge overlapping or touching closed intervals; the result is sorted by start.

Examples (each is true):

```
merge_intervals([(1, 3), (2, 6), (8, 10), (15, 18)]) == [(1, 6), (8, 10), (15, 18)]
merge_intervals([(5, 7), (1, 2), (2, 4)]) == [(1, 4), (5, 7)]
merge_intervals([]) == []
merge_intervals([(1, 10), (2, 3)]) == [(1, 10)]
```

## 12. matrix_mul

```
def matrix_mul(a: list[list[int]], b: list[list[int]]) -> Result[list[list[int]]]
```

Matrix product a x b. Error when the number of columns of a differs from the number of rows of b.

Examples (each is true):

```
matrix_mul([[1, 2], [3, 4]], [[5, 6], [7, 8]]) == Ok([[19, 22], [43, 50]])
matrix_mul([[1, 2, 3]], [[1], [2], [3]]) == Ok([[14]])
matrix_mul([[1, 2]], [[1, 2]]).is_err()
```

## 13. calc

```
def calc(src: str) -> Result[float]
```

Evaluate an arithmetic expression: decimal numbers, + - * /, parentheses, unary minus, any amount of spaces. Usual precedence, left to right. Errors: an empty or malformed expression, an unknown character, division by zero.

Examples (each is true):

```
calc("1 + 2 * 3") == Ok(7.0)
calc("(1 + 2) * 3") == Ok(9.0)
calc("2 *").is_err()
```

## 14. topo_sort

```
def topo_sort(deps: dict[str, list[str]]) -> Result[list[str]]
```

`deps` maps an item to the items that must come before it. Return every item mentioned (as a key or as a dependency) exactly once, each after all of its dependencies; whenever several items are ready, the alphabetically smallest comes first. Error when there is a cycle.

Examples (each is true):

```
topo_sort({"b": ["a"], "c": ["b"]}) == Ok(["a", "b", "c"])
topo_sort({"a": ["a"]}).is_err()
```

## 15. apply_ops

```
def apply_ops(stock: dict[str, int], ops: list[Op]) -> Result[dict[str, int]]
```

Return the stock after applying the operations in order. Adding increases a quantity (creating the sku if needed). Removing decreases it: error when the sku is missing or has too little; an sku that reaches 0 is deleted. Rename moves a quantity from `old` to `new`: error when `old` is missing or `new` already exists. The `stock` passed in must not be modified, whether or not an error occurs.

Examples (each is true):

```
apply_ops({"nut": 5}, [Op.Add("bolt", 2), Op.Remove("nut", 5)]) == Ok({"bolt": 2})
apply_ops({"nut": 1}, [Op.Remove("nut", 2)]).is_err()
```

## 16. parse_csv_line

```
def parse_csv_line(line: str) -> Result[list[str]]
```

Split one CSV line into fields at commas. A field that starts with a double quote runs to the closing double quote; inside it commas are ordinary characters and two double quotes ("") stand for one. A double quote that is not at the start of a field is an ordinary character. Unquoted fields are kept exactly as written (no trimming). The empty line is one empty field. Errors: a quoted field that is never closed, or anything other than a comma or the end of the line after a closing quote.

Examples (each is true):

```
parse_csv_line("a,b,c") == Ok(["a", "b", "c"])
parse_csv_line('a,"b,c",d') == Ok(["a", "b,c", "d"])
parse_csv_line('"abc').is_err()
```

## 17. days_between

```
def days_between(a: str, b: str) -> Result[int]
```

Both arguments are dates written exactly as "YYYY-MM-DD" (four, two and two digits, year at least 1). Return the number of days from `a` to `b` (negative when `b` is earlier). Gregorian leap-year rules. Errors: text in any other format, or a date that does not exist.

Examples (each is true):

```
days_between("2024-01-01", "2024-03-01") == Ok(60)
days_between("2023-02-29", "2023-03-01").is_err()
```

## 18. wrap

```
def wrap(text: str, width: int) -> list[str]
```

Break text into lines of at most `width` characters (width >= 1). Words are the pieces between runs of whitespace. A word longer than `width` is first cut into pieces of `width` characters (the last piece may be shorter) and the pieces are then treated as separate words. Fill each line greedily with as many words as fit, joined by single spaces. Text without words gives an empty list.

Examples (each is true):

```
wrap("the quick brown fox", 10) == ["the quick", "brown fox"]
wrap("abcdefghij", 4) == ["abcd", "efgh", "ij"]
```

## 19. shortest_path

```
def shortest_path(grid: list[str]) -> int?
```

The grid is a list of rows of equal length: 'S' is the start, 'E' the end, '#' a wall, '.' open floor. Moving one cell up, down, left or right is one step. Return the number of steps on a shortest path from S to E, or None when there is no path or the grid has no S or no E.

Examples (each is true):

```
shortest_path(["S.E"]) == 2
shortest_path(["S#E"]) == None
```

## 20. format_table

```
def format_table(rows: list[list[str]]) -> str
```

Render rows of cells as text. Rows may have different lengths; missing cells count as empty. Every column is as wide as its longest cell; cells are padded with spaces on the right, columns are joined with " | ", then trailing spaces are removed from each line. Lines are joined with "\n" (no final newline). No rows gives the empty string.

Examples (each is true):

```
format_table([["a", "bb"], ["ccc", "d"]]) == "a   | bb\nccc | d"
format_table([["x"]]) == "x"
```

## 21. lru_trace

```
def lru_trace(capacity: int, keys: list[str]) -> list[str]
```

Simulate a least-recently-used cache holding at most `capacity` keys (capacity >= 1) that is accessed with `keys` in order. Accessing a key that is present makes it the most recently used; accessing an absent key inserts it, first evicting the least recently used key when the cache is full. Return the evicted keys in the order they were evicted.

Examples (each is true):

```
lru_trace(2, ["a", "b", "c"]) == ["a"]
lru_trace(2, ["a", "b", "a", "c"]) == ["b"]
```

## 22. region_stats

```
def region_stats(sales: list[Sale]) -> dict[str, Stats]
```

Group the sales by region. For each region: `total` is the sum of the amounts rounded to 2 decimals, `units` the sum of the units, and `average` the (unrounded) total divided by the units, rounded to 2 decimals, or 0.0 when the units are 0.

Examples (each is true):

```
region_stats([Sale("eu", 10.0, 2), Sale("us", 5.5, 1), Sale("eu", 2.5, 3)]) == {"eu": Stats(12.5, 5, 2.5), "us": Stats(5.5, 1, 5.5)}
```
