import hashlib
import json
import os
import sys
import urllib.request

ATTEMPTS = 3
TASK = 'triage'
INSTRUCTION = 'Classify the support message as {"label": one of billing, bug, feature, other, "confidence": number between 0 and 1}.'


def problems(a, text, args):
    """Every constraint the answer violates, as text for the model."""
    out = []
    if a["label"] not in ("billing", "bug", "feature", "other"):
        out.append(f"label {a['label']!r} is not one of billing, bug, feature, other")
    c = a["confidence"]
    if isinstance(c, bool) or not isinstance(c, (int, float)) or not 0 <= c <= 1:
        out.append(f"confidence {c} is not between 0 and 1")
    return out


def ask(messages):
    req = urllib.request.Request(
        os.environ["OPENAI_BASE_URL"].rstrip("/") + "/chat/completions",
        data=json.dumps({"model": os.environ.get("MODEL", ""), "messages": messages}).encode(),
        headers={"Content-Type": "application/json", "Authorization": "Bearer " + os.environ.get("OPENAI_API_KEY", "")},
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
    messages = [{"role": "user", "content": INSTRUCTION + "\nReply with one JSON object only.\n\nInput:\n" + text + ("\nExpected total: " + args[0] if args else "")}]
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
        messages.append({"role": "assistant", "content": reply})
        messages.append({"role": "user", "content": "That answer is not acceptable: " + last + ". Reply again with one corrected JSON object only."})
    print("unmet: " + last)
    return 1


if __name__ == "__main__":
    sys.exit(main())
