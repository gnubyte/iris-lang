import hashlib
import json
import os
import sys
import urllib.request

TASK = "translate"
CACHE_FILE = TASK + ".cache.json"
REQUIRED_WORDS = ("Iris", "goal", "check")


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


def make_check(source_len):
    def check(obj):
        problems = []
        translation = obj.get("translation")
        if not isinstance(translation, str) or not translation.strip():
            problems.append("translation must be a non-empty string")
            return problems
        for word in REQUIRED_WORDS:
            if word not in translation:
                problems.append("translation must contain the word " + word + " exactly as written")
        if len(translation) > 2 * source_len:
            problems.append("translation is " + str(len(translation)) + " characters, the limit is " + str(2 * source_len))
        return problems
    return check


def build(obj):
    return {"translation": obj["translation"]}


def main():
    if len(sys.argv) < 2:
        print("unmet: usage: python translate.py <input-file>")
        return 1
    with open(sys.argv[1], encoding="utf-8") as f:
        text = f.read()
    sentence = text.strip()
    prompt = (
        "Translate the English sentence below into German. "
        "Keep the words Iris, goal and check untranslated and spelled exactly as written. "
        "The translation must be at most twice as long as the sentence. "
        "Reply with only a JSON object with exactly this key: "
        "\"translation\" (a non-empty string).\n\n"
        "Sentence:\n" + sentence
    )
    answer, err = solve(prompt, text, make_check(len(sentence)), build)
    if err is not None:
        print("unmet: " + err)
        return 1
    print(json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main())
