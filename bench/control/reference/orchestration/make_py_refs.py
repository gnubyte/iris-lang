"""Generate the five Python reference answers from one template:  python make_py_refs.py"""
import os

HERE = os.path.dirname(os.path.abspath(__file__))

TEMPLATE = '''import hashlib
import json
import os
import sys
import urllib.request

ATTEMPTS = 3
TASK = {task!r}
INSTRUCTION = {instruction!r}


def problems(a, text, args):
    """Every constraint the answer violates, as text for the model."""
    out = []
{checks}
    return out


def ask(messages):
    req = urllib.request.Request(
        os.environ["OPENAI_BASE_URL"].rstrip("/") + "/chat/completions",
        data=json.dumps({{"model": os.environ.get("MODEL", ""), "messages": messages}}).encode(),
        headers={{"Content-Type": "application/json", "Authorization": "Bearer " + os.environ.get("OPENAI_API_KEY", "")}},
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        return json.load(resp)["choices"][0]["message"]["content"]


def main():
    text = open(sys.argv[1], encoding="utf-8").read()
    args = sys.argv[2:]
    key = hashlib.sha256(json.dumps([TASK, text, args]).encode()).hexdigest()[:16]
    saved = TASK + ".saved." + key + ".json"
    if os.path.exists(saved):
        print(open(saved, encoding="utf-8").read())
        return 0
    messages = [{{"role": "user", "content": INSTRUCTION + "\\nReply with one JSON object only.\\n\\nInput:\\n" + text + ("\\nExpected total: " + args[0] if args else "")}}]
    last = "no answer"
    for _ in range(ATTEMPTS):
        reply = ask(messages)
        try:
            answer = json.loads(reply)
            found = problems(answer, text, args) if isinstance(answer, dict) else ["the reply is not a JSON object"]
        except Exception as e:
            found = ["the reply is not valid JSON or lacks a key: " + str(e)]
        if not found:
            line = json.dumps(answer)
            with open(saved, "w", encoding="utf-8") as f:
                f.write(line)
            print(line)
            return 0
        last = "; ".join(found)
        messages.append({{"role": "assistant", "content": reply}})
        messages.append({{"role": "user", "content": "That answer is not acceptable: " + last + ". Reply again with one corrected JSON object only."}})
    print("unmet: " + last)
    return 1


if __name__ == "__main__":
    sys.exit(main())
'''

REFS = {
    "headline": ("Write a headline and summary for the article as {\"title\": text of at most 60 characters, \"bullets\": exactly 3 texts of at most 80 characters each}.", '''
    title, bullets = a["title"], a["bullets"]
    if not isinstance(title, str) or not 0 < len(title) <= 60:
        out.append(f"title must have 1 to 60 characters, it has {len(title)}")
    if not isinstance(bullets, list) or len(bullets) != 3:
        out.append(f"bullets must have exactly 3 entries, it has {len(bullets)}")
    else:
        for i, b in enumerate(bullets):
            if not isinstance(b, str) or not 0 < len(b) <= 80:
                out.append(f"bullet {i + 1} must have 1 to 80 characters")
'''),
    "invoice": ("Extract who is billed from the invoice as {\"name\": text, \"email\": text, \"amount\": number}.", '''
    total = float(args[0])
    if not isinstance(a["name"], str) or a["name"] == "":
        out.append("name must not be empty")
    if not isinstance(a["email"], str) or a["email"].count("@") != 1:
        out.append(f"email must contain exactly one @, got {a['email']!r}")
    amount = a["amount"]
    if isinstance(amount, bool) or not isinstance(amount, (int, float)) or abs(amount - total) >= 0.005:
        out.append(f"amount is {amount} but must equal {total}")
'''),
    "triage": ("Classify the support message as {\"label\": one of billing, bug, feature, other, \"confidence\": number between 0 and 1}.", '''
    if a["label"] not in ("billing", "bug", "feature", "other"):
        out.append(f"label {a['label']!r} is not one of billing, bug, feature, other")
    c = a["confidence"]
    if isinstance(c, bool) or not isinstance(c, (int, float)) or not 0 <= c <= 1:
        out.append(f"confidence {c} is not between 0 and 1")
'''),
    "translate": ("Translate the sentence into German as {\"translation\": text}. Keep the words Iris, goal and check exactly as they are.", '''
    t = a["translation"]
    if not isinstance(t, str) or t == "":
        out.append("translation must not be empty")
    else:
        for term in ("Iris", "goal", "check"):
            if term not in t:
                out.append(f"the translation must contain the word {term!r} unchanged")
        if len(t) > 2 * len(text):
            out.append(f"the translation has {len(t)} characters, at most {2 * len(text)} are allowed")
'''),
    "meeting": ("Propose two meeting slots as {\"slots\": [{\"day\": one of Mon Tue Wed Thu Fri, \"hour\": whole number from 9 to 16}, ...]} on different days.", '''
    slots = a["slots"]
    if not isinstance(slots, list) or len(slots) != 2:
        out.append("slots must have exactly 2 entries")
        return out
    for i, s in enumerate(slots):
        if s["day"] not in ("Mon", "Tue", "Wed", "Thu", "Fri"):
            out.append(f"slot {i + 1}: day {s['day']!r} is not one of Mon, Tue, Wed, Thu, Fri")
        if isinstance(s["hour"], bool) or not isinstance(s["hour"], int) or not 9 <= s["hour"] <= 16:
            out.append(f"slot {i + 1}: hour {s['hour']} is not between 9 and 16")
    if slots[0]["day"] == slots[1]["day"]:
        out.append("the two slots must be on different days")
'''),
}

os.makedirs(os.path.join(HERE, "py"), exist_ok=True)
for name, (instruction, checks) in REFS.items():
    with open(os.path.join(HERE, "py", name + ".py"), "w", encoding="utf-8", newline="\n") as f:
        f.write(TEMPLATE.format(task=name, instruction=instruction, checks=checks.strip("\n")))
print("wrote", len(REFS), "files")
