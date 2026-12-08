def _ledger_amount(text: str) -> int | None:
    if not text or any(c not in "0123456789" for c in text):
        return None
    value = int(text)
    if value <= 0:
        return None
    return value


def _ledger_apply(words: list[str], balances: dict[str, int], frozen: set[str]) -> tuple[bool, int]:
    cmd = words[0]
    args = words[1:]
    if cmd == "open" and len(args) == 2:
        name = args[0]
        amount = _ledger_amount(args[1])
        if amount is None or name in balances:
            return False, 0
        balances[name] = amount
        return True, 0
    if cmd == "deposit" and len(args) == 2:
        name = args[0]
        amount = _ledger_amount(args[1])
        if amount is None or name not in balances:
            return False, 0
        balances[name] += amount
        return True, 0
    if cmd == "withdraw" and len(args) == 2:
        name = args[0]
        amount = _ledger_amount(args[1])
        if amount is None or name not in balances or name in frozen:
            return False, 0
        if balances[name] - amount < 0:
            return False, 0
        balances[name] -= amount
        return True, 0
    if cmd == "transfer" and len(args) == 3:
        source, target = args[0], args[1]
        amount = _ledger_amount(args[2])
        if amount is None or source == target:
            return False, 0
        if source not in balances or target not in balances or source in frozen:
            return False, 0
        fee = amount // 100 if amount >= 1000 else 0
        if balances[source] < amount + fee:
            return False, 0
        balances[source] -= amount + fee
        balances[target] += amount
        return True, fee
    if cmd == "freeze" and len(args) == 1:
        name = args[0]
        if name not in balances or name in frozen:
            return False, 0
        frozen.add(name)
        return True, 0
    if cmd == "unfreeze" and len(args) == 1:
        name = args[0]
        if name not in balances or name not in frozen:
            return False, 0
        frozen.discard(name)
        return True, 0
    if cmd == "close" and len(args) == 1:
        name = args[0]
        if name not in balances or name in frozen or balances[name] != 0:
            return False, 0
        del balances[name]
        return True, 0
    return False, 0


def run_ledger(lines: list[str]) -> Summary:
    balances: dict[str, int] = {}
    frozen: set[str] = set()
    rejected: list[int] = []
    fees = 0
    for number, line in enumerate(lines, start=1):
        words = [w for w in line.split(" ") if w]
        if not words:
            continue
        accepted, fee = _ledger_apply(words, balances, frozen)
        if accepted:
            fees += fee
        else:
            rejected.append(number)
    return Summary(dict(balances), rejected, fees)
