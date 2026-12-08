def _vm_int(text: str) -> int | None:
    body = text[1:] if text.startswith("-") else text
    if not body or any(c not in "0123456789" for c in body):
        return None
    return int(text)


def _vm_need(stack: list[int], count: int) -> None:
    if len(stack) < count:
        raise ValueError("stack underflow")


def run_vm(program: str, max_steps: int) -> list[int]:
    no_operand = {"pop", "dup", "swap", "add", "sub", "mul", "div", "mod", "print", "ret", "halt"}
    one_operand = {"label", "jmp", "jz", "call"}

    instructions: list[list[str]] = []
    for line in program.split("\n"):
        line = line.split("#", 1)[0]
        for part in line.split(";"):
            words = part.split()
            if words:
                instructions.append(words)

    labels: dict[str, int] = {}
    for index, words in enumerate(instructions):
        name = words[0]
        if name == "push":
            if len(words) != 2 or _vm_int(words[1]) is None:
                raise ValueError("malformed push")
        elif name in no_operand:
            if len(words) != 1:
                raise ValueError("unexpected operand")
        elif name in one_operand:
            if len(words) != 2:
                raise ValueError("missing or extra operand")
            if name == "label":
                if words[1] in labels:
                    raise ValueError("duplicate label")
                labels[words[1]] = index
        else:
            raise ValueError("unknown instruction")

    for words in instructions:
        if words[0] in ("jmp", "jz", "call") and words[1] not in labels:
            raise ValueError("undefined label")

    stack: list[int] = []
    output: list[int] = []
    returns: list[int] = []
    pc = 0
    steps = 0
    count = len(instructions)

    while pc < count:
        if steps >= max_steps:
            raise ValueError("step limit exceeded")
        steps += 1
        words = instructions[pc]
        pc += 1
        name = words[0]
        if name == "push":
            stack.append(int(words[1]))
        elif name == "pop":
            _vm_need(stack, 1)
            stack.pop()
        elif name == "dup":
            _vm_need(stack, 1)
            stack.append(stack[-1])
        elif name == "swap":
            _vm_need(stack, 2)
            stack[-1], stack[-2] = stack[-2], stack[-1]
        elif name in ("add", "sub", "mul", "div", "mod"):
            _vm_need(stack, 2)
            b = stack.pop()
            a = stack.pop()
            if name == "add":
                stack.append(a + b)
            elif name == "sub":
                stack.append(a - b)
            elif name == "mul":
                stack.append(a * b)
            elif name == "div":
                if b == 0:
                    raise ValueError("division by zero")
                stack.append(a // b)
            else:
                if b == 0:
                    raise ValueError("division by zero")
                stack.append(a % b)
        elif name == "print":
            _vm_need(stack, 1)
            output.append(stack.pop())
        elif name == "label":
            pass
        elif name == "jmp":
            pc = labels[words[1]]
        elif name == "jz":
            _vm_need(stack, 1)
            value = stack.pop()
            if value == 0:
                pc = labels[words[1]]
        elif name == "call":
            returns.append(pc)
            pc = labels[words[1]]
        elif name == "ret":
            if not returns:
                raise ValueError("ret with no return address")
            pc = returns.pop()
        elif name == "halt":
            break
    return output
