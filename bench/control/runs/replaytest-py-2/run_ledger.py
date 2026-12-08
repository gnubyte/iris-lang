def run_ledger(lines: list[str]) -> Summary:
    def amount_of(text: str) -> int | None:
        if not text or any(ch not in "0123456789" for ch in text):
            return None
        value = int(text)
        return value if value > 0 else None

    balances: dict[str, int] = {}
    frozen: set[str] = set()
    rejected: list[int] = []
    fees = 0

    for number, line in enumerate(lines, start=1):
        words = [word for word in line.split(" ") if word]
        if not words:
            continue
        command = words[0]
        args = words[1:]
        ok = False

        if command == "open" and len(args) == 2:
            amount = amount_of(args[1])
            if amount is not None and args[0] not in balances:
                balances[args[0]] = amount
                ok = True

        elif command == "deposit" and len(args) == 2:
            amount = amount_of(args[1])
            if amount is not None and args[0] in balances:
                balances[args[0]] += amount
                ok = True

        elif command == "withdraw" and len(args) == 2:
            amount = amount_of(args[1])
            name = args[0]
            if (
                amount is not None
                and name in balances
                and name not in frozen
                and balances[name] >= amount
            ):
                balances[name] -= amount
                ok = True

        elif command == "transfer" and len(args) == 3:
            source, target = args[0], args[1]
            amount = amount_of(args[2])
            if (
                amount is not None
                and source != target
                and source in balances
                and target in balances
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
