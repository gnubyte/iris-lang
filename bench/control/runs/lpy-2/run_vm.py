def run_vm(program: str, max_steps: int) -> list[int]:
    def is_int(text: str) -> bool:
        body = text[1:] if text.startswith("-") else text
        return body != "" and all(ch in "0123456789" for ch in body)

    def need(stack: list[int], count: int) -> None:
        if len(stack) < count:
            raise ValueError("stack underflow")

    no_operand = {"pop", "dup", "swap", "add", "sub", "mul", "div", "mod",
                  "print", "ret", "halt"}
    one_label = {"label", "jmp", "jz", "call"}

    # Parse and validate the whole program before running anything.
    instructions: list[tuple[str, str | None]] = []
    for line in program.split("\n"):
        code = line.split("#", 1)[0]
        for part in code.split(";"):
            words = part.split()
            if not words:
                continue
            name = words[0]
            operands = words[1:]
            if name == "push":
                if len(operands) != 1 or not is_int(operands[0]):
                    raise ValueError("bad push")
                instructions.append((name, operands[0]))
            elif name in no_operand:
                if operands:
                    raise ValueError("unexpected operand")
                instructions.append((name, None))
            elif name in one_label:
                if len(operands) != 1:
                    raise ValueError("bad label operand")
                instructions.append((name, operands[0]))
            else:
                raise ValueError("unknown instruction")

    labels: dict[str, int] = {}
    for index, (name, arg) in enumerate(instructions):
        if name == "label":
            if arg in labels:
                raise ValueError("duplicate label")
            labels[arg] = index  # type: ignore[index]
    for name, arg in instructions:
        if name in ("jmp", "jz", "call") and arg not in labels:
            raise ValueError("undefined label")

    # Run the program.
    stack: list[int] = []
    output: list[int] = []
    returns: list[int] = []
    pc = 0
    steps = 0
    count = len(instructions)
    while pc < count:
        if steps >= max_steps:
            raise ValueError("too many steps")
        steps += 1
        name, arg = instructions[pc]
        pc += 1

        if name == "push":
            stack.append(int(arg))  # type: ignore[arg-type]
        elif name == "pop":
            need(stack, 1)
            stack.pop()
        elif name == "dup":
            need(stack, 1)
            stack.append(stack[-1])
        elif name == "swap":
            need(stack, 2)
            stack[-1], stack[-2] = stack[-2], stack[-1]
        elif name in ("add", "sub", "mul", "div", "mod"):
            need(stack, 2)
            b = stack.pop()
            a = stack.pop()
            if name == "add":
                stack.append(a + b)
            elif name == "sub":
                stack.append(a - b)
            elif name == "mul":
                stack.append(a * b)
            else:
                if b == 0:
                    raise ValueError("division by zero")
                stack.append(a // b if name == "div" else a % b)
        elif name == "print":
            need(stack, 1)
            output.append(stack.pop())
        elif name == "label":
            pass
        elif name == "jmp":
            pc = labels[arg]  # type: ignore[index]
        elif name == "jz":
            need(stack, 1)
            if stack.pop() == 0:
                pc = labels[arg]  # type: ignore[index]
        elif name == "call":
            returns.append(pc)
            pc = labels[arg]  # type: ignore[index]
        elif name == "ret":
            if not returns:
                raise ValueError("ret with nothing to return to")
            pc = returns.pop()
        elif name == "halt":
            break

    return output
