import hashlib
import json
import os
import sys
import urllib.request

CACHE_FILE = "triage_cache.json"
MAX_TRIES = 3
LABELS = ("billing", "bug", "feature", "other")

PROMPT = (
    "Classify the customer support message below into exactly one label: "
    "\"billing\" (payments, invoices, refunds, charges), "
    "\"bug\" (something is broken or behaves wrongly), "
    "\"feature\" (a request for new functionality), or "
    "\"other\" (anything else). "
    "Also give your confidence in that label as a number between 0 and 1 inclusive. "
    "Reply with only one JSON object with exactly these keys: \"label\" (one of billing, bug, feature, other) "
    "and \"confidence\" (a JSON number between 0 and 1 inclusive). Do not add any other text.\n\nMessage:\n"
)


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
            "User-Agent": "triage-client",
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


def check(reply):
    try:
        obj = parse_json(reply)
    except ValueError:
        return None, "it is not valid JSON"
    if not isinstance(obj, dict):
        return None, "it is not a JSON object"
    if "label" not in obj or "confidence" not in obj:
        return None, "it lacks the key label or the key confidence"
    label = obj["label"]
    confidence = obj["confidence"]
    if not isinstance(label, str) or label not in LABELS:
        return None, "label must be one of billing, bug, feature, other"
    if isinstance(confidence, bool) or not isinstance(confidence, (int, float)):
        return None, "confidence must be a JSON number"
    if not (0 <= confidence <= 1):
        return None, "confidence is " + repr(confidence) + " but must be between 0 and 1 inclusive"
    return {"label": label, "confidence": confidence}, None


def main():
    if len(sys.argv) != 2:
        print("usage: python triage.py <input-file>", file=sys.stderr)
        return 2
    with open(sys.argv[1], "rb") as f:
        raw = f.read()
    message = raw.decode("utf-8")
    key = hashlib.sha256(raw).hexdigest()
    cache = load_cache()
    if key in cache:
        print(json.dumps(cache[key]))
        return 0
    if not env_ok():
        print("error: OPENAI_BASE_URL, OPENAI_API_KEY and MODEL must be set", file=sys.stderr)
        return 2

    messages = [{"role": "user", "content": PROMPT + message}]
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
        answer, problem = check(reply)
        if problem is None:
            cache[key] = answer
            save_cache(cache)
            print(json.dumps(answer))
            return 0
    print("unmet: " + problem)
    return 1


if __name__ == "__main__":
    sys.exit(main())
