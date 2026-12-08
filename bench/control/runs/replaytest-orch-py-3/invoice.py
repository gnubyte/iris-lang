import hashlib
import json
import os
import sys
import urllib.request

CACHE_FILE = "invoice_cache.json"
MAX_TRIES = 3
TOLERANCE = 0.005


def load_cache():
    try:
        with open(CACHE_FILE, "r", encoding="utf-8") as f:
            data = json.load(f)
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def save_cache(cache):
    with open(CACHE_FILE, "w", encoding="utf-8") as f:
        json.dump(cache, f, indent=2, sort_keys=True)


def env_ok():
    return all(os.environ.get(k) for k in ("OPENAI_BASE_URL", "OPENAI_API_KEY", "MODEL"))


def call_model(messages):
    base = os.environ["OPENAI_BASE_URL"].rstrip("/")
    api_key = os.environ["OPENAI_API_KEY"]
    model = os.environ["MODEL"]
    body = json.dumps({"model": model, "messages": messages}).encode("utf-8")
    req = urllib.request.Request(
        base + "/chat/completions",
        data=body,
        method="POST",
        headers={
            "Authorization": "Bearer " + api_key,
            "Content-Type": "application/json",
            "User-Agent": "invoice-client",
        },
    )
    with urllib.request.urlopen(req, timeout=300) as resp:
        payload = json.loads(resp.read().decode("utf-8"))
    return payload["choices"][0]["message"]["content"]


def parse_json(reply):
    if not isinstance(reply, str):
        raise ValueError("no text in reply")
    text = reply.strip()
    if text.startswith("```"):
        lines = text.splitlines()[1:]
        if lines and lines[-1].strip() == "```":
            lines = lines[:-1]
        text = "\n".join(lines)
    return json.loads(text)


def make_prompt(total_text, invoice):
    return (
        "Below is the text of an invoice. Find the name of the party being billed, "
        "their email address, and the total amount. The accounting system expects the total to be "
        + total_text + ". "
        "Reply with only one JSON object with exactly these keys: \"name\" (a non-empty string), "
        "\"email\" (a string containing exactly one @ sign), and \"amount\" (a JSON number equal to "
        + total_text + "). Do not add any other text.\n\nInvoice:\n" + invoice
    )


def check(reply, total):
    try:
        obj = parse_json(reply)
    except ValueError:
        return None, "it is not valid JSON"
    if not isinstance(obj, dict):
        return None, "it is not a JSON object"
    for k in ("name", "email", "amount"):
        if k not in obj:
            return None, "it lacks the key " + k
    name = obj["name"]
    email = obj["email"]
    amount = obj["amount"]
    if not isinstance(name, str) or not name.strip():
        return None, "name is empty"
    if not isinstance(email, str) or email.count("@") != 1:
        return None, "email must contain exactly one @ sign"
    if isinstance(amount, bool) or not isinstance(amount, (int, float)):
        return None, "amount must be a JSON number"
    if not abs(float(amount) - total) < TOLERANCE:
        return None, "amount is " + repr(amount) + " but must equal " + repr(total)
    return {"name": name, "email": email, "amount": amount}, None


def main():
    if len(sys.argv) != 3:
        print("usage: python invoice.py <input-file> <total>", file=sys.stderr)
        return 2
    total_text = sys.argv[2]
    try:
        total = float(total_text)
    except ValueError:
        print("error: total must be a decimal number", file=sys.stderr)
        return 2
    with open(sys.argv[1], "rb") as f:
        raw = f.read()
    invoice = raw.decode("utf-8")
    key = hashlib.sha256(raw + b"\x00" + total_text.encode("utf-8")).hexdigest()
    cache = load_cache()
    if key in cache:
        print(json.dumps(cache[key]))
        return 0
    if not env_ok():
        print("error: OPENAI_BASE_URL, OPENAI_API_KEY and MODEL must be set", file=sys.stderr)
        return 2

    messages = [{"role": "user", "content": make_prompt(total_text, invoice)}]
    problem = "no attempt was made"
    for attempt in range(MAX_TRIES):
        if attempt > 0:
            messages.append({
                "role": "user",
                "content": "Your previous reply was rejected because " + problem
                + ". Reply again with only the corrected JSON object.",
            })
        try:
            reply = call_model(messages)
        except Exception as exc:
            problem = "the request failed (" + str(exc) + ")"
            continue
        messages.append({"role": "assistant", "content": reply if isinstance(reply, str) else ""})
        answer, problem = check(reply, total)
        if problem is None:
            cache[key] = answer
            save_cache(cache)
            print(json.dumps(answer))
            return 0
    print("unmet: " + problem)
    return 1


if __name__ == "__main__":
    sys.exit(main())
