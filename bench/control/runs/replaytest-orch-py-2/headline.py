import hashlib
import json
import os
import sys
import urllib.request

TASK = "headline"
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


def check(obj):
    problems = []
    title = obj.get("title")
    if not isinstance(title, str) or not title.strip():
        problems.append("title must be a non-empty string")
    elif len(title) > 60:
        problems.append("title is " + str(len(title)) + " characters, the limit is 60")
    bullets = obj.get("bullets")
    if not isinstance(bullets, list) or len(bullets) != 3:
        problems.append("bullets must be a list of exactly 3 strings")
    else:
        for i, b in enumerate(bullets):
            if not isinstance(b, str) or not b.strip():
                problems.append("bullet " + str(i + 1) + " must be a non-empty string")
            elif len(b) > 80:
                problems.append("bullet " + str(i + 1) + " is " + str(len(b)) + " characters, the limit is 80")
    return problems


def build(obj):
    return {"title": obj["title"], "bullets": obj["bullets"]}


def main():
    if len(sys.argv) < 2:
        print("unmet: usage: python headline.py <input-file>")
        return 1
    with open(sys.argv[1], encoding="utf-8") as f:
        text = f.read()
    prompt = (
        "Read the article below. Write a headline and a summary of it. "
        "Reply with only a JSON object with exactly these keys: "
        "\"title\" (a non-empty string of at most 60 characters) and "
        "\"bullets\" (an array of exactly 3 strings, each non-empty and at most 80 characters).\n\n"
        "Article:\n" + text
    )
    answer, err = solve(prompt, text, check, build)
    if err is not None:
        print("unmet: " + err)
        return 1
    print(json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main())
