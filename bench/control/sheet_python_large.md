# Tasks
Write 2 functions in Python. For each task write ONE file named `<function name>.py`
containing only that function (plus any helper functions it needs). Do not write tests,
example calls or explanations in the files.

The types below are already defined; do not define them again.

```
from __future__ import annotations
from dataclasses import dataclass

@dataclass
class Item:
    name: str
    price: float
    qty: int

@dataclass
class Num:
    value: float

@dataclass
class Add:
    left: "Expr"
    right: "Expr"

@dataclass
class Mul:
    left: "Expr"
    right: "Expr"

@dataclass
class Neg:
    inner: "Expr"

Expr = Num | Add | Mul | Neg

@dataclass
class Sale:
    region: str
    amount: float
    units: int

@dataclass
class Stats:
    total: float
    units: int
    average: float

@dataclass
class AddStock:
    sku: str
    qty: int

@dataclass
class RemoveStock:
    sku: str
    qty: int

@dataclass
class Rename:
    old: str
    new: str

Op = AddStock | RemoveStock | Rename

@dataclass
class Summary:
    balances: dict[str, int]
    rejected: list[int]
    fees: int
```

Rules for Python: Python 3.12 or newer; the standard library is allowed, nothing else.
Where a task says "error", raise `ValueError`. Where it says "None", return `None`.
In the examples, `raises(f)` means that calling `f()` raises `ValueError`.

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
def run_vm(program: str, max_steps: int) -> list[int]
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
run_vm("push 2; push 3; add; print", 100) == [5]
run_vm("push 3\nlabel top\ndup\nprint\npush 1\nsub\ndup\njz end\njmp top\nlabel end", 100) == [3, 2, 1]
raises(lambda: run_vm("pop", 100))
```
