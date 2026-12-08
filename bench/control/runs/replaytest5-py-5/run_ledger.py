def run_ledger(lines: list[str]) -> Summary:
    accounts: dict[str, list] = {}  # name -> [balance, frozen]
    rejected: list[int] = []
    fees = 0

    def parse_amount(text: str) -> int:
        if text == "" or any(ch not in "0123456789" for ch in text):
            raise ValueError("bad amount")
        value = int(text)
        if value <= 0:
            raise ValueError("bad amount")
        return value

    def get(name: str) -> list:
        if name not in accounts:
            raise ValueError("no such account")
        return accounts[name]

    def apply(words: list[str]) -> int:
        # All checks happen before any change, so a rejected command changes nothing.
        cmd = words[0]
        n = len(words)
        if cmd == "open":
            if n != 3:
                raise ValueError("wrong word count")
            name = words[1]
            amount = parse_amount(words[2])
            if name in accounts:
                raise ValueError("account exists")
            accounts[name] = [amount, False]
            return 0
        if cmd == "deposit":
            if n != 3:
                raise ValueError("wrong word count")
            acct = get(words[1])
            amount = parse_amount(words[2])
            acct[0] += amount
            return 0
        if cmd == "withdraw":
            if n != 3:
                raise ValueError("wrong word count")
            acct = get(words[1])
            amount = parse_amount(words[2])
            if acct[1]:
                raise ValueError("frozen")
            if acct[0] - amount < 0:
                raise ValueError("insufficient funds")
            acct[0] -= amount
            return 0
        if cmd == "transfer":
            if n != 4:
                raise ValueError("wrong word count")
            src = get(words[1])
            dst = get(words[2])
            amount = parse_amount(words[3])
            if words[1] == words[2]:
                raise ValueError("same account")
            if src[1]:
                raise ValueError("frozen")
            fee = amount // 100 if amount >= 1000 else 0
            if src[0] < amount + fee:
                raise ValueError("insufficient funds")
            src[0] -= amount + fee
            dst[0] += amount
            return fee
        if cmd == "freeze":
            if n != 2:
                raise ValueError("wrong word count")
            acct = get(words[1])
            if acct[1]:
                raise ValueError("already frozen")
            acct[1] = True
            return 0
        if cmd == "unfreeze":
            if n != 2:
                raise ValueError("wrong word count")
            acct = get(words[1])
            if not acct[1]:
                raise ValueError("not frozen")
            acct[1] = False
            return 0
        if cmd == "close":
            if n != 2:
                raise ValueError("wrong word count")
            name = words[1]
            acct = get(name)
            if acct[0] != 0 or acct[1]:
                raise ValueError("cannot close")
            del accounts[name]
            return 0
        raise ValueError("unknown command")

    for number, raw in enumerate(lines, start=1):
        words = [w for w in raw.split(" ") if w != ""]
        if not words:
            continue
        try:
            fees += apply(words)
        except ValueError:
            rejected.append(number)

    balances = {name: acct[0] for name, acct in accounts.items()}
    return Summary(balances, rejected, fees)
