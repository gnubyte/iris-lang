import hashlib
import json
import os
import sys
import urllib.request

TASK = "meeting"
CACHE_FILE = TASK + ".cache.json"
DAYS = ("Mon", "Tue", "Wed", "Thu", "Fri")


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
    slots = obj.get("slots")
    if not isinstance(slots, list) or len(slots) != 2:
        return ["slots must be a list of exactly 2 objects"]
    days = []
    for i, s in enumerate(slots):
        if not isinstance(s, dict):
            problems.append("slot " + str(i + 1) + " must be an object")
            continue
        day = s.get("day")
        hour = s.get("hour")
        if day not in DAYS:
            problems.append("slot " + str(i + 1) + " day must be one of Mon, Tue, Wed, Thu, Fri")
        if not isinstance(hour, int) or isinstance(hour, bool) or not (9 <= hour <= 16):
            problems.append("slot " + str(i + 1) + " hour must be a whole number from 9 to 16")
        days.append(day)
    if len(days) == 2 and days[0] == days[1]:
        problems.append("the two slots must be on different days")
    return problems


def build(obj):
    return {"slots": [{"day": s["day"], "hour": s["hour"]} for s in obj["slots"]]}


def main():
    if len(sys.argv) < 2:
        print("unmet: usage: python meeting.py <input-file>")
        return 1
    with open(sys.argv[1], encoding="utf-8") as f:
        text = f.read()
    prompt = (
        "Read the note below about when people are free. Propose two meeting slots on two different days. "
        "Reply with only a JSON object with exactly this key: \"slots\", an array of exactly 2 objects. "
        "Each object has exactly the keys \"day\" (one of the strings \"Mon\", \"Tue\", \"Wed\", \"Thu\", \"Fri\") "
        "and \"hour\" (a whole number from 9 to 16 inclusive).\n\n"
        "Note:\n" + text
    )
    answer, err = solve(prompt, text, check, build)
    if err is not None:
        print("unmet: " + err)
        return 1
    print(json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main())
