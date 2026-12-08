import hashlib
import json
import os
import re
import sys
import urllib.request

TASK = "meeting"
CACHE_FILE = TASK + ".cache.json"
MAX_TRIES = 3
DAYS = ("Mon", "Tue", "Wed", "Thu", "Fri")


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


def build_prompt(note):
    return (
        "Read the note below about when people are free. Propose two meeting slots that fit the note. "
        "Each slot has a day and an hour: day is one of Mon, Tue, Wed, Thu, Fri; "
        "hour is a whole number from 9 to 16 inclusive. The two slots must be on different days.\n"
        "Reply with only one JSON object and no other text, with exactly one key, \"slots\", "
        "whose value is an array of exactly 2 objects, each with the keys \"day\" and \"hour\".\n\n"
        "NOTE:\n" + note
    )


def check(obj):
    slots = obj.get("slots")
    if not isinstance(slots, list) or len(slots) != 2:
        raise ValueError('"slots" must be an array of exactly 2 entries')
    clean = []
    for i, s in enumerate(slots, 1):
        if not isinstance(s, dict):
            raise ValueError("slot %d must be an object with keys day and hour" % i)
        day = s.get("day")
        if not isinstance(day, str) or day not in DAYS:
            raise ValueError('slot %d: "day" must be one of Mon, Tue, Wed, Thu, Fri' % i)
        hour = s.get("hour")
        if isinstance(hour, float) and hour.is_integer():
            hour = int(hour)
        if isinstance(hour, bool) or not isinstance(hour, int) or not (9 <= hour <= 16):
            raise ValueError('slot %d: "hour" must be a whole number from 9 to 16' % i)
        clean.append({"day": day, "hour": hour})
    if clean[0]["day"] == clean[1]["day"]:
        raise ValueError("the two slots must be on different days")
    return {"slots": clean}


def main():
    if len(sys.argv) != 2:
        print("usage: python meeting.py <input-file>", file=sys.stderr)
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
