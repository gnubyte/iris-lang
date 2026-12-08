import hashlib
import json
import os
import sys
import urllib.request

ATTEMPTS = 3
TASK = 'translate'
INSTRUCTION = 'Translate the sentence into German as {"translation": text}. Keep the words Iris, goal and check exactly as they are.'


def problems(a, text, args):
    """Every constraint the answer violates, as text for the model."""
    out = []
    t = a["translation"]
    if not isinstance(t, str) or t == "":
        out.append("translation must not be empty")
    else:
        for term in ("Iris", "goal", "check"):
            if term not in t:
                out.append(f"the translation must contain the word {term!r} unchanged")
        if len(t) > 2 * len(text):
            out.append(f"the translation has {len(t)} characters, at most {2 * len(text)} are allowed")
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
