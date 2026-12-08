# The Iris language

Iris is statically typed, compiled, memory-safe Python. If you (or a model) can write
typed Python, you can write Iris; this document is about what is different and why.
Every construct shown here is executed by `tests/run/tour.iris` (the app model by
`examples/todo.iris` and `tests/run/ui_messages.iris`).

- [Types and variables](#types-and-variables)
- [Values, not references](#values-not-references)
- [Classes and enums](#classes-and-enums)
- [Generic classes and enums](#generic-classes-and-enums)
- [Interfaces](#interfaces)
- [Errors are values](#errors-are-values)
- [Optionals](#optionals)
- [Functions, closures, generics](#functions-closures-generics)
- [Effects](#effects)
- [Concurrency](#concurrency)
- [Modules, tests, program entry](#modules-tests-program-entry)
- [Apps](#apps)
- [The standard library](#the-standard-library)
- [Differences from Python at a glance](#differences-from-python-at-a-glance)

## Types and variables

```iris
count = 0                      # int — inferred
ratio = 7 / 2                  # float: `/` always gives float, `//` gives int
names: list[str] = []          # annotate when a literal is empty
ages = {"ada": 36}             # dict[str, int]
pair = (1, "a")                # tuple[int, str]
maybe: int? = None             # optional
```

| Type | Notes |
|---|---|
| `int` | 64-bit signed. Overflow is an error (a trap), never a silent wrap. |
| `float` `bool` `str` `None` | `str` is Unicode text; indexing and `len` count characters. |
| `list[T]` `dict[K, V]` `set[T]` `tuple[A, B]` | Python's containers, with Python's methods. `dict` keeps insertion order. |
| `T?` | "`T` or `None`". Also accepted: `Optional[T]`, `T \| None`. |
| `Result[T]` | A `T`, or an `Error`. See below. |
| `fn(A, B) -> R` | Function values. Also accepted: `Callable[[A, B], R]`. |
| `Task[T]` | A running task (`spawn`). |
| `Json` | A dynamic JSON value: `j["key"]`, `j[0]`, `j.as_str()`, `j.as_int()`, ... |

Parameters and return types are always annotated; locals are inferred from their first
assignment. A name may be assigned a value of a different type later — that declares a new
variable of the same name (`data = fs.read(p)?` then `data = json.loads(data)?`).
Variables are function-scoped, as in Python, and the compiler proves each one is assigned
before use.

Numbers: `/` is true division, `//` and `%` follow Python (floor), `**` is power. `int("42")`
and `float("1.5")` *parse* and therefore return `Result`; `int(3.9)` truncates.

Conditions must be `bool`. As in Python, a `str`, `list`, `dict` or `set` is true when
non-empty. Numbers are not conditions (`if n != 0:`), and an optional number or string
must be tested explicitly (`if x is not None:`), because "zero or missing?" is exactly the
kind of ambiguity that produces bugs.

Mixed literals made only of JSON-compatible values are `Json`:
`{"model": name, "max_tokens": 100, "stream": False}` is a `dict[str, Json]`.

## Values, not references

This is the one deep difference from Python. **Assignment and argument passing copy.**
(The copy is free until someone mutates: the implementation shares storage and copies on write.)

```iris
a = Account("ada")
b = a
b.deposit(50.0)        # changes b only
```

Consequences: no aliasing bugs, no "who else holds this list?", no data races between
tasks, no reference cycles — so plain reference counting is a complete memory manager and
there is no garbage collector and no pauses. Every value can be compared with `==`,
hashed, printed, converted to JSON and sent to another task.

Mutation is explicit wherever it crosses a boundary:

```iris
def bump_all(mut accounts: list[Account], bonus: float):   # `mut`: the caller's list changes
    for a in mut accounts:                                  # `in mut`: elements change in place
        a.deposit(bonus)

class Account:
    def deposit(mut self, amount: float): ...               # `mut self`: the method modifies the object
```

Without the marker, the compiler rejects the mutation and offers the fix — it never
silently mutates a copy:

```
error[E0401]: cannot modify parameter `xs`: arguments are passed by value
  fix (auto): make `xs` a `mut` parameter -> insert `mut `
```

Update nested data through its full path (`grid[i][j] = 1`, `world.players[0].score += 1`),
not through a temporary (`row = grid[i]` is a copy). Module-level variables can be read
from functions but changed only by top-level code. Closures capture variables by value.

## Classes and enums

A class is a typed record with methods. The constructor is generated; there is no
`__init__` and no inheritance.

```iris
class Account:
    owner: str
    balance: float = 0.0
    history: list[float] = []

    def summary(self) -> str:
        return f"{self.owner}: {self.balance:.2f}"

a = Account("ada")                       # or Account(owner="ada", balance=5.0)
```

Alternatives are enums whose variants carry data, taken apart with `match`. A `match` must
be exhaustive, so adding a variant later cannot silently skip code.

```iris
enum Tree:
    Leaf(value: int)
    Node(left: Tree, right: Tree)

    def total(self) -> int:
        match self:
            case Leaf(v):
                return v
            case Node(l, r):
                return l.total() + r.total()

tree = Tree.Node(Tree.Leaf(1), Tree.Leaf(2))
```

Patterns: literals, `_`, names (bind), `Variant(a, b)`, `Enum.Variant(...)`, `Ok(v)`, `Err(e)`,
`None`, tuples `(a, b)`, alternatives `A | B`, and guards (`case Num(v) if v > 0:`).

## Generic classes and enums

A class or enum can be written once for every element type. Its type parameters go in
brackets after the name, exactly as on a generic function:

```iris
class Stack[T]:
    items: list[T] = []

    def push(mut self, x: T):
        self.items.append(x)

    def pop(mut self) -> T?:
        return self.items.pop() if self.items else None

    def map[U](self, f: fn(T) -> U) -> Stack[U]:      # a method may add parameters of its own
        return Stack([f(x) for x in self.items])

enum Maybe[T]:
    Nothing
    Just(value: T)

s = Stack([1, 2])                 # a Stack[int]: inferred from the argument
names: Stack[str] = Stack()       # nothing to infer from, so the annotation says it
floats = Stack[float]()           # or write the type arguments at the call, as in Python
m: Maybe[int] = Nothing
```

`Stack[int]` and `Stack[str]` are different types, and inside the class `T` stands for
whichever one the value was built with: `s.pop()` is an `int?`, `names.map(len)` a `Stack[int]`.
Wherever a generic type is *written* — a parameter, a field, a return type — its arguments are
required (`Stack[int]`, as with `list[int]`), so a signature always says what a container
holds. `json.parse(text, Stack[int])` decodes with them, and patterns see through them
(`case Just(v):` binds an `int` for a `Maybe[int]`).

Generics cost nothing at run time: values carry no type arguments, the checker does all the
work. Python's older spelling — `T = TypeVar("T")`, `class Stack(Generic[T])` — is recognised
and rewritten by `iris fix`.

## Interfaces

An interface is a list of method signatures. Every class — or enum — that defines those
methods can be used where the interface is expected:

```iris
interface Shape:
    def area(self) -> float
    def name(self) -> str

class Circle:
    r: float

    def area(self) -> float:
        return math.pi * self.r ** 2

    def name(self) -> str:
        return "circle"

class Rect(Shape):                      # naming the interface is optional; it is checked here
    w: float
    h: float

    def area(self) -> float:
        return self.w * self.h

    def name(self) -> str:
        return "rect"

def total(shapes: list[Shape]) -> float:
    return sum([s.area() for s in shapes])     # each call runs the method of the value's own class

shapes: list[Shape] = [Circle(1.0), Rect(2.0, 3.0)]
total(shapes)
total([Circle(1.0), Circle(2.0)])              # a list[Circle] is a list[Shape]
```

**Why "has the methods" and not "says so".** This is duck typing — what every Python
programmer already does — made checkable; it is how Python's own `typing.Protocol` works.
A class does not need to know an interface exists in order to provide it, so classes written
earlier, in another module, or by a model that never saw the interface fit without an edit,
and there is no hierarchy to design: Iris still has no inheritance, and nothing is inherited
from an interface (it has no fields and no method bodies). Writing `class Rect(Shape):` is an
optional statement of intent with one concrete benefit: a missing or mistyped method is
reported at the class, not at its first use. Either way the error says exactly what differs:

```
error[E0350]: argument `shapes`: `Square` does not provide interface `Shape`
  help: `Square.area` is `def area(self) -> int`, but `Shape` requires `def area(self) -> float` (the return type differs)
```

A value of interface type *is* the object — copied like any other value, compared with `==`,
printed, encoded to JSON as its class — and a method call is dispatched on its class when the
program runs. What you can do with a `Shape` is what the interface lists: no fields, no
`isinstance`, no taking it apart. That is the dividing line with enums:

* the alternatives are a **closed set** and code needs to tell them apart → an `enum` and
  `match`, which the compiler checks for completeness;
* the set is **open** and callers only need common behaviour → an interface.

The remaining rules follow from value semantics and effects:

* A method that changes the object is declared `def grow(mut self, by: float)` in the
  interface. A variable of a class can be passed to a `mut` parameter of interface type; the
  function can change it through such methods but cannot replace it (`E0411`), so the
  caller's variable keeps its class.
* An interface method lists the effects its classes may have (`def save(self, text: str) ->
  Result[None] uses fs`). A class that does more is rejected where it is used as the interface.
* Because arguments are copies, a `list[Circle]` is accepted where a `list[Shape]` is expected
  (likewise `dict` values, sets, tuples, optionals and results). A literal that mixes classes
  needs the annotation: `shapes: list[Shape] = [...]`.
* A generic class provides an interface for the type arguments that fit (`Buffer[int]` where
  the interface speaks of `int`). Interfaces themselves cannot be generic yet.
* An interface value cannot be decoded from JSON — the data does not say which class to
  build. Decode into a class, or into an enum whose variants name the alternatives.

Python's spellings — `class Shape(Protocol):`, `class Shape(ABC):` with `@abstractmethod` —
are rewritten by `iris fix`.

## Errors are values

There are no exceptions. A function that can fail says so in its type.

```iris
def safe_ratio(a: int, b: int) -> Result[float]:
    if b == 0:
        return Err(Error("division by zero", kind="math"))   # or just Err("message")
    return a / b                                              # plain values are wrapped in Ok

def half_of(text: str) -> Result[str]:
    n = int(text)?                    # `?`: on Err, return it to our caller
    r = safe_ratio(n, 2)?
    return f"{r:.1f}"
```

Handling: `match r:` with `case Ok(v):` / `case Err(e):` (`e.msg`, `e.kind`), or
`r.unwrap_or(default)`, `r.is_ok()`, `r.ok()` (→ `T?`). A `Result` cannot be ignored:
calling a fallible function as a bare statement is a compile error (`_ = f()` to discard on purpose).

Bugs — an index out of range, a failed `assert`, integer overflow, `.unwrap()` on a failure —
are *traps*: the program stops with a message, a source excerpt and the call stack. Traps
are not catchable in-language; they end the task, test or goal attempt that hit them.

## Optionals

```iris
def average(xs: list[float]) -> float?:
    if not xs:
        return None
    return sum(xs) / len(xs)

avg = average(data)
if avg is not None:
    print(avg + 1.0)             # `avg` is a float here
print(avg or 0.0)                # `or` on an optional falls back only for None (a present 0.0 is kept)
print(ages.get("zed", 0))        # most APIs have a default-taking form
```

The compiler tracks `is None` / `is not None` tests (including early returns and
`and`/`or` chains) on local variables. Fields are not narrowed — bind them to a local first.

## Functions, closures, generics

```iris
def greet(name: str, punctuation: str = "!") -> str:
    return f"Hello, {name}{punctuation}"

greet("Ada", punctuation="?")

def first[T](xs: list[T], default: T) -> T:        # generic function
    return xs[0] if xs else default

double = lambda x: x * 2                           # parameter types come from context
sorted(people, key=lambda p: (-p.age, p.name))

def counter(start: int) -> fn(int) -> int:         # nested functions capture by value
    def add(n: int) -> int:
        return start + n
    return add
```

## Effects

A function's signature lists what it can do to the outside world.

```iris
def load(path: str) -> Result[str] uses fs:
    return fs.read(path)
```

Effects: `fs` `net` `proc` `env` `time` `rand` `llm` `browser` `io`. They propagate: a
function that calls `load` must declare `uses fs` too. The compiler infers them, so
forgetting one is a one-keystroke `iris fix`; the point is that they are *visible* —
in review, a model-written function that suddenly gains `uses net` stands out — and
*enforceable*: code written by a model for a `goal` is compiled under the effects that goal
declares, which is none by default. `iris check --effects` prints the table for a program.

## Concurrency

Any function may wait on I/O; there is no `async`/`await` colouring. To run things in
parallel, spawn tasks:

```iris
tasks = [spawn fetch(url) for url in urls]     # each a Task[Result[Response]]
pages = await tasks                            # a list of results, in order
```

Tasks run on real threads. Because values are never shared mutably, there are no locks
and no data races by construction: a task works on its own copies. A trap inside a task
surfaces at its `await`.

## Modules, tests, program entry

```iris
import lib.shapes                    # lib/shapes.iris next to this file
from lib.shapes import Box, area

test "area of a unit square":
    assert area(Shape.Square(1.0)) == 1.0
```

A program's top-level statements run in order; a file with only definitions runs
`main()`. `if __name__ == "__main__":` works as in Python. `iris test` runs the `test`
blocks (and verifies code goals) without running top-level code. Built-in namespaces need
no import, and there is nothing else to import: Iris has no third-party packages.

## Apps

An interactive app is a model, the messages it reacts to, and three functions. The same
file opens as a desktop window (`iris app`), builds into one HTML page that runs it as
WebAssembly (`iris build --target web`), and is tested without either (`iris test`).

```iris
class Model:
    count: int = 0
    name: str = ""

enum Msg:                                   # everything the user can do
    Add
    AddMany(n: int)
    Name(text: str)

def init() -> Model:
    return Model()

def update(mut model: Model, msg: Msg):
    match msg:                              # exhaustive: a new message cannot be forgotten
        case Add:
            model.count += 1
        case AddMany(n):
            model.count += n
        case Name(text):
            model.name = text

def view(model: Model) -> Node:
    return ui.column([
        ui.heading(f"{model.name}: {model.count}"),
        ui.button("Add", Msg.Add),                           # an element carries the message it sends
        ui.button("+10", Msg.AddMany(10)),
        ui.input(model.name, Msg.Name, placeholder="Name"),  # an input names the variant that gets its text
    ])

test "counting":
    m = init()
    update(m, Msg.AddMany(10))
    assert m.count == 10
```

The model is a value, a message is a value and the view is a pure function of the model, so
the whole app can be tested, logged and replayed like any other data.

* **Elements.** `ui.button(label, msg)` and `ui.checkbox(label, checked, msg)` send the message
  they are given. `ui.input(value, handler, placeholder="", kind="text", on_enter=msg)` and
  `ui.select(options, selected, handler)` have a value to deliver, so they take a *value
  handler*: the variant whose one `str` field receives the text (`Msg.Name`), or, for a
  variant with more fields, a lambda that says where the text goes
  (`lambda text: Msg.Rename(id, text)`). A checkbox given a handler delivers `"true"`/`"false"`.
  Layout and text: `ui.column row grid card heading paragraph link image text styled attr`.
* **Messages are data.** In the page a message is JSON on the element; when the user acts,
  the shell hands it back and the runtime decodes it as a `Msg` — with the same path-precise
  type checking as `json.parse` — before `update` sees it. Nothing but data crosses between
  the page and the program, in the desktop shell and in the browser alike. That is why a
  handler may only *place* the text (`E0361`): convert or validate it in `update`.
* **Checked.** The compiler knows what `update` takes, so an element that would send anything
  else is an error at the element (`E0360`).
* **A variant is a function of its fields** wherever a function is expected — that is all
  `Msg.Name` is in `ui.input(...)`, and it works elsewhere too: `list(map(Msg.Name, names))`.

*String events* are the untyped alternative, and the form older programs use: give elements a
name instead of a message (`ui.button("Add", "add")`, `ui.button("Remove", "remove",
arg="3")`), declare `def update(mut model: Model, event: Event)`, and branch on `event.name`
(`event.value` is the element's value, `event.arg` its tag). They work exactly as before; an
app uses one style or the other.

## The standard library

`iris api` prints it (it is one readable file, `src/prelude.iris`); `iris api http` greps it.

| Namespace | Highlights |
|---|---|
| global | `print len range sorted reversed enumerate zip sum min max abs round any all map filter str int float bool ord chr input exit` |
| `math` | `sqrt floor ceil sin cos atan2 log exp pi e inf` |
| `json` | `loads(text) -> Result[Json]`, `dumps(value)`, `parse(text, T) -> Result[T]` (typed, with path-precise errors) |
| `fs` | `read write append exists is_dir list remove mkdir` |
| `http` | `get post request` → `Response(status, body, headers)`; `listen(port)` / `serve(port, handler)` for servers |
| `time` `rand` `env` `proc` | `now sleep monotonic`; `random randint choice shuffle seed`; `args get`; `run([...])` |
| `llm` | `ask(prompt) -> Result[str]` (for anything richer, declare a `goal`) |
| `browser` | `open(url) -> Result[Page]`; `page.click/fill/select/check/press/text/value/url/entered/trail/snapshot` |
| `ui` | `Node` builders (`column row grid card heading button input checkbox select ...`) that carry typed messages, `render`, `page` — see [Apps](#apps) |

## Differences from Python at a glance

| Python | Iris |
|---|---|
| dynamic types | static types; parameters and returns annotated |
| references everywhere | values; `mut` to modify a caller's data |
| `try` / `except` / `raise` | `Result[T]`, `?`, `match`, `Err("...")` |
| `None` anywhere | only where the type is `T?`, and tested before use |
| `class` with `__init__`, inheritance | typed fields, generated constructor, enums for alternatives |
| `Protocol` / `ABC`, duck typing | `interface` (checked duck typing); `TypeVar`/`Generic` → `class Stack[T]:` |
| truthiness of anything | `bool`, or non-empty `str`/`list`/`dict`/`set` |
| arbitrary-precision `int` | 64-bit, overflow traps |
| `import` anything, pip | your own files + built-in namespaces; no packages |
| `async def` / `await` | plain functions; `spawn` / `await` for parallelism |
| side effects anywhere | declared with `uses` |
| unittest / pytest | `test "name":` blocks |
| interpreter + virtualenv | one executable (`iris build`) |
