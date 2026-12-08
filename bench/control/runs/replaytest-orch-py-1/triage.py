import hashlib
import json
import os
import re
import sys
import urllib.request

TASK = "triage"
CACHE_FILE = TASK + ".cache.json"
MAX_TRIES = 3
LABELS = ("billing", "bug", "feature", "other")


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


def build_prompt(message):
    return (
        "Classify the customer support message below with exactly one label: "
        "billing (charges, invoices, refunds, payments), bug (something is broken or behaves wrongly), "
        "feature (a request for new functionality), or other. "
        "Also give your confidence in the label as a number from 0 to 1.\n"
        "Reply with only one JSON object and no other text, with exactly these keys:\n"
        '- "label": one of billing, bug, feature, other.\n'
        '- "confidence": a JSON number between 0 and 1 inclusive.\n\n'
        "MESSAGE:\n" + message
    )


def check(obj):
    label = obj.get("label")
    if not isinstance(label, str) or label not in LABELS:
        raise ValueError('"label" must be one of billing, bug, feature, other')
    conf = obj.get("confidence")
    if isinstance(conf, bool) or not isinstance(conf, (int, float)):
        raise ValueError('"confidence" must be a JSON number')
    if not (0 <= conf <= 1):
        raise ValueError('"confidence" must be between 0 and 1 inclusive')
    return {"label": label, "confidence": conf}


def main():
    if len(sys.argv) != 2:
        print("usage: python triage.py <input-file>", file=sys.stderr)
        return 2
    with open(sys.argv[1], encoding="utf-8") as f:
        text = f.read()
    key = cache_key(text)
    cache = load_cache()
    if key in cache:
        print(json.dumps(cache[key]))
        return 0
    messages = [{"role": "user", "content": build_prompt(text)}]
    problem = "no answer was received"
    for _ in range(MAX_TRIES):
        try:
            reply = ask(messages)
        except Exception as exc:
            problem = "the request failed (%s)" % exc
            continue
        messages.append({"role": "assistant", "content": reply})
        try:
            answer = check(parse_reply(reply))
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
