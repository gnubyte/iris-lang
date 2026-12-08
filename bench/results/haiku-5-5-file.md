# Iris evaluation: `claude-haiku-5-5`

Provider `file:` (a Claude Haiku 5.5 subagent answering each request file, seeing only the prompt); total time 4.7 min. Produced by `bench/evaluate.iris`; raw logs, model replies and frozen artifacts are in `bench/results/haiku-5-5-file/work`.

| Part | Result | Attempts | Time |
|---|---|---|---|
| fluency: 12 functions from the one-page primer | 12/12 goals met, 12/12 on the first attempt, first reply compiled 12/12, 0 automatic fix(es) | 12 | 102 s |
| value goal: a summary that must satisfy its checks | met (5/5 checks) after 1 reply(ies) | 1 | 7 s |
| browser: 4-step order wizard, every field verified | completed: 6/6 checks, 18 recorded step(s), 1 model session(s) | 1 | 144 s |
| desktop: file a claim in a native Windows form | met (3/3 checks) after 1 reply(ies) | 1 | 17 s |

**value goal: a summary that must satisfy its checks**

* Iris: a language built around LLMs
*  - Iris is a new programming language built around LLMs.
*  - It measures goals in absolutes rather than estimates.
*  - It freezes model outputs and replays them without a model.
* sentiment: neutral

**browser: 4-step order wizard, every field verified**

* order placed: IR-573127 (receipt to ada@example.com)
* server received zip: 94105 | plan: pro | newsletter: false
* replay without a model: ok
* replay with new inputs: ok
* replay with an invalid ZIP is reported, not papered over: ok

**desktop: file a claim in a native Windows form**

* plan accepted: 5 steps
* the app saved: {'employee': 'Ada Lovelace', 'amount': '249.90', 'category': 'Software', 'approval': 'yes'}
