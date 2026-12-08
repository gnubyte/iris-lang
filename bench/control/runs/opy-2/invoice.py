import hashlib
import json
import os
import sys
import urllib.request

TASK = "invoice"
CACHE_FILE = TASK + ".cache.json"


def load_cache():
    try:
        with open(CACHE_FILE, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def save_cache(cache):
    with open(CACHE_FILE, "w", encoding="utf-8") as f:
        json.dump(cache, f)


def ask(messages):
    body = json.dumps({"model": os.environ["MODEL"], "messages": messages}).encode("utf-8")
    req = urllib.request.Request(
        os.environ["OPENAI_BASE_URL"].rstrip("/") + "/chat/completions",
        data=body,
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + os.environ["OPENAI_API_KEY"],
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=300) as resp:
        data = json.load(resp)
    return data["choices"][0]["message"]["content"]


def parse(reply):
    start = reply.find("{")
    end = reply.rfind("}")
    if start < 0 or end < start:
        raise ValueError("no JSON object in reply")
    obj = json.loads(reply[start:end + 1])
    if not isinstance(obj, dict):
        raise ValueError("reply is not a JSON object")
    return obj


def solve(prompt, cache_src, check, build):
    key = hashlib.sha256((TASK + "\n" + cache_src).encode("utf-8")).hexdigest()
    cache = load_cache()
    if key in cache:
        return cache[key], None
    messages = [{"role": "user", "content": prompt}]
    problems = []
    for attempt in range(3):
        if attempt > 0:
            messages.append({"role": "user", "content": "Your previous answer was rejected: " + "; ".join(problems) + ". Reply again with only a JSON object in the required format, fixing these problems."})
        try:
            reply = ask(messages)
        except Exception as e:
            return None, "model request failed: " + str(e)
        messages.append({"role": "assistant", "content": reply})
        try:
            obj = parse(reply)
        except Exception as e:
            problems = ["reply is not a valid JSON object (" + str(e) + ")"]
            continue
        problems = check(obj)
        if not problems:
            answer = build(obj)
            cache[key] = answer
            save_cache(cache)
            return answer, None
    return None, "; ".join(problems)


def make_check(total):
    def check(obj):
        problems = []
        name = obj.get("name")
        if not isinstance(name, str) or not name.strip():
            problems.append("name must be a non-empty string")
        email = obj.get("email")
        if not isinstance(email, str) or email.count("@") != 1:
            problems.append("email must contain exactly one @")
        amount = obj.get("amount")
        if not isinstance(amount, (int, float)) or isinstance(amount, bool):
            problems.append("amount must be a JSON number")
        elif abs(amount - total) >= 0.005:
            problems.append("amount is " + str(amount) + " but it must equal " + str(total))
        return problems
    return check


def build(obj):
    return {"name": obj["name"], "email": obj["email"], "amount": obj["amount"]}


def main():
    if len(sys.argv) < 3:
        print("unmet: usage: python invoice.py <input-file> <total>")
        return 1
    try:
        total = float(sys.argv[2])
    except ValueError:
        print("unmet: total is not a decimal number")
        return 1
    with open(sys.argv[1], encoding="utf-8") as f:
        text = f.read()
    prompt = (
        "Read the invoice text below. Extract who is billed and how much. "
        "Reply with only a JSON object with exactly these keys: "
        "\"name\" (the name of the party billed, a non-empty string), "
        "\"email\" (their email address, a string containing exactly one @), and "
        "\"amount\" (a JSON number, without a currency sign). "
        "The amount must be " + sys.argv[2] + ".\n\n"
        "Invoice:\n" + text
    )
    answer, err = solve(prompt, text + "\n" + sys.argv[2], make_check(total), build)
    if err is not None:
        print("unmet: " + err)
        return 1
    print(json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main())
