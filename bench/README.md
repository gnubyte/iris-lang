# The Iris fluency benchmark

How well can a model write a language it has never seen? `suite.iris` answers with numbers.

It contains twelve code goals — functions specified by a docstring and measured by checks
(52 in total). They cover the parts of Iris that differ from Python: `Result` and `?`,
optionals, enums with data and exhaustive `match`, classes as values, tuples, dict and
string handling. The model is given only the one-page primer (`iris primer`) and the task.

```sh
iris solve bench/suite.iris --resolve --model claude-haiku-5-5
iris solve bench/suite.iris --resolve --provider ollama --model qwen3:27b
iris solve bench/suite.iris --resolve --provider "cmd:my-model-cli" --json
```

The report, per goal:

* **attempts** — how many replies it took (1 = correct on the first try);
* **1st compiled** — whether the first reply was valid Iris (after automatic fixes);
* **autofixes** — how many mechanical slips (`&&`, `.push`, a missing `uses`, ...) the
  compiler repaired on its own.

`iris test bench/suite.iris --frozen` re-verifies the frozen implementations at any time.

## Evaluate a model with one command

`evaluate.iris` runs everything Iris asks of a model, unattended, in a scratch copy (nothing
recorded in the repository is overwritten), and writes `results/<label>.md` with the numbers
and the raw logs beside it:

1. **fluency** — the twelve code goals above, from the one-page primer;
2. **value** — a value goal whose answer must satisfy six checks;
3. **browser** — the four-step order wizard as an action goal, live; then the frozen trace
   replayed with no model, with new inputs, and with an invalid input that must be reported;
4. **desktop** — filing a claim in a native Windows form, measured against what the app saved.

```sh
iris run bench/evaluate.iris -- <iris executable> <provider> <model> [label]
```

For a local model served by [Ollama](https://ollama.com) (the target named for Iris is a
27B-class model; `qwen3.8:27b` is about 18 GB):

```powershell
winget install Ollama.Ollama
ollama pull qwen3.8:27b
$env:IRIS_TIMEOUT = "900"      # seconds per reply; a large model partly on the CPU is slow
.\target\release\iris.exe run bench/evaluate.iris -- target/release/iris.exe ollama qwen3.8:27b
```

For any OpenAI-compatible server (LM Studio, vLLM, llama.cpp, a hosted endpoint) pass
`"openai:http://<host>:<port>/v1"` as the provider and set `OPENAI_API_KEY` if it needs one.
The Python-versus-Iris control experiments are separate: see `control/README.md`.

## Recorded run

| Model | Goals met | Met on first attempt | First reply compiled | Autofixes |
|---|---|---|---|---|
| Claude Haiku 5.5 (primer only, no tools, via the `file:` provider) | 12 / 12 | 12 / 12 | 12 / 12 | 0 |

A control experiment (`control/`) gave the same model the same tasks plus ten harder ones in
both Python and Iris, three runs each, closed book: 66 / 66 in both languages. That is
parity with a language the model was trained on, not an advantage over it; see
`control/README.md` for what remains unmeasured.

The implementations it wrote are in `frozen/`. This is one model and one run; the point of
the benchmark is that you can run it against the model you actually intend to use.
What that model found unclear in the primer was fed back into the primer afterwards.
