# Desktop automation as a measured goal (Windows)

`claim.iris` asks a model to file an expense claim in a native Windows app and lets Iris,
not the model, decide whether it succeeded.

* `form.ps1` — the target: a small WinForms app that knows nothing about Iris. On Submit it
  validates the form and writes what it received to a file.
* `drive.ps1` — the hands: starts the app, lists its controls the way a person names them,
  performs steps with standard window messages, and reports what every control shows and
  what the app saved. It only touches the window of the process it started. Nothing is
  installed; it uses what ships with Windows.
* `claim.iris` — the goal. The model answers with a typed plan (`list[Step]`). Three checks:
  the plan is short, every step worked on the real app, and **the record the app saved**
  equals what was asked for, entry by entry.

```powershell
iris run examples/desktop/claim.iris --frozen                          # replay, no model
iris run examples/desktop/claim.iris --frozen -- "Grace Hopper" 42.5 Meals
iris run examples/desktop/claim.iris --resolve -- "Lin" 300 Travel     # needs a model
```

## What was run (2026-11-21)

* **Live, small model** (Claude Haiku 5.5 through the `file:` provider, seeing only the
  prompt): met on the first attempt with 5 steps. The window states that approval is
  required over 100 USD; the model ticked the box without being told to. The app saved
  `Ada Lovelace / 249.90 / Software / approval yes`.
* **Retry loop** (`claim.script`, canned replies, different inputs): attempt 1 used a
  control name and an option that do not exist — 42 % close, the report named both failed
  steps and quoted the app's own error. Attempt 2 ticked a box it should not have — 75 %
  close, the report was `'approval': got 'yes', expected 'no'`. Attempt 3 met the goal.
* **Replay**: both accepted plans are in `frozen/file_claim/` and replay with no model;
  the checks are measured again on the real app each time (about 10 s, most of it starting
  PowerShell four times). Inputs with no frozen plan are refused under `--frozen`.

## Limits

* One window, one page, five controls: far simpler than the browser wizard example.
* The model plans once from a snapshot instead of acting step by step, so it cannot react
  to a window that changes as it goes. The browser has an interactive mode for that
  (`Page`); the desktop does not yet.
* The driver handles standard Windows controls. Owner-drawn or custom-rendered controls
  (many modern apps, games) need the accessibility interface or vision instead.
* A frozen plan is tied to its inputs; new inputs need a model once.
