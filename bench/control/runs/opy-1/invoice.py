import hashlib
import json
import math
import os
import re
import sys
import urllib.request

TASK = "invoice"
CACHE_FILE = TASK + ".cache.json"
MAX_TRIES = 3


def cache_key(*parts):
    h = hashlib.sha256()
    for part in (TASK,) + parts:
        h.update(part.encode("utf-8"))
        h.update(b"\0")
    return h.hexdigest()


def load_cache():
    try:
        with open(CACHE_FILE, encoding="utf-8") as f:
            data = json.load(f)
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def save_cache(cache):
    try:
        with open(CACHE_FILE, "w", encoding="utf-8") as f:
            json.dump(cache, f, ensure_ascii=False, indent=1)
    except OSError:
        pass


def ask(messages):
    base = os.environ["OPENAI_BASE_URL"].rstrip("/")
    body = json.dumps({"model": os.environ["MODEL"], "messages": messages}).encode("utf-8")
    req = urllib.request.Request(
        base + "/chat/completions",
        data=body,
        method="POST",
        headers={
            "Authorization": "Bearer " + os.environ["OPENAI_API_KEY"],
            "Content-Type": "application/json",
        },
    )
    with urllib.request.urlopen(req, timeout=180) as resp:
        payload = json.loads(resp.read().decode("utf-8"))
    return payload["choices"][0]["message"]["content"]


def parse_reply(text):
    if not isinstance(text, str):
        raise ValueError("the reply contains no text")
    text = text.strip()
    fence = re.search(r"```(?:json)?\s*(.*?)```", text, re.S)
    if fence:
        text = fence.group(1).strip()
    start, end = text.find("{"), text.rfind("}")
    if start == -1 or end < start:
        raise ValueError("the reply contains no JSON object")
    obj = json.loads(text[start:end + 1])
    if not isinstance(obj, dict):
        raise ValueError("the reply is not a JSON object")
    return obj


def build_prompt(invoice, total_text):
    return (
        "Read the invoice below. Find who is billed and the total amount due. "
        "The accounting system expects the total to be " + total_text + ".\n"
        "Reply with only one JSON object and no other text, with exactly these keys:\n"
        '- "name": the name of the party being billed, a non-empty string.\n'
        '- "email": the billed party\'s email address, a string containing exactly one "@".\n'
        '- "amount": the total amount as a JSON number (not a string), equal to ' + total_text + ".\n\n"
        "INVOICE:\n" + invoice
    )


def check(obj, total, total_text):
    name = obj.get("name")
    if not isinstance(name, str) or not name.strip():
        raise ValueError('"name" must be a non-empty string')
    email = obj.get("email")
    if not isinstance(email, str) or email.count("@") != 1:
        raise ValueError('"email" must contain exactly one "@"')
    amount = obj.get("amount")
    if isinstance(amount, bool) or not isinstance(amount, (int, float)):
        raise ValueError('"amount" must be a JSON number')
    if not abs(amount - total) < 0.005:
        raise ValueError('"amount" is %s but must equal %s' % (amount, total_text))
    return {"name": name.strip(), "email": email.strip(), "amount": amount}


def main():
    if len(sys.argv) != 3:
        print("usage: python invoice.py <input-file> <total>", file=sys.stderr)
        return 2
    total_text = sys.argv[2]
    try:
        total = float(total_text)
    except ValueError:
        print("unmet: the total argument is not a decimal number")
        return 1
    if not math.isfinite(total):
        print("unmet: the total argument is not a finite decimal number")
        return 1
    with open(sys.argv[1], encoding="utf-8") as f:
        text = f.read()
    key = cache_key(text, total_text)
    cache = load_cache()
    if key in cache:
        print(json.dumps(cache[key]))
        return 0
    messages = [{"role": "user", "content": build_prompt(text, total_text)}]
    problem = "no answer was received"
    for _ in range(MAX_TRIES):
        try:
            reply = ask(messages)
        except Exception as exc:
            problem = "the request failed (%s)" % exc
            continue
        messages.append({"role": "assistant", "content": reply})
        try:
            answer = check(parse_reply(reply), total, total_text)
        except ValueError as exc:
            problem = str(exc)
            messages.append({
                "role": "user",
                "content": "Your reply was rejected: " + problem
                + ". Reply again with only the corrected JSON object, with exactly the same keys.",
            })
            continue
        cache[key] = answer
        save_cache(cache)
        print(json.dumps(answer))
        return 0
    print("unmet: " + problem)
    return 1


if __name__ == "__main__":
    sys.exit(main())
