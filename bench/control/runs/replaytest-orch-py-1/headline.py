import hashlib
import json
import os
import re
import sys
import urllib.request

TASK = "headline"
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


def build_prompt(article):
    return (
        "Read the news article below and write a headline and a short summary.\n"
        "Reply with only one JSON object and no other text, with exactly these keys:\n"
        '- "title": a non-empty string of at most 60 characters.\n'
        '- "bullets": an array of exactly 3 non-empty strings, each at most 80 characters.\n\n'
        "ARTICLE:\n" + article
    )


def check(obj):
    title = obj.get("title")
    if not isinstance(title, str) or not title.strip():
        raise ValueError('"title" must be a non-empty string')
    title = title.strip()
    if len(title) > 60:
        raise ValueError('"title" is %d characters long, the limit is 60' % len(title))
    bullets = obj.get("bullets")
    if not isinstance(bullets, list) or len(bullets) != 3:
        raise ValueError('"bullets" must be an array of exactly 3 entries')
    clean = []
    for i, b in enumerate(bullets, 1):
        if not isinstance(b, str) or not b.strip():
            raise ValueError("bullet %d must be a non-empty string" % i)
        b = b.strip()
        if len(b) > 80:
            raise ValueError("bullet %d is %d characters long, the limit is 80" % (i, len(b)))
        clean.append(b)
    return {"title": title, "bullets": clean}


def main():
    if len(sys.argv) != 2:
        print("usage: python headline.py <input-file>", file=sys.stderr)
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
