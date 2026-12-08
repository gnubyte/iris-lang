import hashlib
import json
import os
import re
import sys
import urllib.request

TASK = "translate"
CACHE_FILE = TASK + ".cache.json"
MAX_TRIES = 3
REQUIRED_WORDS = ("Iris", "goal", "check")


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


def build_prompt(sentence):
    return (
        "Translate the English sentence below into German. "
        "Keep the words Iris, goal and check exactly as written, untranslated, in the German sentence. "
        "The translation must be at most twice as long as the English sentence.\n"
        "Reply with only one JSON object and no other text, with exactly one key, \"translation\", "
        "whose value is the German sentence as a non-empty string.\n\n"
        "SENTENCE:\n" + sentence
    )


def check(obj, source):
    t = obj.get("translation")
    if not isinstance(t, str) or not t.strip():
        raise ValueError('"translation" must be a non-empty string')
    t = t.strip()
    for word in REQUIRED_WORDS:
        if not re.search(r"(?<!\w)" + re.escape(word) + r"(?!\w)", t):
            raise ValueError('the translation must contain the word "%s" exactly as written' % word)
    limit = 2 * len(source.strip())
    if len(t) > limit:
        raise ValueError("the translation is %d characters long, the limit is %d" % (len(t), limit))
    return {"translation": t}


def main():
    if len(sys.argv) != 2:
        print("usage: python translate.py <input-file>", file=sys.stderr)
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
            answer = check(parse_reply(reply), text)
        except ValueError as exc:
            problem = str(exc)
            messages.append({
                "role": "user",
                "content": "Your reply was rejected: " + problem
                + ". Reply again with only the corrected JSON object, with exactly the same key.",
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
