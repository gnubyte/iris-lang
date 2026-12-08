def _ledger_amount(text: str) -> int | None:
    if not text or any(c not in "0123456789" for c in text):
        return None
    value = int(text)
    if value <= 0:
        return None
    return value


def run_ledger(lines: list[str]) -> Summary:
    balances: dict[str, int] = {}
    frozen: set[str] = set()
    rejected: list[int] = []
    fees = 0
    for number, line in enumerate(lines, start=1):
        words = line.split()
        if not words:
            continue
        command = words[0]
        args = words[1:]
        ok = False
        if command == "open" and len(args) == 2:
            name, amount_text = args
            amount = _ledger_amount(amount_text)
            if amount is not None and name not in balances:
                balances[name] = amount
                ok = True
        elif command == "deposit" and len(args) == 2:
            name, amount_text = args
            amount = _ledger_amount(amount_text)
            if amount is not None and name in balances:
                balances[name] += amount
                ok = True
        elif command == "withdraw" and len(args) == 2:
            name, amount_text = args
            amount = _ledger_amount(amount_text)
            if (
                amount is not None
                and name in balances
                and name not in frozen
                and balances[name] >= amount
            ):
                balances[name] -= amount
                ok = True
        elif command == "transfer" and len(args) == 3:
            source, target, amount_text = args
            amount = _ledger_amount(amount_text)
            if (
                amount is not None
                and source in balances
                and target in balances
                and source != target
                and source not in frozen
            ):
                fee = amount // 100 if amount >= 1000 else 0
                if balances[source] >= amount + fee:
                    balances[source] -= amount + fee
                    balances[target] += amount
                    fees += fee
                    ok = True
        elif command == "freeze" and len(args) == 1:
            name = args[0]
            if name in balances and name not in frozen:
                frozen.add(name)
                ok = True
        elif command == "unfreeze" and len(args) == 1:
            name = args[0]
            if name in frozen:
                frozen.discard(name)
                ok = True
        elif command == "close" and len(args) == 1:
            name = args[0]
            if name in balances and balances[name] == 0 and name not in frozen:
                del balances[name]
                ok = True
        if not ok:
            rejected.append(number)
    return Summary(dict(balances), rejected, fees)
