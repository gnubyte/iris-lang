import re

_NUMBER = re.compile(r"-?[0-9]+")
_NO_OPERAND = {"pop", "dup", "swap", "add", "sub", "mul", "div", "mod", "print", "ret", "halt"}
_LABEL_OPERAND = {"label", "jmp", "jz", "call"}


def _parse(program: str) -> list[tuple[str, str | None]]:
    result: list[tuple[str, str | None]] = []
    for raw in program.split("\n"):
        code = raw.split("#", 1)[0]
        for segment in code.split(";"):
            words = segment.split()
            if not words:
                continue
            op, operands = words[0], words[1:]
            if op in _NO_OPERAND:
                if operands:
                    raise ValueError(f"unexpected operand for {op}")
                result.append((op, None))
            elif op == "push":
                if len(operands) != 1 or not _NUMBER.fullmatch(operands[0]):
                    raise ValueError("malformed push")
                result.append((op, operands[0]))
            elif op in _LABEL_OPERAND:
                if len(operands) != 1:
                    raise ValueError(f"malformed {op}")
                result.append((op, operands[0]))
            else:
                raise ValueError(f"unknown instruction {op}")
    return result


def _pop(stack: list[int]) -> int:
    if not stack:
        raise ValueError("stack underflow")
    return stack.pop()


def run_vm(program: str, max_steps: int) -> list[int]:
    instrs = _parse(program)

    labels: dict[str, int] = {}
    for index, (op, arg) in enumerate(instrs):
        if op == "label":
            if arg in labels:
                raise ValueError(f"duplicate label {arg}")
            labels[arg] = index
    for op, arg in instrs:
        if op in ("jmp", "jz", "call") and arg not in labels:
            raise ValueError(f"undefined label {arg}")

    stack: list[int] = []
    out: list[int] = []
    returns: list[int] = []
    pc = 0
    steps = 0
    while pc < len(instrs):
        if steps >= max_steps:
            raise ValueError("step limit exceeded")
        steps += 1
        op, arg = instrs[pc]
        pc += 1

        if op == "push":
            stack.append(int(arg))
        elif op == "pop":
            _pop(stack)
        elif op == "dup":
            value = _pop(stack)
            stack.append(value)
            stack.append(value)
        elif op == "swap":
            b = _pop(stack)
            a = _pop(stack)
            stack.append(b)
            stack.append(a)
        elif op in ("add", "sub", "mul", "div", "mod"):
            b = _pop(stack)
            a = _pop(stack)
            if op == "add":
                result = a + b
            elif op == "sub":
                result = a - b
            elif op == "mul":
                result = a * b
            elif op == "div":
                if b == 0:
                    raise ValueError("division by zero")
                result = a // b
            else:
                if b == 0:
                    raise ValueError("division by zero")
                result = a % b
            stack.append(result)
        elif op == "print":
            out.append(_pop(stack))
        elif op == "label":
            pass
        elif op == "jmp":
            pc = labels[arg]
        elif op == "jz":
            if _pop(stack) == 0:
                pc = labels[arg]
        elif op == "call":
            returns.append(pc)
            pc = labels[arg]
        elif op == "ret":
            if not returns:
                raise ValueError("ret with no return address")
            pc = returns.pop()
        elif op == "halt":
            break

    return out
