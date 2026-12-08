_VM_NO_ARG = {"pop", "dup", "swap", "add", "sub", "mul", "div", "mod", "print", "ret", "halt"}
_VM_LABEL_ARG = {"jmp", "jz", "call"}


def _vm_parse(program: str) -> list[list[str]]:
    instructions: list[list[str]] = []
    for physical in program.split("\n"):
        code = physical.split("#", 1)[0]
        for part in code.split(";"):
            words = [w for w in part.split(" ") if w]
            if words:
                instructions.append(words)
    return instructions


def _vm_int(text: str) -> int | None:
    digits = text[1:] if text.startswith("-") else text
    if not digits or any(c not in "0123456789" for c in digits):
        return None
    return int(text)


def _vm_validate(instructions: list[list[str]]) -> None:
    labels: set[str] = set()
    targets: list[str] = []
    for words in instructions:
        name = words[0]
        args = words[1:]
        if name == "push":
            if len(args) != 1 or _vm_int(args[0]) is None:
                raise ValueError("bad push operand")
        elif name in _VM_NO_ARG:
            if args:
                raise ValueError("unexpected operand")
        elif name == "label":
            if len(args) != 1 or args[0] in labels:
                raise ValueError("bad or duplicate label")
            labels.add(args[0])
        elif name in _VM_LABEL_ARG:
            if len(args) != 1:
                raise ValueError("bad label operand")
            targets.append(args[0])
        else:
            raise ValueError("unknown instruction")
    for target in targets:
        if target not in labels:
            raise ValueError("undefined label")


def run_vm(program: str, max_steps: int) -> list[int]:
    instructions = _vm_parse(program)
    _vm_validate(instructions)
    positions: dict[str, int] = {}
    for index, words in enumerate(instructions):
        if words[0] == "label":
            positions[words[1]] = index

    stack: list[int] = []
    output: list[int] = []
    returns: list[int] = []

    def pop() -> int:
        if not stack:
            raise ValueError("stack underflow")
        return stack.pop()

    pc = 0
    steps = 0
    while pc < len(instructions):
        steps += 1
        if steps > max_steps:
            raise ValueError("step limit exceeded")
        words = instructions[pc]
        name = words[0]
        nxt = pc + 1
        if name == "push":
            stack.append(int(words[1]))
        elif name == "pop":
            pop()
        elif name == "dup":
            value = pop()
            stack.append(value)
            stack.append(value)
        elif name == "swap":
            b = pop()
            a = pop()
            stack.append(b)
            stack.append(a)
        elif name in ("add", "sub", "mul", "div", "mod"):
            b = pop()
            a = pop()
            if name == "add":
                stack.append(a + b)
            elif name == "sub":
                stack.append(a - b)
            elif name == "mul":
                stack.append(a * b)
            else:
                if b == 0:
                    raise ValueError("division by zero")
                if name == "div":
                    stack.append(a // b)
                else:
                    stack.append(a % b)
        elif name == "print":
            output.append(pop())
        elif name == "label":
            pass
        elif name == "jmp":
            nxt = positions[words[1]]
        elif name == "jz":
            if pop() == 0:
                nxt = positions[words[1]]
        elif name == "call":
            returns.append(pc + 1)
            nxt = positions[words[1]]
        elif name == "ret":
            if not returns:
                raise ValueError("ret with nothing to return to")
            nxt = returns.pop()
        elif name == "halt":
            break
        pc = nxt
    return output
