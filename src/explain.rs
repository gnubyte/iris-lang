//! `iris explain <CODE>`: longer explanations of diagnostic codes.
//! Codes are stable; tools and models can key on them.

const CODES: &[(&str, &str, &str)] = &[
    ("E0101", "syntax error", "The parser expected something else here. Iris syntax is Python syntax: blocks start with `:` and are indented by 4 spaces."),
    ("E0201", "undefined name", "The name is not a variable, function, class or built-in. Variables exist only after an assignment. Built-ins need no import; see `iris api`."),
    ("E0202", "variable may be unassigned", "A variable is read on a path where it was never assigned (for example it is only set inside an `if`). Give it a value before the branch."),
    ("E0204", "unknown module", "Iris programs import only their own .iris files. Everything else is in the built-in namespaces: math, json, fs, http, time, rand, env, proc, llm, browser."),
    ("E0205", "unknown method or member", "The type has no such method. `iris api <type>` lists what exists; the message usually names the closest match. A common case: `.unwrap()`, `.unwrap_or(d)` or `.is_some()` on a value that is no longer optional because it was already tested for `None` — the call is redundant and `iris fix` drops it."),
    ("E0301", "type mismatch", "A value of one type was used where another is required. Common cases: a `Result` that needs `?`, an optional that needs a `None` test, a number that needs `str(...)`."),
    ("E0302", "missing parameter type", "Every parameter needs a type annotation: `def f(x: int, name: str) -> bool:`."),
    ("E0309", "type arguments", "A generic class or enum is written with its type arguments wherever it names a type: `Stack[int]`, `Maybe[str]`, as with `list[int]`. A class that is not generic takes none. Type parameters are declared in brackets after the name (`class Stack[T]:`, `def first[T](xs: list[T]) -> T:`) and are names you choose, not built-in types."),
    ("E0311", "cannot infer type", "An empty literal such as `[]` or `{}` never received an element, or a generic class was built from nothing that says what it holds (`Stack()`). Annotate the variable: `xs: list[int] = []`, `s: Stack[int] = Stack()`."),
    ("E0313", "not a condition", "Conditions must be `bool`. Non-empty tests work for str/list/dict/set; numbers need an explicit comparison (`n != 0`); optionals of numbers/strings need `x is not None`."),
    ("E0314", "value may be None / is a Result", "The value must be unwrapped first: test optionals with `if x is not None:`; unwrap results with `?`, `match`, or `.unwrap_or(default)`."),
    ("E0320", "missing return", "A function that declares a return type must return on every path."),
    ("E0321", "`?` not allowed here", "`?` hands an error to the caller, so the enclosing function must itself return `Result[...]`. Otherwise handle the error locally."),
    ("E0322", "missing return type", "The function returns a value but declares no return type. Add `-> T` (`iris fix` does it)."),
    ("E0330", "ignored Result", "A call that can fail was used as a statement, so its error would vanish. Add `?`, handle it, or write `_ = call()` to ignore it on purpose."),
    ("E0340", "non-exhaustive match", "`match` must cover every variant (or end with `case _:`), so adding a variant later cannot silently skip code."),
    ("E0350", "class does not provide an interface", "An interface lists method signatures; a class or enum provides it by defining every one of them with the same parameters, return type and `mut self`. The help line names the method that is missing or different. Writing `class Circle(Shape):` asks for this check at the class itself."),
    ("E0351", "interface type in JSON decoding", "JSON does not say which class a value is, so nothing can be decoded into an interface type. Decode into a class, or into an `enum` whose variants name the alternatives."),
    ("E0360", "element sends the wrong kind of message", "The second parameter of an app's `update` says what its elements send: the app's own `enum` of messages (`ui.button(\"Add\", Msg.Add)`), or `Event` for string events (`ui.button(\"Add\", \"add\")`). An element built with the other kind would send something `update` cannot receive."),
    ("E0361", "value handler is not a plain placement", "An input's text reaches `update` inside a message. The handler says where it goes: a variant (`ui.input(text, Msg.Draft)`) or `lambda text: Msg.Rename(id, text)`. Messages travel through the page as data, so the handler cannot compute with the text; convert or validate it in `update`."),
    ("E0362", "message is not plain data", "An app's messages are stored in the page as JSON and decoded when an event arrives, so the message `enum` may only carry data: numbers, strings, collections, classes and enums of those. Keep functions, tasks and interface values in the model and send an id or a name."),
    ("E0401", "mutating a by-value parameter", "Arguments are passed by value. To change the caller's value declare the parameter `mut` (`def push(mut xs: list[int], x: int)`); methods that modify the object take `mut self`."),
    ("E0402", "mutating a loop copy", "`for x in xs` gives a copy of each element. Use `for x in mut xs:` to modify elements in place."),
    ("E0403", "mutating a module-level variable", "Functions can read module-level variables but not change them. Pass the state as a `mut` parameter or return the new value."),
    ("E0411", "replacing a `mut` interface parameter", "A variable of a specific class may be passed to a `mut` parameter of an interface type. The function can change it through `mut self` methods, but assigning it a new value could change its class behind the caller's back. Return the new value instead."),
    ("E0406", "assigning a captured variable", "Lambdas and nested functions capture variables by value; they cannot rebind outer variables."),
    ("E0501", "undeclared effect", "The function does I/O (directly or through a callee) that its signature does not declare. Add `uses fs, net, ...` after the signature (`iris fix` does it). Effects make it visible in review what code can touch."),
    ("E0502", "effect not declared by the interface", "Code that holds a value of an interface type sees only the interface, so each interface method must declare every effect its classes may have: `def save(self, text: str) -> Result[None] uses fs`. `iris fix` adds it."),
    ("E0601", "invalid goal body", "A goal contains a docstring, settings (`attempts = 5`) and `check <condition>` lines only."),
    ("E0602", "unknown goal setting", "Settings: mode, model, provider, attempts, steps, budget, max_tokens, timeout, temperature, effort, start, context, freeze, heal."),
    ("E0603", "goal implementation exceeds its effects", "Model-written code is sandboxed to the effects the goal declares with `uses` (none by default: pure computation only)."),
    ("E0604", "goal implementation signature mismatch", "The implementation must define a function with exactly the goal's name, parameters and return type."),
    ("E0608", "goal without checks", "A goal needs at least one `check`: without measurement there is no way to know it was met."),
    ("E0611", "unimplemented function", "A body of `...` is a placeholder. Write the body, or turn the function into a `goal` with `mode = \"code\"` and let a model implement it against your checks."),
    ("E0701", "non-Iris operator", "`&&`, `||`, `!`, `===` are spelled `and`, `or`, `not`, `==`."),
    ("E0710", "try/except", "Iris has no exceptions. Fallible functions return `Result[T]`; use `?`, `match`, or `.unwrap_or(...)`."),
    ("E0720", "__init__", "Classes are typed records: declare fields at class level and the constructor is generated. `iris fix` converts simple `__init__` methods."),
    ("E0722", "inheritance", "There is no inheritance. Use an `enum` with data-carrying variants for alternatives, and plain functions for shared behaviour."),
    ("E0727", "invalid interface body", "An interface contains method signatures only: `def area(self) -> float`, one per line, each taking `self`. No fields, no method bodies (Python's placeholder bodies `...` and `pass` are accepted), no base list."),
    ("E0728", "Protocol/ABC base class", "An interface is declared with `interface Shape:` followed by method signatures. Classes provide it by defining the methods; there is no base class to derive from (`iris fix` rewrites `class Shape(Protocol):`)."),
    ("E0725", "Generic[T] base", "Type parameters are written in brackets after the class name: `class Stack[T]:`. There is no `Generic` base class (`iris fix` rewrites it)."),
    ("E0726", "TypeVar", "Type parameters are not variables. Instead of `T = TypeVar(\"T\")`, declare `T` where it is used: `def first[T](xs: list[T]) -> T:` or `class Stack[T]:` (`iris fix` removes the line and adds the brackets)."),
    ("W0901", "not compiled ahead of time yet", "`iris build --target wasm` compiles functions over `int`, `float` and `bool` straight to WebAssembly. A function that uses anything else (strings, collections, classes, `T?`/`Result`, effects such as `print`, module-level variables) — or calls such a function — is left out of the module and named with the reason; it is never compiled approximately. It still runs with `iris run` and in every other build."),
];

pub fn explain(code: &str) -> i32 {
    let code = code.trim().to_uppercase();
    match CODES.iter().find(|(c, _, _)| *c == code) {
        Some((c, title, text)) => {
            println!("{} — {}\n\n{}", c, title, text);
            0
        }
        None => {
            println!("no long explanation for `{}`; the diagnostic's own `help` line is the reference", code);
            1
        }
    }
}

pub fn list() {
    for (c, title, _) in CODES {
        println!("{}  {}", c, title);
    }
}
