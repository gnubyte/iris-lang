# Reference answers for the large tier (used only to validate the hidden checks).

# ---- run_ledger
def run_ledger(lines: list[str]) -> Summary:
    bal: dict[str, int] = {}
    frozen: set[str] = set()
    rejected: list[int] = []
    fees = 0

    def amount(w: str):
        if w != "" and all(ch in "0123456789" for ch in w) and int(w) > 0:
            return int(w)
        return None

    for n, line in enumerate(lines, 1):
        w = [x for x in line.split(" ") if x != ""]
        if not w:
            continue
        ok = False
        cmd = w[0]
        if cmd == "open" and len(w) == 3:
            a = amount(w[2])
            if a is not None and w[1] not in bal:
                bal[w[1]] = a
                ok = True
        elif cmd == "deposit" and len(w) == 3:
            a = amount(w[2])
            if a is not None and w[1] in bal:
                bal[w[1]] += a
                ok = True
        elif cmd == "withdraw" and len(w) == 3:
            a = amount(w[2])
            if a is not None and w[1] in bal and w[1] not in frozen and bal[w[1]] >= a:
                bal[w[1]] -= a
                ok = True
        elif cmd == "transfer" and len(w) == 4:
            a = amount(w[3])
            f, t = w[1], w[2]
            if a is not None and f != t and f in bal and t in bal and f not in frozen:
                fee = a // 100 if a >= 1000 else 0
                if bal[f] >= a + fee:
                    bal[f] -= a + fee
                    bal[t] += a
                    fees += fee
                    ok = True
        elif cmd == "freeze" and len(w) == 2:
            if w[1] in bal and w[1] not in frozen:
                frozen.add(w[1])
                ok = True
        elif cmd == "unfreeze" and len(w) == 2:
            if w[1] in frozen:
                frozen.discard(w[1])
                ok = True
        elif cmd == "close" and len(w) == 2:
            if w[1] in bal and bal[w[1]] == 0 and w[1] not in frozen:
                del bal[w[1]]
                ok = True
        if not ok:
            rejected.append(n)
    return Summary(bal, rejected, fees)

# ---- run_vm
def run_vm(program: str, max_steps: int) -> list[int]:
    ins: list[list[str]] = []
    for line in program.split("\n"):
        for part in line.split("#")[0].split(";"):
            w = [x for x in part.split(" ") if x != ""]
            if w:
                ins.append(w)
    plain = ["pop", "dup", "swap", "add", "sub", "mul", "div", "mod", "print", "ret", "halt"]
    labels: dict[str, int] = {}
    for i, w in enumerate(ins):
        op = w[0]
        if op in plain:
            if len(w) != 1:
                raise ValueError("extra operand")
        elif op == "push":
            text = w[1] if len(w) == 2 else ""
            digits = text[1:] if text.startswith("-") else text
            if digits == "" or any(ch not in "0123456789" for ch in digits):
                raise ValueError("bad number")
        elif op in ("label", "jmp", "jz", "call"):
            if len(w) != 2:
                raise ValueError("bad operand")
            if op == "label":
                if w[1] in labels:
                    raise ValueError("duplicate label")
                labels[w[1]] = i
        else:
            raise ValueError("unknown instruction")
    for w in ins:
        if w[0] in ("jmp", "jz", "call") and w[1] not in labels:
            raise ValueError("unknown label")
    stack: list[int] = []
    calls: list[int] = []
    out: list[int] = []
    pc = 0
    steps = 0
    while pc < len(ins):
        steps += 1
        if steps > max_steps:
            raise ValueError("step limit")
        w = ins[pc]
        op = w[0]
        pc += 1
        if op == "push":
            stack.append(int(w[1]))
        elif op == "label":
            pass
        elif op == "jmp":
            pc = labels[w[1]]
        elif op == "call":
            calls.append(pc)
            pc = labels[w[1]]
        elif op == "ret":
            if not calls:
                raise ValueError("ret without call")
            pc = calls.pop()
        elif op == "halt":
            break
        elif op == "dup":
            if not stack:
                raise ValueError("stack underflow")
            stack.append(stack[-1])
        elif op in ("pop", "print", "jz"):
            if not stack:
                raise ValueError("stack underflow")
            v = stack.pop()
            if op == "print":
                out.append(v)
            elif op == "jz" and v == 0:
                pc = labels[w[1]]
        else:
            if len(stack) < 2:
                raise ValueError("stack underflow")
            b = stack.pop()
            a = stack.pop()
            if op == "swap":
                stack.append(b)
                stack.append(a)
            elif op == "add":
                stack.append(a + b)
            elif op == "sub":
                stack.append(a - b)
            elif op == "mul":
                stack.append(a * b)
            else:
                if b == 0:
                    raise ValueError("division by zero")
                stack.append(a // b if op == "div" else a % b)
    return out
