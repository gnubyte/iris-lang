def _amount(text: str) -> int | None:
    if not text or any(c not in "0123456789" for c in text):
        return None
    value = int(text)
    return value if value > 0 else None


def _step(words: list[str], accounts: dict[str, int], frozen: set[str]) -> int | None:
    # Returns the fee taken (0 if none) when the command succeeds, or None when rejected.
    # Validation always happens before any change is made.
    cmd, args = words[0], words[1:]

    if cmd == "open":
        if len(args) != 2:
            return None
        name, text = args
        value = _amount(text)
        if value is None or name in accounts:
            return None
        accounts[name] = value
        return 0

    if cmd == "deposit":
        if len(args) != 2:
            return None
        name, text = args
        value = _amount(text)
        if value is None or name not in accounts:
            return None
        accounts[name] += value
        return 0

    if cmd == "withdraw":
        if len(args) != 2:
            return None
        name, text = args
        value = _amount(text)
        if value is None or name not in accounts or name in frozen:
            return None
        if accounts[name] < value:
            return None
        accounts[name] -= value
        return 0

    if cmd == "transfer":
        if len(args) != 3:
            return None
        src, dst, text = args
        value = _amount(text)
        if value is None or src not in accounts or dst not in accounts:
            return None
        if src == dst or src in frozen:
            return None
        fee = value // 100 if value >= 1000 else 0
        if accounts[src] < value + fee:
            return None
        accounts[src] -= value + fee
        accounts[dst] += value
        return fee

    if cmd == "freeze":
        if len(args) != 1:
            return None
        name = args[0]
        if name not in accounts or name in frozen:
            return None
        frozen.add(name)
        return 0

    if cmd == "unfreeze":
        if len(args) != 1:
            return None
        name = args[0]
        if name not in accounts or name not in frozen:
            return None
        frozen.discard(name)
        return 0

    if cmd == "close":
        if len(args) != 1:
            return None
        name = args[0]
        if name not in accounts or accounts[name] != 0 or name in frozen:
            return None
        del accounts[name]
        return 0

    return None


def run_ledger(lines: list[str]) -> Summary:
    accounts: dict[str, int] = {}
    frozen: set[str] = set()
    rejected: list[int] = []
    fees = 0
    for number, line in enumerate(lines, start=1):
        words = line.split()
        if not words:
            continue
        fee = _step(words, accounts, frozen)
        if fee is None:
            rejected.append(number)
        else:
            fees += fee
    return Summary(dict(accounts), rejected, fees)
