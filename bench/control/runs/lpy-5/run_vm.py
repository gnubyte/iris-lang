def run_vm(program: str, max_steps: int) -> list[int]:
    binary_ops = {"add", "sub", "mul", "div", "mod"}
    no_operand = {"pop", "dup", "swap", "print", "halt", "ret"} | binary_ops
    label_ops = {"jmp", "jz", "call"}

    def is_int(text: str) -> bool:
        body = text[1:] if text.startswith("-") else text
        return body != "" and all(ch in "0123456789" for ch in body)

    # Parse: comments run to end of line, then instructions are split on ';'.
    instrs: list[list[str]] = []
    for raw_line in program.split("\n"):
        code = raw_line.split("#", 1)[0]
        for part in code.split(";"):
            words = [w for w in part.split(" ") if w != ""]
            if words:
                instrs.append(words)

    # Validate the whole program before running anything.
    labels: dict[str, int] = {}
    for index, words in enumerate(instrs):
        name = words[0]
        if name == "label":
            if len(words) != 2 or words[1] in labels:
                raise ValueError("bad label")
            labels[words[1]] = index
        elif name == "push":
            if len(words) != 2 or not is_int(words[1]):
                raise ValueError("bad push")
        elif name in no_operand:
            if len(words) != 1:
                raise ValueError("bad operand")
        elif name in label_ops:
            if len(words) != 2:
                raise ValueError("bad operand")
        else:
            raise ValueError("unknown instruction")
    for words in instrs:
        if words[0] in label_ops and words[1] not in labels:
            raise ValueError("undefined label")

    stack: list[int] = []
    output: list[int] = []
    return_stack: list[int] = []

    def pop() -> int:
        if not stack:
            raise ValueError("stack underflow")
        return stack.pop()

    pc = 0
    steps = 0
    while pc < len(instrs):
        if steps >= max_steps:
            raise ValueError("step limit exceeded")
        steps += 1
        words = instrs[pc]
        pc += 1
        name = words[0]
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
        elif name in binary_ops:
            b = pop()
            a = pop()
            if name == "add":
                result = a + b
            elif name == "sub":
                result = a - b
            elif name == "mul":
                result = a * b
            elif name == "div":
                if b == 0:
                    raise ValueError("division by zero")
                result = a // b
            else:
                if b == 0:
                    raise ValueError("division by zero")
                result = a % b
            stack.append(result)
        elif name == "print":
            output.append(pop())
        elif name == "label":
            pass
        elif name == "jmp":
            pc = labels[words[1]]
        elif name == "jz":
            if pop() == 0:
                pc = labels[words[1]]
        elif name == "call":
            return_stack.append(pc)
            pc = labels[words[1]]
        elif name == "ret":
            if not return_stack:
                raise ValueError("ret with no return address")
            pc = return_stack.pop()
        elif name == "halt":
            break
    return output
