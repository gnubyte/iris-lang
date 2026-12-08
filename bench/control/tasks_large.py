"""The "large" tier: two tasks with many interacting rules, where mistakes are likely.

They are measured like the hard tier (visible examples plus hidden checks), and exist to
collect defects that models make by themselves, rather than defects seeded by hand.
"""
from tasks import T

IRIS_HEADER_LARGE = '''class Summary:
    balances: dict[str, int]
    rejected: list[int]
    fees: int
'''

PY_HEADER_LARGE = '''
@dataclass
class Summary:
    balances: dict[str, int]
    rejected: list[int]
    fees: int
'''

LEDGER_TEXT = """Process bank commands, one per line, and return the final state. Amounts are whole cents.

Words in a line are separated by one or more spaces; spaces at either end are ignored. A line with no words is skipped (it is not a command), but it still counts when numbering lines. Lines are numbered from 1. Command words and account names are case-sensitive.

Commands:
- `open NAME AMOUNT` creates an account with that balance. Rejected if an account with that name exists.
- `deposit NAME AMOUNT` adds to the balance.
- `withdraw NAME AMOUNT` subtracts from the balance. Rejected if the balance would go below 0 or the account is frozen.
- `transfer FROM TO AMOUNT` moves AMOUNT from one account to another. When AMOUNT is 1000 or more, a fee of 1% of AMOUNT (rounded down) is also taken from FROM and added to the total fees. Rejected if FROM and TO are the same, if FROM is frozen, or if FROM cannot pay AMOUNT plus the fee. (A frozen account can still receive.)
- `freeze NAME` freezes an account; rejected if it is already frozen. `unfreeze NAME` unfreezes it; rejected if it is not frozen.
- `close NAME` removes an account; rejected unless its balance is 0 and it is not frozen. The name can be opened again later.

AMOUNT must be written with the digits 0-9 only (no sign, no separators, no decimal point) and be greater than 0; otherwise the command is rejected. A command is also rejected if the command word is unknown, the number of words is wrong, or a named account does not exist. A rejected command changes nothing.

Return `balances` (every existing account), `rejected` (the line numbers of rejected commands, ascending) and `fees` (total fees taken)."""

VM_TEXT = """Run a program for a small stack machine and return the numbers it printed, in order.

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

Errors while running: an instruction that needs more values than the stack holds, `ret` with nothing to return to, division or remainder by 0, and executing more than `max_steps` instructions (every executed instruction counts, including `label`)."""

LEDGER_CASES = [
    (["open a 100", "deposit a 50", "withdraw a 30"], {"a": 120}, [], 0),
    (["open a 100", "open a 5", "withdraw a 101", "deposit b 5", "bogus a 1", "deposit a"], {"a": 100}, [2, 3, 4, 5, 6], 0),
    (["open a 10", "deposit a +5", "deposit a 1_000", "deposit a 5.0", "deposit a 0", "deposit a -3", "deposit a 007"], {"a": 17}, [2, 3, 4, 5, 6], 0),
    (["open a 5000", "open b 1", "transfer a b 999", "transfer a b 1000", "transfer a b 1050"], {"a": 1931, "b": 3050}, [], 20),
    (["open a 1005", "open b 1", "transfer a b 1000"], {"a": 1005, "b": 1}, [3], 0),
    (["open a 10", "transfer a a 5", "transfer a z 5", "transfer z a 5"], {"a": 10}, [2, 3, 4], 0),
    (["open a 100", "open b 100", "freeze a", "withdraw a 1", "transfer a b 1", "deposit a 5", "transfer b a 5", "freeze a", "unfreeze a", "unfreeze a", "withdraw a 10"],
     {"a": 100, "b": 95}, [4, 5, 8, 10], 0),
    (["open a 5", "close a", "withdraw a 5", "close a", "deposit a 1", "open a 7", "freeze a", "close a"], {"a": 7}, [2, 5, 8], 0),
    (["", "   ", "  open   a   10  ", "open b"], {"a": 10}, [4], 0),
    ([], {}, [], 0),
    (["OPEN a 1", "open A 1", "open a 2", "deposit A 1"], {"A": 2, "a": 2}, [1], 0),
    (["open a 1", "freeze a", "close a", "unfreeze a", "withdraw a 1", "close a", "unfreeze a"], {}, [3, 7], 0),
    (["open a 1", "deposit a ²", "deposit a ٣"], {"a": 1}, [2, 3], 0),
    (["open a 2000", "open b 5", "freeze b", "transfer a b 1500", "transfer b a 1"], {"a": 485, "b": 1505}, [5], 15),
    (["open a 5 extra", "withdraw", "open a 5", "close a now", "freeze", "transfer a a"], {"a": 5}, [1, 2, 4, 5, 6], 0),
]

VM_OK = [
    ("push 2; push 3; add; print", 100, [5]),
    ("push 10; push 3; sub; print", 100, [7]),
    ("push -7; push 2; div; print; push -7; push 2; mod; print", 100, [-4, 1]),
    ("push 3\\nlabel top\\ndup\\nprint\\npush 1\\nsub\\ndup\\njz end\\njmp top\\nlabel end", 100, [3, 2, 1]),
    ("call f; push 9; print; halt; label f; push 1; print; ret", 100, [1, 9]),
    ("push 1 # ignore ; push 2\\nprint", 100, [1]),
    ("", 100, []),
    ("push 1; print", 2, [1]),
    ("push 1; push 2; swap; print; print", 100, [1, 2]),
    ("push 5; jz x; push 7; print; label x", 100, [7]),
    ("push 0; jz x; push 7; print; label x; push 8; print", 100, [8]),
    ("push 1; print; halt; push 2; print", 100, [1]),
    ("\\n\\n  push   4 ;; print ;\\n", 100, [4]),
    ("push -0; print", 100, [0]),
    ("call a; halt; label a; call b; push 2; print; ret; label b; push 1; print; ret", 100, [1, 2]),
    ("push 6; push 7; mul; dup; print; pop; push 7; push -2; div; print", 100, [42, -4]),
    ("jmp end; push 1; print; label end", 100, []),
]
VM_ERR = [
    ("pop", 100), ("push 1; push 0; div", 100), ("push 1; push 0; mod", 100), ("jmp nowhere", 100), ("push 1; halt; jmp nowhere", 100),
    ("label a; label a", 100), ("bogus", 100), ("push", 100), ("push x", 100), ("push +1", 100), ("push 1.5", 100), ("pop 1", 100),
    ("ret", 100), ("push 1; add", 100), ("label a; jmp a", 100), ("push 1; print", 1), ("PUSH 1", 100), ("halt; call missing", 100),
    ("dup", 100), ("jz x; label x", 100), ("push 1 2", 100), ("label", 100), ("print", 100),
]


def q(s):
    return '"' + s.replace('"', '\\"') + '"'


def lst(xs):
    return "[" + ", ".join(q(x) for x in xs) + "]"


def dct(d):
    return "{" + ", ".join(f"{q(k)}: {v}" for k, v in d.items()) + "}"


def ledger_checks(cases, iris):
    out = []
    for lines, bal, rej, fees in cases:
        call = f"run_ledger({lst(lines)})" if lines or not iris else "run_ledger(no_lines)"
        want = f"Summary({dct(bal)}, {rej}, {fees})"
        out.append(("assert " if iris else "") + f"{call} == {want}")
    return out


def vm_checks(ok, err, iris):
    out = []
    for prog, steps, want in ok:
        if iris:
            out.append(f"assert run_vm({q(prog)}, {steps}) == Ok({want if want else 'no_output'})")
        else:
            out.append(f"run_vm({q(prog)}, {steps}) == {want}")
    for prog, steps in err:
        out.append(f"assert run_vm({q(prog)}, {steps}).is_err()" if iris else f"raises(lambda: run_vm({q(prog)}, {steps}))")
    return out


LARGE = [
    T("run_ledger", LEDGER_TEXT,
      "def run_ledger(lines: list[str]) -> Summary", "def run_ledger(lines: list[str]) -> Summary",
      [c[len("assert "):] for c in ledger_checks(LEDGER_CASES[:2], True)],
      ledger_checks(LEDGER_CASES[:2], False),
      ["no_lines: list[str] = []"] + ledger_checks(LEDGER_CASES[2:], True),
      ledger_checks(LEDGER_CASES[2:], False), tier="large"),
    T("run_vm", VM_TEXT,
      "def run_vm(program: str, max_steps: int) -> Result[list[int]]", "def run_vm(program: str, max_steps: int) -> list[int]",
      [c[len("assert "):] for c in vm_checks(VM_OK[:1] + VM_OK[3:4], VM_ERR[:1], True)],
      vm_checks(VM_OK[:1] + VM_OK[3:4], VM_ERR[:1], False),
      ["no_output: list[int] = []"] + vm_checks(VM_OK[1:3] + VM_OK[4:], VM_ERR[1:], True),
      vm_checks(VM_OK[1:3] + VM_OK[4:], VM_ERR[1:], False), tier="large"),
]
