import hashlib
import json
import os
import sys
import urllib.request

CACHE_FILE = "headline_cache.json"
MAX_TRIES = 3

PROMPT = (
    "Read the news article below. Write a headline for it and a three-bullet summary. "
    "Reply with only one JSON object with exactly these keys: \"title\" (a non-empty string of at most 60 characters) "
    "and \"bullets\" (a JSON array of exactly 3 non-empty strings, each at most 80 characters). "
    "Do not add any other text.\n\nArticle:\n"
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
            "User-Agent": "headline-client",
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
    if "title" not in obj or "bullets" not in obj:
        return None, "it lacks the key title or the key bullets"
    title = obj["title"]
    bullets = obj["bullets"]
    if not isinstance(title, str) or not title.strip():
        return None, "title is empty"
    if len(title) > 60:
        return None, "title is " + str(len(title)) + " characters long, but must be at most 60"
    if not isinstance(bullets, list) or len(bullets) != 3:
        return None, "bullets must be a list of exactly 3 entries"
    for i, b in enumerate(bullets, 1):
        if not isinstance(b, str) or not b.strip():
            return None, "bullet " + str(i) + " is empty"
        if len(b) > 80:
            return None, "bullet " + str(i) + " is " + str(len(b)) + " characters long, but must be at most 80"
    return {"title": title, "bullets": bullets}, None


def main():
    if len(sys.argv) != 2:
        print("usage: python headline.py <input-file>", file=sys.stderr)
        return 2
    with open(sys.argv[1], "rb") as f:
        raw = f.read()
    article = raw.decode("utf-8")
    key = hashlib.sha256(raw).hexdigest()
    cache = load_cache()
    if key in cache:
        print(json.dumps(cache[key]))
        return 0
    if not env_ok():
        print("error: OPENAI_BASE_URL, OPENAI_API_KEY and MODEL must be set", file=sys.stderr)
        return 2

    messages = [{"role": "user", "content": PROMPT + article}]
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
