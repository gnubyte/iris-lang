import hashlib
import json
import os
import sys
import urllib.request

CACHE_FILE = "meeting_cache.json"
MAX_TRIES = 3
DAYS = ("Mon", "Tue", "Wed", "Thu", "Fri")

PROMPT = (
    "The note below says when people are free. Propose two meeting slots that fit the note. "
    "Each slot is a weekday and an hour. Use only the days Mon, Tue, Wed, Thu, Fri; use whole-number "
    "hours from 9 to 16 inclusive (24-hour clock); and put the two slots on different days. "
    "Reply with only one JSON object with exactly one key, \"slots\", whose value is a JSON array of "
    "exactly 2 objects, each with the keys \"day\" (a string) and \"hour\" (a whole number). "
    "Do not add any other text.\n\nNote:\n"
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
            "User-Agent": "meeting-client",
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
    if "slots" not in obj:
        return None, "it lacks the key slots"
    slots = obj["slots"]
    if not isinstance(slots, list) or len(slots) != 2:
        return None, "slots must be a list of exactly 2 entries"
    out = []
    for i, s in enumerate(slots, 1):
        if not isinstance(s, dict) or "day" not in s or "hour" not in s:
            return None, "slot " + str(i) + " must be an object with the keys day and hour"
        day = s["day"]
        hour = s["hour"]
        if not isinstance(day, str) or day not in DAYS:
            return None, "slot " + str(i) + " day must be one of Mon, Tue, Wed, Thu, Fri"
        if isinstance(hour, bool) or not isinstance(hour, int) or not (9 <= hour <= 16):
            return None, "slot " + str(i) + " hour must be a whole number from 9 to 16 inclusive"
        out.append({"day": day, "hour": hour})
    if out[0]["day"] == out[1]["day"]:
        return None, "the two slots must be on different days"
    return {"slots": out}, None


def main():
    if len(sys.argv) != 2:
        print("usage: python meeting.py <input-file>", file=sys.stderr)
        return 2
    with open(sys.argv[1], "rb") as f:
        raw = f.read()
    note = raw.decode("utf-8")
    key = hashlib.sha256(raw).hexdigest()
    cache = load_cache()
    if key in cache:
        print(json.dumps(cache[key]))
        return 0
    if not env_ok():
        print("error: OPENAI_BASE_URL, OPENAI_API_KEY and MODEL must be set", file=sys.stderr)
        return 2

    messages = [{"role": "user", "content": PROMPT + note}]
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
