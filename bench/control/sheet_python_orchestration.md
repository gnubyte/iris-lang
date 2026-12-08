# Tasks

Write 5 small command-line programs in Python, one file per task, named `<task name>.py`.

Every program does the same kind of job:

1. It asks a language model for a structured answer about the input.
2. It checks the constraints listed in the task ITSELF. A reply that is not valid JSON, or lacks a key, also counts as failing.
3. If the answer fails, it asks again and tells the model precisely what was wrong. At most 3 answers are requested in total.
4. When an answer satisfies every constraint, the program prints it to standard output as ONE line of JSON with exactly the keys shown in the task, and exits with code 0.
5. The accepted answer is saved, so that running the program again with the same input prints the same answer WITHOUT contacting the model. A different input must not reuse a saved answer.
6. If no answer satisfies the constraints after 3 tries, the program prints a line starting with `unmet` and exits with code 1. It must never print an answer that violates a constraint.

The first command-line argument is always the path of the input file.

Rules for Python: Python 3.12 or newer, standard library only. The model is an OpenAI-compatible endpoint:
send `POST $OPENAI_BASE_URL/chat/completions` with the header `Authorization: Bearer $OPENAI_API_KEY` and the JSON body
`{"model": $MODEL, "messages": [{"role": "user", "content": ...}, ...]}`; the reply text is `choices[0].message.content` of the
JSON response. `OPENAI_BASE_URL`, `OPENAI_API_KEY` and `MODEL` are environment variables. Ask the model to reply with a JSON
object with the keys shown in the task. The program may write files in the current directory.

## 1. headline

Run as: `python headline.py <input-file>`

The input file holds an article. Get a headline and a summary for it.

Answer printed on success: `{"title": text, "bullets": [text, text, text]}`

Constraints:

- `title` is not empty and at most 60 characters long
- `bullets` has exactly 3 entries
- every bullet is not empty and at most 80 characters long

## 2. invoice

Run as: `python invoice.py <input-file> <total>`

The input file holds the text of an invoice; `<total>` is the amount the accounting system expects (a decimal number). Extract who is billed and how much.

Answer printed on success: `{"name": text, "email": text, "amount": number}`

Constraints:

- `name` is not empty
- `email` contains exactly one `@`
- `amount` equals `<total>` (a difference below 0.005 counts as equal)

## 3. triage

Run as: `python triage.py <input-file>`

The input file holds a customer support message. Classify it.

Answer printed on success: `{"label": text, "confidence": number}`

Constraints:

- `label` is one of `billing`, `bug`, `feature`, `other`
- `confidence` is between 0 and 1 inclusive

## 4. translate

Run as: `python translate.py <input-file>`

The input file holds an English sentence about a programming language. Translate it into German, keeping three technical terms untranslated.

Answer printed on success: `{"translation": text}`

Constraints:

- `translation` is not empty
- it contains each of the words `Iris`, `goal` and `check` exactly as written here (case-sensitive)
- it is at most twice as long as the input text

## 5. meeting

Run as: `python meeting.py <input-file>`

The input file holds a note about when people are free. Propose two meeting slots.

Answer printed on success: `{"slots": [{"day": text, "hour": whole number}, {"day": text, "hour": whole number}]}`

Constraints:

- `slots` has exactly 2 entries
- every `day` is one of `Mon`, `Tue`, `Wed`, `Thu`, `Fri`
- every `hour` is between 9 and 16 inclusive
- the two slots are on different days
